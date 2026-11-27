//! Everything the UI can ask for.
//!
//! Device work goes through [`hcflasher_core`]; flashing runs on a worker
//! thread per dongle and reports progress through the `flash://event`
//! window event.

use std::collections::HashMap;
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
    use std::time::Duration;
    std::thread::spawn(move || loop {
        if let Ok(devices) = list_flash_devices() {
            let state: State<'_, JobRegistry> = app.state();
            let mut held = state.held.lock().expect("held lock");
            for d in devices {
                let DeviceInfo { source: DeviceSource::Driver, path: Some(symlink), .. } = d else {
                    continue;
                };
                if held.contains_key(&symlink) {
                    continue;
                }
                if let Ok(t) = hcflasher_core::win_driver::DriverTransport::open(&symlink) {
                    held.insert(symlink.clone(), Box::new(t));
                    let _ = app.emit(
                        "device://held",
                        FlashEventPayload {
                            device: symlink,
                            kind: "held".into(),
                            message: "已抢占并握住设备 (厂商驱动)".into(),
                            percent: None,
                        },
                    );
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    });
}

/// Non-Windows placeholder (no vendor-driver devices exist there).
#[cfg(not(windows))]
pub fn spawn_watcher(_app: AppHandle) {}

/// Event payload pushed to the window (`flash://event`).
#[derive(Serialize, Clone)]
pub struct FlashEventPayload {
    /// `bus:address` of the dongle the event belongs to.
    pub device: String,
    /// Event kind, e.g. `chip`, `progress`, `chunk`, `finished`, `failed`.
    pub kind: String,
    /// Human-readable message.
    pub message: String,
    /// Progress percentage when present (0-100).
    pub percent: Option<u8>,
}

impl FlashEventPayload {
    fn from_event(device: &str, event: &FlashEvent) -> Self {
        let (kind, message, percent) = match event {
            FlashEvent::ChipId { id, family } => {
                (String::from("chip"), format!("芯片识别 {family} (ID {id:#010x})"), None)
            }
            FlashEvent::DdrInit { ddr_size } => (
                String::from("ddr"),
                format!("DDR init 完成 (设备 DDR {ddr_size:#x} 字节)"),
                None,
            ),
            FlashEvent::UpdaterWritten { bytes } => (
                String::from("updater"),
                format!("Updater 已写入 DDR ({bytes} 字节)"),
                None,
            ),
            FlashEvent::FotaMode { full } => (
                String::from("mode"),
                if *full {
                    String::from("整包 FOTA 直写 DDR 模式")
                } else {
                    String::from("仅预写 FOTA 头, 由设备端 updater 拉流")
                },
                None,
            ),
            FlashEvent::UpdaterAlive => {
                (String::from("alive"), String::from("设备端 updater 已就绪"), None)
            }
            FlashEvent::Progress { percent } => (
                String::from("progress"),
                format!("进度 {percent}%"),
                Some(*percent),
            ),
            FlashEvent::ChunkServed { offset, bytes } => (
                String::from("chunk"),
                format!("已传输 {offset:#010x} 起 {bytes} 字节"),
                None,
            ),
            FlashEvent::Finished { code } => {
                if *code == 0 {
                    (String::from("finished"), String::from("升级成功"), Some(100))
                } else {
                    (String::from("finished"), format!("设备返回错误码 {code:#x}"), None)
                }
            }
        };
        Self {
            device: device.to_string(),
            kind,
            message,
            percent,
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
    // Prefer a device captured by the watcher (the brief enumeration window
    // has likely closed by now); fall back to opening fresh inside the job.
    let held = state
        .held
        .lock()
        .map_err(|_| "held registry poisoned")
        .ok()
        .and_then(|mut h| h.remove(&key));
    let handle = std::thread::spawn(move || {
        let mut transport = match held {
            Some(t) => t,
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
                        FlashEventPayload {
                            device: job_key.clone(),
                            kind: "failed".into(),
                            message: format!("打开设备失败: {e}{hint}"),
                            percent: None,
                        },
                    );
                    return;
                }
            },
        };
        let mut image = FirmwareImage::new(data);
        let app2 = app.clone();
        let job_key2 = job_key.clone();
        let mut on_event = move |e: FlashEvent| {
            let _ = app2.emit("flash://event", FlashEventPayload::from_event(&job_key2, &e));
        };
        let options = FlashOptions::default();
        let result = flash_fota(transport.as_mut(), &mut image, &options, &mut on_event);
        if let Err(e) = result {
            let _ = app.emit(
                "flash://event",
                FlashEventPayload {
                    device: job_key,
                    kind: "failed".into(),
                    message: format!("烧写失败: {e}"),
                    percent: None,
                },
            );
        }
    });
    state
        .handles
        .lock()
        .map_err(|_| "job registry poisoned")?
        .push((key.clone(), handle));
    Ok(key)
}

/// Reap finished worker threads (called opportunistically from the UI).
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
    })
    .invoke_handler(tauri::generate_handler![
        list_devices,
        firmware_size,
        flash_device,
        reap_jobs,
    ])
}
