//! Everything the UI can ask for.
//!
//! Device work goes through [`hcflasher_core`]; flashing runs on a worker
//! thread per dongle and reports progress through the `flash://event`
//! window event.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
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
    let mut failed: HashSet<String> = HashSet::new();
    let mut tick: u64 = 0;
    std::thread::spawn(move || loop {
        tick += 1;
        let state: State<'_, JobRegistry> = app.state();
        // 会话互斥:烧写进行中的设备绝不开第二个句柄
        let active = state.active.lock().expect("active lock").clone();
        // 死句柄逐出:每 8 个 tick(~2s)对已持有句柄做一次廉价健康检查,
        // 失败即逐出 —— dongle 重枚举后下一轮能重新捕获(复刻原版
        // "打开 → 掉线 → 重开" 的收敛循环)。
        if tick % 8 == 0 {
            let mut held = state.held.lock().expect("held lock");
            let dead: Vec<String> = held
                .keys()
                .filter(|k| !active.contains(*k))
                .cloned()
                .collect();
            for k in dead {
                let Some(t) = held.remove(&k) else { continue };
                let mut t = t;
                let mut id = [0u8; 4];
                match t.read_mem(hcflasher_core::protocol::REG_CHIP_ID, &mut id) {
                    Ok(_) => {
                        held.insert(k, t); // 仍活着,放回
                    }
                    Err(e) => {
                        let _ = app.emit(
                            "flash://event",
                            FlashEventPayload::new(
                                &k,
                                "evicted",
                                format!("持有句柄已失效,逐出待重新捕获: {e}"),
                                None,
                                LogLevel::Warn,
                            ),
                        );
                    }
                }
            }
        }
        // 快路径:只扫 SetupDi/注册表(不走 rusb,保证 250ms 节奏)
        for d in hcflasher_core::win_driver::list_driver_devices() {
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
                    // 与原版一致:会话建立即写 0xA5 并做 0x5A 读回握手;
                    // 失败(设备刚离开/不在烧录模式)不保留句柄。
                    let latch_ok = (|| {
                        t.write_mem(hcflasher_core::protocol::REG_GPIO_RESET, &[0xA5])?;
                        let mut echo = [0u8; 1];
                        t.read_mem(hcflasher_core::protocol::REG_GPIO_RESET, &mut echo)?;
                        if echo[0] != 0x5A {
                            return Err(format!("读回 0x{:02X} ≠ 0x5A", echo[0]));
                        }
                        Ok(())
                    })();
                    match latch_ok {
                        Err(e) => {
                            if failed.insert(symlink.clone()) {
                                let _ = app.emit(
                                    "flash://event",
                                    FlashEventPayload::new(
                                        &symlink,
                                        "hold-failed",
                                        format!("0xA5/0x5A 握手失败(设备可能已离开,持续重试): {e}"),
                                        None,
                                        LogLevel::Warn,
                                    ),
                                );
                            }
                            continue;
                        }
                        Ok(()) => {}
                    }
                    held.insert(symlink.clone(), Box::new(t));
                    let _ = app.emit(
                        "device://held",
                        FlashEventPayload::new(
                            &symlink,
                            "held",
                            String::from("发现厂商驱动设备,0xA5/0x5A 握手 ✓,句柄已持有"),
                            None,
                            LogLevel::Ok,
                        ),
                    );
                }
                Err(e) => {
                    // 每实例只警告一次,之后静默重试
                    if failed.insert(symlink.clone()) {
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
            FlashEvent::SessionHandshakeFailed { echo } => Self::new(
                device,
                "latch",
                format!("0x5A 读回握手失败(实得 0x{echo:02X})· 目标不在烧录模式"),
                None,
                LogLevel::Err,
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
                LogLevel::Info,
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
                    LogLevel::Info,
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
                if *ok { LogLevel::Ok } else { LogLevel::Err },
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
    Ok(FirmwareInfo {
        size: image.size(),
        crc,
        container: image.is_container(),
        ddrinfo: image.ddrinfo_offset(),
        mtime_unix: mtime,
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
    let job_key = key.clone();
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
                None => match open_device(&device_id) {
                    Ok(t) => t,
                    Err(e) => {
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
                },
            };
            let mut image = FirmwareImage::new(data.clone());
            let app2 = app.clone();
            let job_key2 = job_key.clone();
            let mut on_event = move |e: FlashEvent| {
                let _ = app2.emit("flash://event", FlashEventPayload::from_event(&job_key2, &e));
            };
            let options = FlashOptions {
                // watcher 捕获时已写 0xA5:会话内不重复锁存(原版每会话一次)
                session_already_latched: was_held,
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
        run_diag,
        flash_device,
        reap_jobs,
    ])
}
