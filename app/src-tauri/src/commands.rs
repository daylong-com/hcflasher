//! Everything the UI can ask for.
//!
//! Device work goes through [`hcflasher_core`]; flashing runs on a worker
//! thread per dongle and reports progress through the `flash://event`
//! window event.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use hcflasher_core::firmware::FirmwareImage;
use hcflasher_core::fota::{flash_fota, FlashEvent, FlashOptions};
use hcflasher_core::transport::{
    list_flash_devices, open_device, DeviceId, DeviceInfo, DeviceSource, Transport,
};

/// Serialized form of [`hcflasher_core::transport::DeviceInfo`] for the UI.
#[derive(Serialize)]
pub struct DeviceRow {
    /// Transport to use for reopening: `driver` or `libusb`.
    kind: &'static str,
    /// Reopen identity (symlink for driver devices, `bus:addr` otherwise).
    id: String,
    /// Human-readable device label.
    label: String,
    serial: Option<String>,
}

/// Enumerate attachable HCProgrammer dongles.
#[tauri::command]
pub fn list_devices() -> Result<Vec<DeviceRow>, String> {
    list_flash_devices()
        .map(|devs| devs.into_iter().map(device_row).collect())
        .map_err(|e| e.to_string())
}

/// Map a discovered device onto its UI row + reopen identity.
fn device_row(d: DeviceInfo) -> DeviceRow {
    match d.source {
        DeviceSource::Driver => {
            let symlink = d.path.unwrap_or_default();
            let label = "厂商驱动 (HiChip16xxUSB)".into();
            DeviceRow { kind: "driver", id: symlink, label, serial: d.serial }
        }
        DeviceSource::LibUsb => DeviceRow {
            kind: "libusb",
            id: format!("{}:{}", d.bus, d.address),
            label: "WinUSB/libusb".into(),
            serial: d.serial,
        },
    }
}

/// Parse a libusb row id back into its bus/address pair.
fn parse_usb_id(id: &str) -> Result<DeviceId, String> {
    let (bus, address) = id
        .split_once(':')
        .ok_or_else(|| format!("设备标识格式错误: {id}"))?;
    let bus: u8 = bus.parse().map_err(|_| format!("bus 无效: {bus}"))?;
    let address: u8 = address.parse().map_err(|_| format!("address 无效: {address}"))?;
    Ok(DeviceId::Usb { bus, address })
}

/// One flashing job, keyed by device id.
pub struct JobRegistry {
    handles: Mutex<Vec<(String, JoinHandle<()>)>>,
    /// Devices captured by the watcher and held open until a flash job
    /// claims them. Keyed by the device row id.
    held: Mutex<HashMap<String, Box<dyn Transport>>>,
    /// Devices with a flash session in progress. The watcher must not
    /// touch these: a second CreateFile on the same device can reset the
    /// vendor driver's pipe state and invalidate the session handle
    /// (observed as `ReadFile: 句柄无效` mid-flash).
    active: Mutex<HashSet<String>>,
}

/// Spawn the always-on device watcher (Windows; other platforms no-op).
///
/// The dongle only presents its USB device for a short window after power
/// up or reset (the original grabs it immediately and keeps the handle).
/// The watcher polls fast, opens newly-seen vendor-driver devices right
/// away and parks them in [`JobRegistry::held`] so a flash started later
/// still has a live session. Failed opens (stale registry entries, device
/// momentarily absent) are retried silently on every tick.
#[cfg(windows)]
pub fn spawn_watcher(app: AppHandle) {
    use std::collections::HashSet;
    use std::time::Duration;
    // AppHandle::state() 需要 Manager trait;此函数仅在 Windows 编译,
    // 导入放在函数内以免 Linux 构建出现未用导入。
    use tauri::Manager;
    // 启动即输出注册表诊断(说明为什么有/没有厂商驱动接口)
    for line in hcflasher_core::win_driver::diag_lines() {
        let _ = app.emit(
            "flash://event",
            FlashEventPayload::new("watcher", "diag", line.message, None, match line.level {
                "warn" => LogLevel::Warn,
                "dbg" => LogLevel::Debug,
                _ => LogLevel::Info,
            }),
        );
    }
    // 日志去重集合:同一 symlink 的失败警告只打一次;成功后移除。
    // 注意:失败本身不做永久拉黑 —— 目标处理 0xA5 锁存约需 1 秒
    // (期间枚举可能消失再回来),必须每轮重试。
    let mut warned: HashSet<String> = HashSet::new();
    // 锁存策略(v0.2.46,对齐原版 FSM 语义,完整证据见
    // docs/latch-mechanism-original.md):原版 = WM_DEVICECHANGE 到达即
    // CreateFileW + 单笔写 0xA5,无门控、无延迟、无读回,写后彻底静默;
    // "CPU 保持等待"由设备端寄存器粘滞自持。RESET 后首次枚举的 ~1.05s
    // ROM 阶段过渡是正常流程(锁存拦不住,寄存器跨过渡持久),迭代 2
    // 锁住即永久自持 —— 梯子跟随 = 消失逐出 + 重枚举重锁,天然覆盖。
    // 关键教训:v0.2.38 的 +300ms 回显读落在过渡窗口内楔死 ROM IN 通道
    // (v0.2.38 抓包 dev 54 全周期零 OUT、IN 挂 4.5s),v0.2.46 起移除。
    std::thread::spawn(move || loop {
        let state: State<'_, JobRegistry> = app.state();
        // 会话互斥:烧写进行中的设备绝不开第二个句柄
        let active = state.active.lock().expect("active lock").clone();
        // 快路径:只扫 SetupDi/注册表(不走 rusb,保证 100ms 节奏)
        let scan = hcflasher_core::win_driver::list_driver_devices();
        let present: std::collections::HashSet<String> =
            scan.iter().filter_map(|d| d.path.clone()).collect();
        // 死句柄逐出(纯在线检查):设备从枚举消失即刻逐出(对齐原版 FSM
        // 移除路径关句柄),重枚举即重新捕获 + 重写 0xA5(原版空闲重连
        // 每次都重锁,见 docs/latch-mechanism-original.md §6)。
        {
            let mut held = state.held.lock().expect("held lock");
            let dead: Vec<String> = held
                .keys()
                .filter(|k| !active.contains(*k) && !present.contains(*k))
                .cloned()
                .collect();
            for k in dead {
                held.remove(&k);
                let _ = app.emit(
                    "flash://event",
                    FlashEventPayload::new(
                        &k,
                        "evicted",
                        "设备已从枚举中消失,逐出待重新捕获(梯子迭代)".to_string(),
                        None,
                        LogLevel::Warn,
                    ),
                );
            }
        }
        'device: for d in scan {
            let Some(symlink) = d.path else { continue };
            if active.contains(&symlink) {
                continue;
            }
            let state: State<'_, JobRegistry> = app.state();
            let mut held = state.held.lock().expect("held lock");
            if held.contains_key(&symlink) {
                continue;
            }
            match hcflasher_core::win_driver::DriverTransport::open(&symlink) {
                Ok(mut t) => {
                    // 会话建立(原版 FSM 语义):单笔写 0xA5 → 持有,写后
                    // 彻底静默(无门控、无回显;过渡窗口内读命令有楔死
                    // ROM IN 通道风险,见 docs/latch-mechanism-original.md §9)。
                    if let Err(e) =
                        t.write_mem(hcflasher_core::protocol::REG_GPIO_RESET, &[0xA5])
                    {
                        if warned.insert(symlink.clone()) {
                            let _ = app.emit(
                                "flash://event",
                                FlashEventPayload::new(
                                    &symlink,
                                    "hold-failed",
                                    format!("0xA5 锁存写入失败: {e}(设备可能已离开,持续重试)"),
                                    None,
                                    LogLevel::Warn,
                                ),
                            );
                        }
                        continue 'device;
                    }
                    warned.remove(&symlink);
                    held.insert(symlink.clone(), Box::new(t));
                    let _ = app.emit(
                        "device://held",
                        FlashEventPayload::new(
                            &symlink,
                            "held",
                            "发现厂商驱动设备,0xA5 锁存,句柄已持有(无门控无回显,写后静默)"
                                .to_string(),
                            None,
                            LogLevel::Ok,
                        ),
                    );
                }
                Err(e) => {
                    // 每实例只警告一次,之后静默重试
                    if warned.insert(symlink.clone()) {
                        let _ = app.emit(
                            "flash://event",
                            FlashEventPayload::new(
                                &symlink,
                                "hold-failed",
                                format!("接口实例打开失败(持续重试中): {e}"),
                                None,
                                LogLevel::Warn,
                            ),
                        );
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    });
}

/// Non-Windows placeholder (no vendor-driver devices exist there).
#[cfg(not(windows))]
pub fn spawn_watcher(_app: AppHandle) {}

/// Log level of an event line, mirroring the UI's log tags.
#[derive(Serialize, Clone, Copy)]
pub enum LogLevel {
    /// Success / completion.
    Ok,
    /// Normal progress.
    Info,
    /// Recoverable oddity worth seeing.
    Warn,
    /// High-frequency detail (chunk transfers).
    Debug,
    /// Failure.
    Err,
}

/// Event payload pushed to the window (`flash://event`).
#[derive(Serialize, Clone)]
pub struct FlashEventPayload {
    /// Device row id the event belongs to.
    pub device: String,
    /// Event kind, e.g. `chip`, `progress`, `chunk`, `finished`, `failed`.
    pub kind: String,
    /// Human-readable message with parameter values.
    pub message: String,
    /// Progress percentage when present (0-100).
    pub percent: Option<u8>,
    /// Log level for the UI tag.
    pub level: LogLevel,
}

impl FlashEventPayload {
    fn new(device: &str, kind: &str, message: String, percent: Option<u8>, level: LogLevel) -> Self {
        Self {
            device: device.to_string(),
            kind: kind.to_string(),
            message,
            percent,
            level,
        }
    }

    fn from_event(device: &str, event: &FlashEvent) -> Self {
        match event {
            FlashEvent::ChipId { id, family } => Self::new(
                device,
                "chip",
                format!("读芯片 ID @ 0xB8800000 → {id:#010x} → {family}"),
                None,
                LogLevel::Info,
            ),
            FlashEvent::WatchdogDisabled => Self::new(
                device,
                "watchdog",
                String::from("看门狗禁用实验: 0xB8818504 ← 0 已写入"),
                None,
                LogLevel::Warn,
            ),
            FlashEvent::SessionMagic { previous, written, final_word } => Self::new(
                device,
                "session",
                if *written {
                    format!(
                        "会话标记 0xB8818A00 原值 0x{previous:04X} ≠ 0x1995 → host 整字补写,读回 0x{final_word:08X}(应含 A5 锁存字节)"
                    )
                } else {
                    format!("会话标记 0xB8818A00 = 0x{final_word:08X} ✓(ROM 已写 0x1995,无需补)")
                },
                None,
                if *written { LogLevel::Warn } else { LogLevel::Debug },
            ),
            FlashEvent::UpdaterWait { elapsed_s, device_present } => Self::new(
                device,
                "run",
                if *device_present {
                    format!("EXEC 已发出,目标在位但 alive 未出现(等待中,已 {elapsed_s}s)")
                } else {
                    format!(
                        "EXEC 已发出,目标未回到 USB 会话 —— updater 自主烧写 NOR 中(请勿断电,已 {elapsed_s}s)"
                    )
                },
                None,
                LogLevel::Info,
            ),
            FlashEvent::WaitDiag { marker, marker_ok, device_present: _ } => Self::new(
                device,
                "run",
                if !marker_ok {
                    "EXEC 后诊断:会话标记读取失败".to_string()
                } else if *marker == 0x1995 {
                    "EXEC 后诊断:会话标记 0x1995 ✓(updater 会话检查应通过)".to_string()
                } else if *marker == 0xE66A {
                    "EXEC 后诊断:会话标记 = 0xE66A ✗(updater 会话检查已超时失败 —— 锁存/标记链路仍差一环)".to_string()
                } else {
                    format!("EXEC 后诊断:会话标记 = 0x{marker:04X}(非常规值)")
                },
                None,
                if *marker_ok && *marker == 0x1995 { LogLevel::Debug } else { LogLevel::Warn },
            ),
            FlashEvent::BootParamsProbe { magic, dst, opts, flag, fw_size, ok } => Self::new(
                device,
                "probe",
                format!(
                    "boot 参数探针: magic={magic:#010x} dst={dst:#010x} opts={opts:#010x}                      flag={flag:#010x} size={fw_size:#010x} {}",
                    if *ok { "✓" } else { "✗ 已破坏" }
                ),
                None,
                if *ok { LogLevel::Debug } else { LogLevel::Err },
            ),
            FlashEvent::DownloadFotaDone => Self::new(
                device,
                "fota",
                String::from("Download FOTA success"),
                None,
                LogLevel::Ok,
            ),
            FlashEvent::RunUpdater => Self::new(
                device,
                "run",
                String::from("Run Updater(EXEC → 0xA0001000,等待存活握手)"),
                None,
                LogLevel::Info,
            ),
            FlashEvent::RunUpdaterOk => Self::new(
                device,
                "run",
                String::from("Run Updater success · alive = 0xEEEEAAAA"),
                None,
                LogLevel::Ok,
            ),
            FlashEvent::PostMortem { code_intact, bss_zero, alive_value, code_head, bss_head } => {
                let hexs = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
                Self::new(
                    device,
                    "postmortem",
                    format!(
                        "死后探针: 代码区{} BSS{} alive=0x{alive_value:08x} · 代码头 {} · BSS头 {}",
                        if *code_intact { "完好" } else { "被修改" },
                        if *bss_zero { "已清零(CPU 跑过 crt0)" } else { "未清零(CPU 未执行)" },
                        hexs(code_head),
                        hexs(bss_head)
                    ),
                    None,
                    LogLevel::Err,
                )
            }
            FlashEvent::RunUpdaterFail => Self::new(
                device,
                "run",
                String::from("Run Updater fail · 存活握手超时"),
                None,
                LogLevel::Err,
            ),
            FlashEvent::UpgradeOngoing => Self::new(
                device,
                "run",
                String::from("Upgrade on-going(信箱流式传输开始)"),
                None,
                LogLevel::Info,
            ),
            FlashEvent::SessionLatched => Self::new(
                device,
                "latch",
                String::from("0xA5 锁存写入完成,目标已保持在烧录会话"),
                None,
                LogLevel::Ok,
            ),
            FlashEvent::CrcFixed { old, new } => Self::new(
                device,
                "crc",
                format!("固件 CRC 修复: {old:#010x} → {new:#010x}"),
                None,
                LogLevel::Info,
            ),
            FlashEvent::DdrInit { ddr_size } => Self::new(
                device,
                "ddr",
                format!("DDR init 完成 · 设备 DDR = {ddr_size:#x} 字节"),
                None,
                LogLevel::Ok,
            ),
            FlashEvent::UpdaterWritten { bytes } => Self::new(
                device,
                "updater",
                format!("写 updater ({bytes} 字节) → 0xA0001000"),
                None,
                LogLevel::Info,
            ),
            FlashEvent::FotaMode { full } => Self::new(
                device,
                "mode",
                if *full {
                    String::from("DDR 足够 → 整包 FOTA 直写 0xA0400000")
                } else {
                    String::from("仅预写 0x40 字节 FOTA 头 → 0xA0000F00, 设备端拉流 (未测得 DDR 容量或容量偏小)")
                },
                None,
                if *full { LogLevel::Info } else { LogLevel::Warn },
            ),
            FlashEvent::UpdaterAlive => Self::new(
                device,
                "alive",
                String::from("0x800001FC = 0xEEEEAAAA · updater 已就绪"),
                None,
                LogLevel::Ok,
            ),
            FlashEvent::Progress { percent } => Self::new(
                device,
                "progress",
                format!("进度 {percent}% (设备端回报)"),
                Some(*percent),
                LogLevel::Debug,
            ),
            FlashEvent::ChunkServed { offset, bytes, dst, crc } => Self::new(
                device,
                "chunk",
                format!("chunk offset={offset:#010x} nbytes={bytes:#x} dst={dst:#010x} crc={crc:#010x}"),
                None,
                LogLevel::Debug,
            ),
            FlashEvent::FotaWriteProgress { written, total } => {
                let (written, total) = (*written, *total);
                let percent = (written * 100).checked_div(total).unwrap_or(0).min(99);
                Self::new(
                    device,
                    "fotawrite",
                    format!("整包 FOTA 直写 DDR: {written:#010x}/{total:#010x} 字节"),
                    Some(percent as u8),
                    LogLevel::Debug,
                )
            }
            FlashEvent::VerifySlice { offset, bytes, ok } => Self::new(
                device,
                "verify",
                if *ok {
                    format!("写入校验 ✓ @ {offset:#010x} ({bytes} 字节读回一致)")
                } else {
                    format!("写入校验 ✗ @ {offset:#010x}")
                },
                None,
                if *ok { LogLevel::Debug } else { LogLevel::Err },
            ),
            FlashEvent::Finished { code } => {
                if *code == 0 {
                    Self::new(device, "finished", String::from("FINISH = 0 · 写复位 GPIO · 烧写成功 ✓"), Some(100), LogLevel::Ok)
                } else {
                    Self::new(device, "finished", format!("FINISH = {code:#x} · 设备报错"), None, LogLevel::Err)
                }
            }
        }
    }
}

/// File size in bytes, for the firmware card preview.
#[tauri::command]
pub fn firmware_size(path: String) -> Result<u64, String> {
    let meta = std::fs::metadata(&path).map_err(|e| format!("读取文件失败: {e}"))?;
    if !meta.is_file() {
        return Err("不是常规文件".into());
    }
    Ok(meta.len())
}

/// Firmware metadata for the firmware card: size, fixed CRC, container
/// marker, `ddrinfo` location and modification time.
#[tauri::command]
pub fn firmware_info(path: String) -> Result<FirmwareInfo, String> {
    use hcflasher_core::firmware::FirmwareImage;

    let meta = std::fs::metadata(&path).map_err(|e| format!("读取文件失败: {e}"))?;
    if !meta.is_file() {
        return Err("不是常规文件".into());
    }
    let data = std::fs::read(&path).map_err(|e| format!("读取文件失败: {e}"))?;
    let mut image = FirmwareImage::new(data);
    let crc = image.fix_crc();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    let hdr = image.header_fields();
    Ok(FirmwareInfo {
        size: image.size(),
        crc,
        container: image.is_container(),
        ddrinfo: image.ddrinfo_offset(),
        mtime_unix: mtime,
        version_raw: hdr.as_ref().map(|h| h.version).unwrap_or(0),
        product: hdr.as_ref().map(|h| h.board.clone()).unwrap_or_default(),
        compress_type: hdr.as_ref().map(|h| h.compress_type).unwrap_or(0),
        ignore_version_check: hdr.as_ref().map(|h| h.ignore_version_check).unwrap_or(0),
        ignore_version_update: hdr.as_ref().map(|h| h.ignore_version_update).unwrap_or(0),
        payload_size: hdr.as_ref().map(|h| h.payload_size).unwrap_or(0),
    })
}

/// Serialized [`hcflasher_core::firmware`] facts shown on the firmware card.
#[derive(Serialize)]
pub struct FirmwareInfo {
    size: usize,
    crc: u32,
    container: bool,
    ddrinfo: Option<usize>,
    mtime_unix: Option<u64>,
    version_raw: u32,
    product: String,
    compress_type: u8,
    ignore_version_check: u8,
    ignore_version_update: u8,
    payload_size: u32,
}

/// Dump key DDR regions (boot params, updater, FOTA) to files for
/// offline comparison with the original tool's writes.
#[tauri::command]
pub fn snapshot_ddr(app: AppHandle, state: State<'_, JobRegistry>, kind: String, id: String) -> Result<String, String> {
    let device_id: DeviceId = match kind.as_str() {
        "driver" => DeviceId::DriverPath { symlink: id.clone() },
        "libusb" => parse_usb_id(&id)?,
        other => return Err(format!("未知设备类型: {other}")),
    };
    let job_key = id.clone();
    state
        .active
        .lock()
        .map_err(|_| "active registry poisoned")?
        .insert(job_key.clone());
    let app2 = app.clone();
    std::thread::spawn(move || {
        let job_key2 = job_key.clone();
        let emit = |msg: String, level: LogLevel| {
            let _ = app2.emit(
                "flash://event",
                FlashEventPayload::new(&job_key2, "snapshot", msg, None, level),
            );
        };
        let mut transport = match open_device(&device_id) {
            Ok(t) => t,
            Err(e) => {
                emit(format!("打开设备失败: {e}"), LogLevel::Err);
                let _ = app2.state::<JobRegistry>().active.lock().unwrap().remove(&job_key);
                return;
            }
        };
        use tauri::Manager;
        use hcflasher_core::protocol::{REG_CHIP_ID, REG_GPIO_RESET};
        let _ = transport.write_mem(REG_GPIO_RESET, &[0xA5]);
        let mut id_buf = [0u8; 4];
        if transport.read_mem(REG_CHIP_ID, &mut id_buf).is_err() {
            emit("读芯片 ID 失败".into(), LogLevel::Err);
            return;
        }
        let chip = u32::from_le_bytes(id_buf);
        emit(format!("芯片 ID {chip:#010x}"), LogLevel::Info);
        // boot 参数块
        let mut boot = [0u8; 0x400];
        if transport.read_mem(0xA000_0000, &mut boot).is_err() {
            emit("读 boot 参数块失败".into(), LogLevel::Err);
            return;
        }
        let fw_size = u32::from_le_bytes(boot[0x1f0..0x1f4].try_into().unwrap()) as usize;
        let dst = u32::from_le_bytes(boot[0x1f4..0x1f8].try_into().unwrap());
        emit(
            format!("boot 参数: fw_size={fw_size:#x} dst={dst:#x} alive=0x{:08x}", {
                u32::from_le_bytes(boot[0x1fc..0x200].try_into().unwrap())
            }),
            LogLevel::Info,
        );
        // 输出目录:exe 旁 dumps/
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let out_dir = exe_dir.join("dumps");
        let _ = std::fs::create_dir_all(&out_dir);
        let save = |name: &str, addr: u32, len: usize, t: &mut dyn hcflasher_core::transport::Transport| -> Result<String, String> {
            let mut buf = vec![0u8; len];
            t.read_mem(addr, &mut buf)
                .map_err(|e| format!("读 {addr:#010x} 失败: {e}"))?;
            let p = out_dir.join(name);
            std::fs::write(&p, &buf).map_err(|e| format!("写 {name} 失败: {e}"))?;
            Ok(p.display().to_string())
        };
        match save("dump-boot.bin", 0xA000_0000, 0x400, transport.as_mut()) {
            Ok(p) => emit(format!("boot 块已保存: {p}"), LogLevel::Ok),
            Err(e) => emit(e, LogLevel::Err),
        }
        match save("dump-updater.bin", 0xA000_1000, 0x82000, transport.as_mut()) {
            Ok(p) => emit(format!("updater 区已保存: {p}"), LogLevel::Ok),
            Err(e) => emit(e, LogLevel::Err),
        }
        if fw_size > 0 && fw_size < 0x8000000 {
            let mut written = 0usize;
            while written < fw_size {
                let n = (fw_size - written).min(0x40000);
                let addr = dst.saturating_add(written as u32);
                match save(
                    &format!("dump-fota-part{:02}.bin", written / 0x40000),
                    addr,
                    n,
                    transport.as_mut(),
                ) {
                    Ok(p) => emit(format!("FOTA 片段已保存: {p}"), LogLevel::Ok),
                    Err(e) => {
                        emit(e, LogLevel::Err);
                        break;
                    }
                }
                written += n;
            }
        }
        emit("DDR 快照完成".into(), LogLevel::Ok);
        let _ = app2.state::<JobRegistry>().active.lock().unwrap().remove(&job_key);
    });
    Ok(id)
}

/// Run the registry diagnostic report and emit it as log lines.
#[tauri::command]
pub fn run_diag(app: AppHandle) {
    #[cfg(windows)]
    for line in hcflasher_core::win_driver::diag_lines() {
        let _ = app.emit(
            "flash://event",
            FlashEventPayload::new(
                "diag",
                "diag",
                line.message,
                None,
                match line.level {
                    "warn" => LogLevel::Warn,
                    "dbg" => LogLevel::Debug,
                    _ => LogLevel::Info,
                },
            ),
        );
    }
    #[cfg(not(windows))]
    let _ = app;
}

/// Persist an exported log file chosen through the save dialog.
#[tauri::command]
pub fn export_log(path: String, content: String) -> Result<String, String> {
    std::fs::write(&path, content).map_err(|e| format!("写入日志失败: {e}"))?;
    Ok(path)
}

/// Resolved path of the on-disk full log: `hcflasher.log` next to the exe
/// (portable-friendly, easy to find); falls back to the app-data directory
/// when the exe directory is not writable.
static LOG_FILE_PATH: OnceLock<PathBuf> = OnceLock::new();

fn resolve_log_file_path() -> PathBuf {
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        let p = dir.join("hcflasher.log");
        if std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .is_ok()
        {
            return p;
        }
    }
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|_| std::env::temp_dir());
    let dir = base.join("hcflasher");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("hcflasher.log")
}

/// Resolved on-disk log path, so the UI can tell the user where logs land.
#[tauri::command]
pub fn log_file_path() -> String {
    LOG_FILE_PATH
        .get_or_init(resolve_log_file_path)
        .display()
        .to_string()
}

/// Append one preformatted log line to `hcflasher.log`. The file records
/// **all** levels (independent of the UI filter); rotates to `.old` at 16 MiB.
/// Append-per-call (no long-lived handle): resilient to the user deleting or
/// swapping the file while the app runs.
#[tauri::command]
pub fn append_log_file(text: String) -> Result<String, String> {
    const ROTATE_LIMIT: u64 = 16 * 1024 * 1024;
    let path = LOG_FILE_PATH.get_or_init(resolve_log_file_path);
    if let Ok(meta) = std::fs::metadata(path.as_path())
        && meta.len() > ROTATE_LIMIT
    {
        let old = path.with_extension("log.old");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(path.as_path(), &old);
    }
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path.as_path())
        .map_err(|e| format!("打开日志文件失败({}): {e}", path.display()))?;
    writeln!(f, "{text}").map_err(|e| format!("写入日志文件失败: {e}"))?;
    Ok(path.display().to_string())
}

/// Start flashing `firmware_path` on the dongle identified by
/// `kind` (`driver` | `libusb`) + `id` (as returned by `list_devices`).
///
/// Runs on a background thread; progress arrives via `flash://event`
/// window events. One job per dongle at a time.
#[tauri::command]
pub fn flash_device(
    app: AppHandle,
    state: State<'_, JobRegistry>,
    kind: String,
    id: String,
    firmware_path: String,
) -> Result<String, String> {
    let device_id: DeviceId = match kind.as_str() {
        "driver" => DeviceId::DriverPath { symlink: id.clone() },
        "libusb" => parse_usb_id(&id)?,
        other => return Err(format!("未知设备类型: {other}")),
    };
    let key = id;
    {
        let handles = state.handles.lock().map_err(|_| "job registry poisoned")?;
        if handles.iter().any(|(k, _)| *k == key) {
            return Err(format!("设备 {key} 正在烧写中"));
        }
    }
    let path = PathBuf::from(&firmware_path);
    let data = std::fs::read(&path).map_err(|e| format!("读取固件失败: {e}"))?;
    if data.len() < 0x40 {
        return Err("固件文件太小(不足 0x40 字节头)".into());
    }
    // 旁路实验配置:<固件名>.hcflasher.json(可选)
    // { "skip_fota_download": true, "updater_source": "builtin", "boot_opts": "0xAAAA5555" }
    let sidecar = PathBuf::from(&firmware_path).with_extension("hcflasher.json");
    let mut skip_fota = false;
    let mut watchdog_disable = false;
    let mut updater_source = String::from("embedded");
    let mut boot_opts_str = String::new();
    if let Ok(txt) = std::fs::read_to_string(&sidecar)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
    {
        skip_fota = v.get("skip_fota_download").and_then(|x| x.as_bool()).unwrap_or(false);
        watchdog_disable = v.get("watchdog_disable").and_then(|x| x.as_bool()).unwrap_or(false);
        updater_source = v.get("updater_source").and_then(|x| x.as_str()).unwrap_or("embedded").to_string();
        boot_opts_str = v.get("boot_opts").and_then(|x| x.as_str()).unwrap_or_default().to_string();
        let _ = app.emit(
            "flash://event",
            FlashEventPayload::new(
                &key,
                "config",
                format!("旁路配置已加载: skip_fota={skip_fota} updater={updater_source}"),
                None,
                LogLevel::Warn,
            ),
        );
    }
    let job_key = key.clone();
    let cfg_skip_fota = skip_fota;
    let cfg_watchdog = watchdog_disable;
    let cfg_updater_source = updater_source.clone();
    let cfg_boot_opts = if boot_opts_str.is_empty() {
        None
    } else {
        u32::from_str_radix(boot_opts_str.trim_start_matches("0x"), 16).ok()
    };
    state
        .active
        .lock()
        .map_err(|_| "active registry poisoned")?
        .insert(key.clone());
    // Prefer a device captured by the watcher (the brief enumeration window
    // has likely closed by now); fall back to opening fresh inside the job.
    let held = state
        .held
        .lock()
        .map_err(|_| "held registry poisoned")
        .ok()
        .and_then(|mut h| h.remove(&key));
    let handle = std::thread::spawn(move || {
        // dongle 重枚举会销毁会话句柄(目标复位后 DDR 内容也全部丢失),
        // 所以传输层中断后必须从头重跑整个流程 —— 与原版"断线 → 重新
        // 打开 → 重新触发"的收敛循环等价。最多 3 次。
        const MAX_ATTEMPTS: usize = 3;
        let mut held = held;
        let mut attempt = 0usize;
        loop {
            attempt += 1;
            let mut was_held = false;
            let mut transport = match held.take() {
                Some(t) => {
                    was_held = true;
                    t
                }
                None => {
                    // 重试轮次(attempt>1)= 前一轮烧写中传输中断:目标正在
                    // 重枚举(原版抓包 ~1s),轮询等待回归而不是立即放弃;
                    // 首轮打开失败则维持原语义(设备本来就不在)。
                    let deadline = (attempt > 1).then(|| {
                        std::time::Instant::now() + std::time::Duration::from_secs(10)
                    });
                    let mut opened = None;
                    let mut last_err = None;
                    loop {
                        match open_device(&device_id) {
                            Ok(t) => {
                                opened = Some(t);
                                break;
                            }
                            Err(e) => {
                                last_err = Some(e);
                                match deadline {
                                    Some(d) if std::time::Instant::now() < d => {
                                        std::thread::sleep(std::time::Duration::from_millis(250));
                                    }
                                    _ => break,
                                }
                            }
                        }
                    }
                    match opened {
                        Some(t) => t,
                        None => {
                            let e = last_err.expect("at least one open attempt");
                            let hint = if e.to_string().contains("not supported") {
                                " (提示: 请使用设备列表里\"厂商驱动\"类型的条目)"
                            } else {
                                ""
                            };
                            let _ = app.emit(
                                "flash://event",
                                FlashEventPayload::new(
                                    &job_key,
                                    "failed",
                                    format!("打开设备失败: {e}{hint}"),
                                    None,
                                    LogLevel::Err,
                                ),
                            );
                            break;
                        }
                    }
                }
            };
            let _ = app.emit(
                "flash://event",
                FlashEventPayload::new(
                    &job_key,
                    "flash",
                    format!(
                        "开始烧写 · 第 {attempt}/{MAX_ATTEMPTS} 轮{}",
                        if was_held { "(复用 watcher 已持会话)" } else { "(新开 USB 会话)" }
                    ),
                    None,
                    LogLevel::Info,
                ),
            );
            let mut image = FirmwareImage::new(data.clone());
            let app2 = app.clone();
            let job_key2 = job_key.clone();
            let mut on_event = move |e: FlashEvent| {
                let _ = app2.emit("flash://event", FlashEventPayload::from_event(&job_key2, &e));
            };
            let options = FlashOptions {
                // watcher 捕获时已写 0xA5:会话内不重复锁存(原版每会话一次)
                session_already_latched: was_held,
                skip_fota_download: cfg_skip_fota,
                watchdog_disable: cfg_watchdog,
                boot_opts: cfg_boot_opts.unwrap_or(hcflasher_core::protocol::BOOT_OPTS_USB),
                updater_source: cfg_updater_source.clone(),
                ..FlashOptions::default()
            };
            let result = flash_fota(transport.as_mut(), &mut image, &options, &mut on_event);
            match result {
                Ok(()) => break,
                Err(e) => {
                    let retryable = matches!(e, hcflasher_core::fota::FlashError::Transport(_))
                        && attempt < MAX_ATTEMPTS;
                    if retryable {
                        let _ = app.emit(
                            "flash://event",
                            FlashEventPayload::new(
                                &job_key,
                                "retry",
                                format!(
                                    "传输中断({e}) · 目标 USB 会话重枚举,等待设备回归后重试 {attempt}/{MAX_ATTEMPTS}"
                                ),
                                None,
                                LogLevel::Warn,
                            ),
                        );
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        continue;
                    }
                    let _ = app.emit(
                        "flash://event",
                        FlashEventPayload::new(
                            &job_key,
                            "failed",
                            format!("烧写失败: {e}"),
                            None,
                            LogLevel::Err,
                        ),
                    );
                    break;
                }
            }
        }
    });
    state
        .handles
        .lock()
        .map_err(|_| "job registry poisoned")?
        .push((key.clone(), handle));
    Ok(key)
}

/// Reap finished worker threads (called opportunistically from the UI). (called opportunistically from the UI).
#[tauri::command]
pub fn reap_jobs(state: State<'_, JobRegistry>) -> usize {
    let Ok(mut handles) = state.handles.lock() else {
        return 0;
    };
    let before = handles.len();
    handles.retain(|(_, h)| !h.is_finished());
    before - handles.len()
}

/// Register the Tauri commands and job registry.
pub fn register(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder.manage(JobRegistry {
        handles: Mutex::new(Vec::new()),
        held: Mutex::new(HashMap::new()),
        active: Mutex::new(HashSet::new()),
    })
    .invoke_handler(tauri::generate_handler![
        list_devices,
        firmware_size,
        firmware_info,
        export_log,
        log_file_path,
        append_log_file,
        run_diag,
        snapshot_ddr,
        flash_device,
        reap_jobs,
    ])
}
