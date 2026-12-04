//! Windows-only transport for dongles bound to the vendor KMDF driver.
//!
//! The HiChip16xxUSB.inf installs a kernel driver (`HiChip16xxUSB.sys`,
//! `SERVICE_KERNEL_DRIVER`) for `USB\VID_1CBE&PID_0005` — not WinUSB — so
//! libusb cannot claim the device (`LIBUSB_ERROR_NOT_SUPPORTED`). The
//! original talks to such devices through the raw USB device interface:
//! `SetupDi` enumeration of `GUID_DEVINTERFACE_USB_DEVICE`, `CreateFile` on
//! the interface symlink, then `WriteFile`/`ReadFile` carrying the same
//! 16-byte command headers as the WinUSB path (`TransUSB` vtable slots
//! +0x30/+0x34, `+0x34` flag == 0 branch), with overlapped I/O and
//! `FILE_FLAG_OVERLAPPED | FILE_ATTRIBUTE_NORMAL` open flags (0x40000080).
//!
//! Device discovery mirrors the original (`FUN_0041fbf0`): SetupDi
//! enumeration of the raw USB device interface filtered by dongle
//! identity, with a registry `DeviceClasses` fallback.

use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SETUP_DI_GET_CLASS_DEVS_FLAGS,
};
use windows::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::protocol::{CMD_READ_MAGIC, CMD_WRITE_MAGIC, USB_READ_CHUNK, USB_WRITE_CHUNK};
use crate::transport::{exec_frame, header, DeviceInfo, Transport, TransportError, USB_IDS};

/// Registry root the PnP manager publishes device interfaces under.
const DEVICE_CLASSES_KEY: &str = "SYSTEM\\CurrentControlSet\\Control\\DeviceClasses";

/// Encode a Rust string as the null-terminated UTF-16 Win32 APIs want.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decode a null-terminated UTF-16 buffer into a Rust string.
fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// `GUID_DEVINTERFACE_USB_DEVICE` — the raw device interface the USB stack
/// registers for every present USB device. The original enumerates exactly
/// this (`SetupDiGetClassDevsW(&DAT_0042eccc, 0x12)` in `FUN_0041fbf0`).
const GUID_DEVINTERFACE_USB_DEVICE: GUID =
    GUID::from_u128(0xA5DC_BF10_6530_11D2_901F_00C0_4FB9_51ED);

/// Enumerate present dongles through SetupDi on the raw USB device
/// interface — the original's discovery path, independent of which
/// function driver is bound and of whether the vendor driver registers
/// any interface of its own.
fn setupdi_scan() -> Vec<String> {
    let mut out = Vec::new();
    let set = match unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVINTERFACE_USB_DEVICE),
            None,
            None,
            SETUP_DI_GET_CLASS_DEVS_FLAGS(DIGCF_PRESENT.0 | DIGCF_DEVICEINTERFACE.0),
        )
    } {
        Ok(h) => h,
        Err(_) => return out,
    };
    let mut index = 0u32;
    loop {
        let mut did = SP_DEVICE_INTERFACE_DATA::default();
        did.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if unsafe {
            SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVINTERFACE_USB_DEVICE, index, &mut did)
        }
        .is_err()
        {
            break;
        }
        index += 1;
        // First call with a null buffer yields the required size.
        let mut needed = 0u32;
        let _ =
            unsafe { SetupDiGetDeviceInterfaceDetailW(set, &did, None, 0, Some(&mut needed), None) };
        if needed == 0 {
            continue;
        }
        let mut buf = vec![0u8; needed as usize];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        // cbSize must be the struct size including padding (8 on x64, 6 on
        // x86) per the SetupDi contract.
        unsafe {
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }
        if unsafe { SetupDiGetDeviceInterfaceDetailW(set, &did, Some(detail), needed, None, None) }
            .is_err()
        {
            continue;
        }
        // DevicePath starts right after the 4-byte cbSize field.
        let path_words = unsafe {
            std::slice::from_raw_parts(
                buf.as_ptr().add(4) as *const u16,
                (needed as usize - 4) / 2,
            )
        };
        let path = from_wide(path_words);
        let lower = path.to_lowercase();
        if !USB_IDS
            .iter()
            .any(|(v, p)| lower.contains(&format!("vid_{v:04x}&pid_{p:04x}")))
        {
            continue;
        }
        out.push(path);
    }
    out
}

/// One dongle instance found in the registry.
struct RegistryInstance {
    /// The symlink `CreateFile` opens (default value of the instance key).
    symlink: String,
}

/// Registry fallback scan: walk `DeviceClasses\<GUID>` and collect every
/// instance whose key name contains one of the dongle identities.
fn scan_registry() -> Vec<RegistryInstance> {
    let mut out = Vec::new();
    let root_w = wide(DEVICE_CLASSES_KEY);
    let mut root = HKEY::default();
    if unsafe {
        RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(root_w.as_ptr()), Some(0), KEY_READ, &mut root)
    }
    .is_err()
    {
        return out;
    }
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        if unsafe {
            RegEnumKeyExW(
                root,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        }
        .is_err()
        {
            break;
        }
        index += 1;
        let class_name = from_wide(&name_buf);
        let class_w = wide(&format!("{DEVICE_CLASSES_KEY}\\{class_name}"));
        let mut class_key = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(class_w.as_ptr()),
                Some(0),
                KEY_READ,
                &mut class_key,
            )
        }
        .is_err()
        {
            continue;
        }
        let mut inst = 0u32;
        loop {
            let mut inst_buf = [0u16; 1024];
            let mut inst_len = inst_buf.len() as u32;
            if unsafe {
                RegEnumKeyExW(
                    class_key,
                    inst,
                    Some(PWSTR(inst_buf.as_mut_ptr())),
                    &mut inst_len,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .is_err()
            {
                break;
            }
            inst += 1;
            let instance_name = from_wide(&inst_buf);
            let lower = instance_name.to_lowercase();
            if !USB_IDS
                .iter()
                .any(|(v, p)| lower.contains(&format!("vid_{v:04x}&pid_{p:04x}")))
            {
                continue;
            }
            let leaf_w = wide(&format!("{DEVICE_CLASSES_KEY}\\{class_name}\\{instance_name}"));
            let mut leaf = HKEY::default();
            if unsafe {
                RegOpenKeyExW(
                    HKEY_LOCAL_MACHINE,
                    PCWSTR(leaf_w.as_ptr()),
                    Some(0),
                    KEY_READ,
                    &mut leaf,
                )
            }
            .is_err()
            {
                continue;
            }
            let mut sym_buf = [0u16; 1024];
            let mut sym_len = (sym_buf.len() * 2) as u32;
            let mut value_type = REG_VALUE_TYPE::default();
            let got = unsafe {
                RegQueryValueExW(
                    leaf,
                    PCWSTR::null(),
                    None,
                    Some(&mut value_type),
                    Some(sym_buf.as_mut_ptr().cast()),
                    Some(&mut sym_len),
                )
            };
            unsafe { let _ = RegCloseKey(leaf); }
            if got.is_err() {
                continue;
            }
            let symlink = from_wide(&sym_buf);
            if symlink.is_empty() {
                continue;
            }
            out.push(RegistryInstance { symlink });
        }
        unsafe { let _ = RegCloseKey(class_key); }
    }
    unsafe { let _ = RegCloseKey(root); }
    out
}

/// Transport over the vendor KMDF driver's file interface.
///
/// Wire-identical to the WinUSB path: 16-byte command headers, reads
/// chunked at 0x200, writes at 0x400, 4-byte write status. I/O is
/// overlapped with a bounded wait per operation — the original waits
/// forever, which turns a dead session into a permanently hung thread.
pub struct DriverTransport {
    handle: HANDLE,
    /// 打开本会话所用的设备接口 symlink —— 目标重枚举后用它重开同一物理
    /// 设备(USB 设备实例路径在同一端口上跨重枚举稳定;若目标以另一组
    /// VID/PID 重枚举,重扫时会一并匹配)。
    symlink: String,
    /// Per-operation wait timeout.
    op_timeout: std::time::Duration,
}

impl DriverTransport {
    /// Open the dongle instance identified by its device-interface symlink.
    ///
    /// # Errors
    /// [`TransportError::Usb`] when `CreateFileW` fails (driver not loaded,
    /// device gone, or the handle already held by another process).
    pub fn open(symlink: &str) -> Result<Self, TransportError> {
        Ok(Self {
            handle: Self::open_handle(symlink)?,
            symlink: symlink.to_string(),
            op_timeout: std::time::Duration::from_secs(30),
        })
    }

    /// Raw `CreateFileW` on the device interface — shared by [`Self::open`]
    /// and the re-enumeration recovery (the latter needs the bare handle:
    /// `DriverTransport` implements `Drop`, so its fields cannot be moved
    /// out).
    fn open_handle(symlink: &str) -> Result<HANDLE, TransportError> {
        let path = wide(symlink);
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_MODE(3),
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        handle.map_err(|e| {
            TransportError::Usb(format!("CreateFileW on vendor driver interface: {e}"))
        })
    }

    /// 重枚举恢复窗口:目标 EXEC 后复位自身 USB 并重新枚举(原版抓包:
    /// EXEC 后 dev8 消失、~1s 内 dev12 出现,后续 alive/信箱全部在新设备上)。
    const REOPEN_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);
    /// 重枚举恢复的扫描间隔。
    const REOPEN_POLL: std::time::Duration = std::time::Duration::from_millis(100);
    /// 恢复期间的单次操作超时:设备可能在位但不应答(updater 等会话标记/
    /// 协议未启动),30s 全额等待会把恢复循环拖成分钟级静默。
    const RECOVERY_OP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
    /// 常规单次操作超时。
    const RECOVERY_OP_TIMEOUT_MAX: std::time::Duration = std::time::Duration::from_secs(30);

    /// 进入恢复模式:缩短单次操作超时(垂死设备上挂起的 I/O 取消很快,
    /// 但不应答的设备上 30s 全额等待会吃光恢复预算)。
    fn recovery_enter(&mut self) {
        self.op_timeout = Self::RECOVERY_OP_TIMEOUT;
    }

    /// 退出恢复模式:恢复常规超时。
    fn recovery_exit(&mut self) {
        self.op_timeout = Self::RECOVERY_OP_TIMEOUT_MAX;
    }

    /// Run one overlapped transfer with a bounded wait. On timeout the
    /// pending I/O is cancelled so a dead session fails fast instead of
    /// blocking forever (the original waits indefinitely on the event).
    fn xfer_once(
        &mut self,
        write: Option<&[u8]>,
        mut read: Option<&mut [u8]>,
        kind: &str,
    ) -> Result<u32, TransportError> {
        let event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| TransportError::Usb(format!("CreateEventW: {e}")))?;
        let mut ov = OVERLAPPED::default();
        ov.hEvent = event;
        let mut transferred;
        let call = unsafe {
            match (write, read.as_deref_mut()) {
                (Some(data), _) => {
                    let mut sent = 0u32;
                    let r = WriteFile(self.handle, Some(data), Some(&mut sent), Some(&mut ov));
                    transferred = sent;
                    r
                }
                (_, Some(b)) => {
                    let mut got = 0u32;
                    let r = ReadFile(self.handle, Some(b), Some(&mut got), Some(&mut ov));
                    transferred = got;
                    r
                }
                (None, None) => {
                    return Err(TransportError::Protocol("xfer without a direction".into()));
                }
            }
        };
        // With FILE_FLAG_OVERLAPPED the call typically pends
        // (ERROR_IO_PENDING = 0x8007_03E5).
        let pending = match &call {
            Ok(()) => false,
            Err(e) if e.code().0 == 0x8007_03E5_u32 as i32 => true,
            Err(e) => {
                unsafe { let _ = CloseHandle(event); }
                return Err(TransportError::Usb(format!("{kind}: {e}")));
            }
        };
        if pending {
            let wait = unsafe { WaitForSingleObject(event, self.op_timeout.as_millis() as u32) };
            if wait == WAIT_EVENT(WAIT_TIMEOUT.0) {
                unsafe {
                    let _ = CancelIoEx(self.handle, Some(&ov));
                    // Win32 要求取消后必须等 I/O 终结(完成可能异步)再释放
                    // OVERLAPPED/事件 —— 否则迟到完成写出栈 ov 或复用中的
                    // 句柄值,产生难复现的偶发损坏(审查发现 L7)。忽略结果,
                    // 只等终结。
                    let mut drained = 0u32;
                    let _ = GetOverlappedResult(self.handle, &ov, &mut drained, true);
                    let _ = CloseHandle(event);
                }
                return Err(TransportError::Usb(format!(
                    "{kind} timed out after {}s (device session likely re-enumerated)",
                    self.op_timeout.as_secs()
                )));
            }
            if wait != WAIT_EVENT(WAIT_OBJECT_0.0) {
                unsafe { let _ = CloseHandle(event); }
                return Err(TransportError::Usb(format!("{kind} wait failed")));
            }
        }
        let result = unsafe { GetOverlappedResult(self.handle, &ov, &mut transferred, false) };
        unsafe { let _ = CloseHandle(event); }
        result.map_err(|e| TransportError::Usb(format!("{kind}: {e}")))?;
        Ok(transferred)
    }

    /// 一轮重扫 + 重开(目标重枚举后的自愈,单次尝试;重试节奏由
    /// [`Self::xfer`] 的预算循环控制)。
    ///
    /// 语义对齐原版状态机 `FUN_00420860`:旧记录消失(0x10)→ 等设备
    /// 重现(0x20)→ 重开句柄(0x40),重开时**不重写 0xA5 锁存**。
    /// 优先重开原 symlink(同一物理端口重枚举后实例路径不变),找不到
    /// 再尝试其它匹配设备(目标可能以另一组 VID/PID 重枚举)。
    fn reopen_once(&mut self) -> Result<(), TransportError> {
        // 候选 = 原 symlink 优先(同端口重枚举后实例路径不变),其余为
        // 可能的新身份。多设备在位时其余候选无法分辨哪个是"我们重枚举
        // 后的身份" —— 盲绑第一个打得开的会把后续读写发给无关 dongle
        // (审查发现 M10):仅当其余候选唯一才换绑,否则报错交由外层
        // 恢复预算重试(下一轮设备可能已收敛为唯一)。
        let mut others: Vec<String> = setupdi_scan()
            .into_iter()
            .filter(|s| *s != self.symlink)
            .collect();
        let mut candidates = vec![self.symlink.clone()];
        if others.len() == 1 {
            candidates.push(others.remove(0));
        } else if others.len() > 1 {
            // 原 symlink 仍要试(可能只是暂时打不开);其余身份不并入
        }
        let mut last_err: Option<TransportError> = None;
        for symlink in candidates {
            match Self::open_handle(&symlink) {
                Ok(new) => {
                    unsafe {
                        let _ = CloseHandle(self.handle);
                    }
                    self.handle = new;
                    self.symlink = symlink;
                    return Ok(());
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or(TransportError::Usb("no matching device present".into())))
    }

    fn write_raw(&mut self, data: &[u8]) -> Result<(), TransportError> {
        let sent = self.xfer_once(Some(data), None, "WriteFile")?;
        if sent as usize != data.len() {
            return Err(TransportError::Usb(format!(
                "short write: {sent} of {} bytes",
                data.len()
            )));
        }
        Ok(())
    }

    fn read_raw(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        Ok(self.xfer_once(None, Some(buf), "ReadFile")? as usize)
    }
}

impl Drop for DriverTransport {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

// SAFETY: DriverTransport only holds a kernel HANDLE, which is valid
// process-wide and usable from any thread (each transfer uses the handle
// sequentially).
unsafe impl Send for DriverTransport {}

impl Transport for DriverTransport {
    /// 读内存:**完整逻辑操作级恢复**。读序列 = OUT 命令头 + IN 数据,
    /// 两半必须落在同一设备会话上 —— v0.2.38 抓包教训:半序列重试(OUT
    /// 发到垂死设备、IN 重试到重枚举后的新设备)会让新设备收到无对应
    /// 命令的裸 IN,永不响应(f45/f46 挂死的 IN 即此)。失败 → 重开句柄
    /// → **整块重做**。
    fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError> {
        let deadline = std::time::Instant::now() + Self::REOPEN_WINDOW;
        let mut first_err: Option<TransportError> = None;
        let mut off = 0usize;
        loop {
            let fail = loop {
                if off >= buf.len() {
                    break None;
                }
                let n = (buf.len() - off).min(USB_READ_CHUNK);
                let chunk_addr = addr + off as u32;
                let r = self
                    .write_raw(&header(CMD_READ_MAGIC, chunk_addr, n as u32))
                    .and_then(|_| self.read_raw(&mut buf[off..off + n]))
                    .and_then(|got| {
                        if got == n {
                            Ok(())
                        } else {
                            Err(TransportError::Usb(format!(
                                "short read at {chunk_addr:#010x}: {got} of {n} bytes"
                            )))
                        }
                    });
                match r {
                    Ok(()) => off += n,
                    Err(e) => break Some((e, off)),
                }
            };
            match fail {
                None => {
                    self.recovery_exit();
                    return Ok(());
                }
                Some((e, at)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    off = at;
                    if std::time::Instant::now() >= deadline {
                        self.recovery_exit();
                        return Err(first_err.expect("set on first failure"));
                    }
                    self.recovery_enter();
                    let _ = self.reopen_once();
                    std::thread::sleep(Self::REOPEN_POLL);
                }
            }
        }
    }

    /// 写内存:同 [`Self::read_mem`] 的完整逻辑操作级恢复(OUT 命令头 +
    /// OUT 数据 + IN 4B 状态为一个不可拆分单元)。
    fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError> {
        let deadline = std::time::Instant::now() + Self::REOPEN_WINDOW;
        let mut first_err: Option<TransportError> = None;
        let mut off = 0usize;
        loop {
            let fail = loop {
                if off >= data.len() {
                    break None;
                }
                let n = (data.len() - off).min(USB_WRITE_CHUNK);
                let chunk_addr = addr + off as u32;
                let mut status = [0u8; 4];
                let r = self
                    .write_raw(&header(CMD_WRITE_MAGIC, chunk_addr, n as u32))
                    .and_then(|_| self.write_raw(&data[off..off + n]))
                    .and_then(|_| self.read_raw(&mut status))
                    .and_then(|got| {
                        if got == 4 {
                            Ok(())
                        } else {
                            Err(TransportError::Usb(format!(
                                "short write-status at {chunk_addr:#010x}: {got} of 4 bytes"
                            )))
                        }
                    });
                match r {
                    Ok(()) => off += n,
                    Err(e) => break Some((e, off)),
                }
            };
            match fail {
                None => {
                    self.recovery_exit();
                    return Ok(());
                }
                Some((e, at)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    off = at;
                    if std::time::Instant::now() >= deadline {
                        self.recovery_exit();
                        return Err(first_err.expect("set on first failure"));
                    }
                    self.recovery_enter();
                    let _ = self.reopen_once();
                    std::thread::sleep(Self::REOPEN_POLL);
                }
            }
        }
    }

    fn exec(&mut self, entry: u32) -> Result<(), TransportError> {
        // 布局统一走 exec_frame(入口在 +4)。此前这里误用 header(EXEC,
        // 0, entry) 把入口放进 len 槽,目标读到 0 直接忽略 EXEC ——
        // v0.2.16-v0.2.30 全部真机失败的根因(Linux 单测只覆盖 libusb
        // 路径,Windows 路径的字节布局无从验证,见 exec_frame 文档)。
        // EXEC = 单 OUT 原语,xfer_once 一次成型;失败按操作级恢复重做。
        let deadline = std::time::Instant::now() + Self::REOPEN_WINDOW;
        let mut first_err: Option<TransportError> = None;
        loop {
            match self.write_raw(&exec_frame(entry)) {
                Ok(()) => {
                    self.recovery_exit();
                    return Ok(());
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    if std::time::Instant::now() >= deadline {
                        self.recovery_exit();
                        return Err(first_err.expect("set on first failure"));
                    }
                    self.recovery_enter();
                    let _ = self.reopen_once();
                    std::thread::sleep(Self::REOPEN_POLL);
                }
            }
        }
    }
}

/// Enumerate dongles bound to the vendor driver (SetupDi primary, registry
/// fallback). The symlink doubles as the [`crate::transport::DeviceId`]
/// identity for reopening.
pub fn list_driver_devices() -> Vec<DeviceInfo> {
    let mut seen = std::collections::HashSet::new();
    let mut paths = setupdi_scan();
    for i in scan_registry() {
        if seen.insert(i.symlink.clone()) {
            paths.push(i.symlink);
        }
    }
    let mut uniq = Vec::new();
    for p in paths {
        if seen.insert(p.clone()) {
            uniq.push(p);
        }
    }
    uniq.into_iter()
        .map(|symlink| DeviceInfo {
            symlink,
            serial: None,
        })
        .collect()
}

/// One diagnostic line for the 诊断 report.
#[derive(Debug, Clone)]
pub struct DiagLine {
    /// "info" | "warn" | "dbg".
    pub level: &'static str,
    pub message: String,
}

/// Read the bound function-driver service for one Enum\USB instance key.
fn enum_instance_service(instance_path: &str) -> Option<String> {
    let key_w = wide(instance_path);
    let mut key = HKEY::default();
    if unsafe {
        RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(key_w.as_ptr()), Some(0), KEY_READ, &mut key)
    }
    .is_err()
    {
        return None;
    }
    let name_w = wide("Service");
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    let mut value_type = REG_VALUE_TYPE::default();
    let got = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    unsafe { let _ = RegCloseKey(key); }
    if got.is_err() {
        return None;
    }
    Some(from_wide(&buf))
}

/// Collect decisive registry facts for diagnosing "device visible but
/// cannot open":
///
/// 1. `Enum\USB\<vidpid>\<instance>` — which function driver (Service) the
///    PnP manager bound, per dongle identity.
/// 2. `DeviceClasses` — registry interface matches (expected 0: the vendor
///    driver registers none).
/// 3. SetupDi raw device interface matches — the openable paths.
pub fn diag_lines() -> Vec<DiagLine> {
    let mut out = Vec::new();
    for (vid, pid) in USB_IDS {
        let vidpid = format!("VID_{vid:04X}&PID_{pid:04X}");
        let enum_path = format!("SYSTEM\\CurrentControlSet\\Enum\\USB\\{vidpid}");
        let key_w = wide(&enum_path);
        let mut key = HKEY::default();
        if unsafe {
            RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(key_w.as_ptr()), Some(0), KEY_READ, &mut key)
        }
        .is_err()
        {
            out.push(DiagLine {
                level: "warn",
                message: format!("Enum\\USB\\{vidpid}: 无实例(设备未插入过或驱动未安装)"),
            });
            continue;
        }
        let mut inst = 0u32;
        loop {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            if unsafe {
                RegEnumKeyExW(
                    key,
                    inst,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .is_err()
            {
                break;
            }
            inst += 1;
            let instance = from_wide(&buf);
            let service = enum_instance_service(&format!("{enum_path}\\{instance}"))
                .unwrap_or_else(|| "<无 Service 值>".into());
            out.push(DiagLine {
                level: "info",
                message: format!(
                    "Enum\\USB\\{vidpid}\\{instance} → 绑定驱动 Service = {service}"
                ),
            });
        }
        unsafe { let _ = RegCloseKey(key); }
        if inst == 0 {
            out.push(DiagLine {
                level: "warn",
                message: format!("Enum\\USB\\{vidpid}: 实例键存在但枚举不到子键"),
            });
        }
    }
    let matches = scan_registry();
    out.push(DiagLine {
        level: if matches.is_empty() { "warn" } else { "info" },
        message: format!("DeviceClasses 接口扫描: 命中 {} 条", matches.len()),
    });
    for m in &matches {
        out.push(DiagLine {
            level: "dbg",
            message: format!("symlink: {}", m.symlink),
        });
    }
    let setupdi = setupdi_scan();
    out.push(DiagLine {
        level: if setupdi.is_empty() { "warn" } else { "info" },
        message: format!(
            "SetupDi 原始 USB 设备接口 (原版打开路径): 命中 {} 条",
            setupdi.len()
        ),
    });
    for p in &setupdi {
        out.push(DiagLine {
            level: "dbg",
            message: format!("setupdi: {p}"),
        });
    }
    out
}

