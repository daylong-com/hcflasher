//! Windows-only transport for dongles bound to the vendor KMDF driver.
//!
//! The HiChip16xxUSB.inf installs a kernel driver (`HiChip16xxUSB.sys`,
//! `SERVICE_KERNEL_DRIVER`) for `USB\VID_1CBE&PID_0005` — not WinUSB — so
//! libusb cannot claim the device (`LIBUSB_ERROR_NOT_SUPPORTED`). The
//! original talks to such devices through the driver's file interface:
//! `CreateFile` on the device-interface symlink, then plain
//! `WriteFile`/`ReadFile` carrying the same 16-byte command headers as the
//! WinUSB path (`TransUSB` vtable slots +0x30/+0x34, `+0x34` flag == 0
//! branch).
//!
//! Device discovery walks
//! `HKLM\SYSTEM\CurrentControlSet\Control\DeviceClasses\<GUID>` and collects
//! every instance whose key name contains one of the dongle identities; the
//! key's default value is the symbolic link `CreateFile` opens. Doing this
//! at runtime avoids hard-coding the driver's interface GUID.

use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SETUP_DI_GET_CLASS_DEVS_FLAGS,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_VALUE_TYPE,
};

use windows::core::PWSTR;

use crate::protocol::{
    CMD_EXEC_MAGIC, CMD_READ_MAGIC, CMD_WRITE_MAGIC, USB_READ_CHUNK, USB_WRITE_CHUNK,
};
use crate::transport::{header, DeviceInfo, Transport, TransportError, USB_IDS};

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

/// One dongle instance found in the registry.
struct RegistryInstance {
    /// The symlink `CreateFile` opens (default value of the instance key).
    symlink: String,
}

/// `GUID_DEVINTERFACE_USB_DEVICE` — the raw device interface the USB stack
/// registers for every present USB device. The original enumerates exactly
/// this (`SetupDiGetClassDevsW(&DAT_0042eccc, 0x12)` in `FUN_0041fbf0`).
const GUID_DEVINTERFACE_USB_DEVICE: GUID =
    GUID::from_u128(0xA5DC_BF10_6530_11D2_901F_00C0_4FB9_51ED);

/// Enumerate present dongles through SetupDi on the raw USB device
/// interface — byte-for-byte the original's discovery path
/// (`FUN_0041fbf0`), independent of which function driver is bound and of
/// whether the vendor driver registers any interface of its own.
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
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(set, &did, None, 0, Some(&mut needed), None)
        };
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
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set,
                &did,
                Some(detail),
                needed,
                None,
                None,
            )
        }
        .is_err()
        {
            continue;
        }
        // DevicePath starts right after the 4-byte cbSize field.
        let path_words =
            unsafe { std::slice::from_raw_parts(buf.as_ptr().add(4) as *const u16, (needed as usize - 4) / 2) };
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

/// Enumerate device-interface instances bound to the vendor driver.
fn scan_registry() -> Vec<RegistryInstance> {
    let mut out = Vec::new();
    let root_w = wide(DEVICE_CLASSES_KEY);
    let mut root = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(root_w.as_ptr()), Some(0), KEY_READ, &mut root) }
        .is_err()
    {
        return out;
    }
    // Walk each GUID class key...
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        if unsafe { RegEnumKeyExW(root, index, Some(PWSTR(name_buf.as_mut_ptr())), &mut name_len, None, None, None, None) }
            .is_err()
        {
            break;
        }
        index += 1;
        let class_name = from_wide(&name_buf);
        let class_w = wide(&format!("{DEVICE_CLASSES_KEY}\\{class_name}"));
        let mut class_key = HKEY::default();
        if unsafe {
            RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(class_w.as_ptr()), Some(0), KEY_READ, &mut class_key)
        }
        .is_err()
        {
            continue;
        }
        // ...and each hardware instance under it.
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
            // The instance key's default value is the symlink to open.
            let leaf_w = wide(&format!("{DEVICE_CLASSES_KEY}\\{class_name}\\{instance_name}"));
            let mut leaf = HKEY::default();
            if unsafe {
                RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(leaf_w.as_ptr()), Some(0), KEY_READ, &mut leaf)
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
/// chunked at 0x200, writes at 0x400, 4-byte write status.
pub struct DriverTransport {
    handle: HANDLE,
}

impl DriverTransport {
    /// Open the dongle instance identified by its registry symlink.
    ///
    /// # Errors
    /// [`TransportError::Usb`] when `CreateFileW` fails (driver not loaded,
    /// device gone, or the handle already held by another process).
    pub fn open(symlink: &str) -> Result<Self, TransportError> {
        let path = wide(symlink);
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        let handle = handle.map_err(|e| {
            TransportError::Usb(format!("CreateFileW on vendor driver interface: {e}"))
        })?;
        Ok(Self { handle })
    }

    fn write_raw(&self, data: &[u8]) -> Result<(), TransportError> {
        let mut sent = 0u32;
        let result = unsafe { WriteFile(self.handle, Some(data), Some(&mut sent), None) };
        if let Err(e) = result {
            return Err(TransportError::Usb(format!("WriteFile: {e}")));
        }
        if sent as usize != data.len() {
            return Err(TransportError::Usb(format!(
                "short write: {sent} of {} bytes",
                data.len()
            )));
        }
        Ok(())
    }

    fn read_raw(&self, buf: &mut [u8]) -> Result<usize, TransportError> {
        let mut got = 0u32;
        let result = unsafe { ReadFile(self.handle, Some(buf), Some(&mut got), None) };
        if let Err(e) = result {
            return Err(TransportError::Usb(format!("ReadFile: {e}")));
        }
        Ok(got as usize)
    }
}

impl Drop for DriverTransport {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl Transport for DriverTransport {
    fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError> {
        let mut off = 0usize;
        while off < buf.len() {
            let n = (buf.len() - off).min(USB_READ_CHUNK);
            self.write_raw(&header(CMD_READ_MAGIC, addr + off as u32, n as u32))?;
            let got = self.read_raw(&mut buf[off..off + n])?;
            if got != n {
                return Err(TransportError::Usb(format!(
                    "short read at {addr:#010x}+{off:#x}: {got} of {n} bytes"
                )));
            }
            off += n;
        }
        Ok(())
    }

    fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError> {
        let mut off = 0usize;
        while off < data.len() {
            let n = (data.len() - off).min(USB_WRITE_CHUNK);
            self.write_raw(&header(CMD_WRITE_MAGIC, addr + off as u32, n as u32))?;
            self.write_raw(&data[off..off + n])?;
            let mut status = [0u8; 4];
            let got = self.read_raw(&mut status)?;
            if got != 4 {
                return Err(TransportError::Usb(format!(
                    "short write-status at {addr:#010x}+{off:#x}: {got} of 4 bytes"
                )));
            }
            off += n;
        }
        Ok(())
    }

    fn exec(&mut self, entry: u32) -> Result<(), TransportError> {
        self.write_raw(&header(CMD_EXEC_MAGIC, 0, entry))
    }
}

/// Enumerate dongles bound to the vendor driver. The symlink doubles as the
/// [`crate::transport::DeviceId::DriverPath`] identity for reopening.
///
/// # Errors
/// Never fails; registry/IO problems silently yield an empty list so the
/// libusb path can still contribute devices.
pub fn list_driver_devices() -> Vec<DeviceInfo> {
    let mut seen = std::collections::HashSet::new();
    let mut paths = setupdi_scan();
    for i in scan_registry() {
        if seen.insert(i.symlink.clone()) {
            paths.push(i.symlink);
        }
    }
    // SetupDi 路径本身已含实例名,直接去重
    let mut uniq = Vec::new();
    for p in paths {
        if seen.insert(p.clone()) {
            uniq.push(p);
        }
    }
    uniq.into_iter()
        .map(|symlink| DeviceInfo {
            bus: 0,
            address: 0,
            serial: None,
            source: crate::transport::DeviceSource::Driver,
            path: Some(symlink),
        })
        .collect()
}

// SAFETY: DriverTransport only holds a kernel HANDLE, which is valid
// process-wide and usable from any thread (each Transfer uses the handle
// sequentially).
unsafe impl Send for DriverTransport {}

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
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(key_w.as_ptr()), Some(0), KEY_READ, &mut key) }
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
/// 2. `DeviceClasses` — whether any device-interface symlink exists for
///    the dongle (what `DriverTransport` opens).
pub fn diag_lines() -> Vec<DiagLine> {
    let mut out = Vec::new();
    for (vid, pid) in USB_IDS {
        let vidpid = format!("VID_{vid:04X}&PID_{pid:04X}");
        let enum_path = format!("SYSTEM\\CurrentControlSet\\Enum\\USB\\{vidpid}");
        let key_w = wide(&enum_path);
        let mut key = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(key_w.as_ptr()), Some(0), KEY_READ, &mut key) }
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
            if unsafe { RegEnumKeyExW(key, inst, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) }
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
                message: format!("Enum\\USB\\{vidpid}\\{instance} → 绑定驱动 Service = {service}"),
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
    if matches.is_empty() {
        out.push(DiagLine {
            level: "warn",
            message: String::from(
                "DeviceClasses 无命中 → DriverTransport 没有可打开的接口;\
                 若上面 Service 显示的不是 WinUSB,libusb 也无法打开,这就是打开失败的原因",
            ),
        });
    }
    out
}
