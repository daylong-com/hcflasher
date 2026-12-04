//! Everything the UI can ask for.
//!
//! Device work goes through [`hcflasher_core`]; flashing runs on a worker
//! thread per dongle and reports progress through the `flash://event`
//! window event.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use hcflasher_core::firmware::FirmwareImage;
use hcflasher_core::fota::{flash_fota, phase_of_event, FlashEvent, FlashOptions};
use hcflasher_core::transport::{list_flash_devices, open_device, DeviceId, Transport};

/// Serialized form of [`hcflasher_core::transport::DeviceInfo`] for the UI.
#[derive(Serialize)]
pub struct DeviceRow {
    /// Reopen identity: vendor-driver registry symlink.
    id: String,
    /// Human-readable device label(`HC16xx 烧录器 #N`,N = 扫描序号,1 基)。
    label: String,
    serial: Option<String>,
}

/// Enumerate attachable HCProgrammer dongles.
#[tauri::command]
pub fn list_devices() -> Result<Vec<DeviceRow>, String> {
    list_flash_devices()
        .map(|mut devs| {
            // 先按 symlink 排序再编号,保证扫描序号稳定
            // (SetupDi 枚举顺序不保证跨次一致)
            devs.sort_by(|a, b| a.symlink.cmp(&b.symlink));
            devs.into_iter()
                .enumerate()
                .map(|(i, d)| DeviceRow {
                    id: d.symlink,
                    label: format!("HC16xx 烧录器 #{}", i + 1),
                    serial: d.serial,
                })
                .collect()
        })
        .map_err(|e| e.to_string())
}

/// Watcher 自动烧录/连接门配置(前端设置面板;会话级,不落盘)。
///
/// 语义:
/// - `auto_start`:设备就绪(watcher 持有句柄)达到 `delay_secs` 秒后,
///   自动开始烧写"选中的固件 + 上次烧录选项";
/// - `delay_secs`:就绪到自动开烧的等待秒数(1..=60);
/// - `forbid_connect`:**全局连接门** —— 开启时禁止所有设备在任何状态
///   连接(watcher 不扫描、不捕获、不锁存,并逐出已持会话),关闭时
///   恢复正常扫描。**默认 false**。
///
/// 默认 {true, 3, false}。
#[derive(Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub struct WatcherCfg {
    auto_start: bool,
    delay_secs: u32,
    forbid_connect: bool,
    /// 烧写成功提示音(默认开)。
    sound_on: bool,
}

impl Default for WatcherCfg {
    fn default() -> Self {
        Self {
            auto_start: true,
            delay_secs: 3,
            forbid_connect: false,
            sound_on: true,
        }
    }
}

/// 上次手动烧录的固件与选项(watcher 自动烧录沿用)。
// 字段仅在 Windows watcher(自动烧录)读取;Linux 构建下允许未读。
#[derive(Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct LastFlash {
    firmware_path: String,
    skip_parts: Vec<String>,
    auto_reset: bool,
}

/// watcher 持有的设备会话:transport + 捕获时刻(自动烧录倒计时用)。
pub struct HeldEntry {
    pub transport: Box<dyn Transport>,
    /// 捕获(0xA5 锁存)完成时刻(仅 Windows watcher 读取)。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub since: Instant,
}

/// 任务结束插入 `suppress_auto` 后的冷却期:期间设备从枚举消失**不**解除
/// 自动烧录抑制。背景:自动复位(auto_reset)成功后看门狗踢出复位,设备
/// 会经历"消失 → 重捕获 → ROM 过渡再消失 → 再捕获"的梯子(真机实测
/// FINISH → 稳定重捕获 ≈ 5.4s);这段消失是我们自己造成的,不是用户
/// RESET,不能据此恢复自动烧录资格(真机 v0.3.0 实测:无冷却时每次
/// 烧完都重复烧)。冷却期过后的消失(用户 RESET/重新上电)照旧解除。
#[cfg(windows)]
const SUPPRESS_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(15);

/// One flashing job, keyed by device id.
pub struct JobRegistry {
    handles: Mutex<Vec<(String, JoinHandle<()>)>>,
    /// Devices captured by the watcher and held open until a flash job
    /// claims them. Keyed by the device symlink.
    held: Mutex<HashMap<String, HeldEntry>>,
    /// Devices with a flash session in progress. The watcher must not
    /// touch these: a second CreateFile on the same device can reset the
    /// vendor driver's pipe state and invalidate the session handle
    /// (observed as `ReadFile: 句柄无效` mid-flash). 任务线程结束即移除
    /// (随后插入 suppress_auto,自动烧录不再触发;冷却期后的设备消失
    /// 由 watcher 逐出逻辑解除)。
    active: Mutex<HashSet<String>>,
    /// watcher 自动烧录/连接门配置(每 tick 读取,前端可实时改)。
    watcher_cfg: Mutex<WatcherCfg>,
    /// 上次手动烧录的固件与选项(自动烧录的选项来源 + 固件回退来源)。
    last_flash: Mutex<Option<LastFlash>>,
    /// 界面当前选中的固件路径(固件读取成功即记录;自动烧录固件来源,
    /// 优先于 last_flash.firmware_path)。
    selected_firmware: Mutex<Option<String>>,
    /// 本会话已烧写过的设备 symlink → 任务结束时刻(成败均记):自动烧录
    /// 不再触发,防"成功 → 复位重枚举 → 3s 后又自动烧"死循环。设备从
    /// 枚举消失时由 watcher 逐出逻辑解除,但有 [`SUPPRESS_COOLDOWN`]
    /// 冷却期 —— 自动复位造成的重启梯子(我们自己造成的消失)不清抑制;
    /// 冷却期后的消失(用户 RESET/重新上电 = 新到达)照旧恢复资格。
    /// 手动烧录不受影响。
    suppress_auto: Mutex<HashMap<String, Instant>>,
    /// 自动恢复标志:自动复位成功置 forbid_connect 时同置 true;8 秒后
    /// 定时器据此自动恢复捕获。用户手动改任意烧录行为配置即清零(用户
    /// 接管连接控制,定时器不再强关)。
    auto_forbid: Mutex<bool>,
    /// UI 当前烧写偏好(分区跳过列表 + 自动复位开关):UI 侧每次变化推送,
    /// 自动烧录优先使用 —— 修复"内存图显示将烧写、实际沿用上次手动快照"
    /// 的不一致(审查发现)。None = 尚未同步,回退 last_flash。
    ui_prefs: Mutex<Option<(Vec<String>, bool)>>,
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
    // 全局连接门提示去重:门开启只在状态切换时提示一条(不刷屏)。
    let mut forbid_announced = false;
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
        // watcher 配置每 tick 读取(前端可实时改)
        let cfg = *state.watcher_cfg.lock().expect("watcher_cfg lock");
        // 全局连接门:forbid_connect 开启 = 禁止**所有设备**在任何状态
        // 连接(默认关)。跳过本 tick 全部扫描/捕获/锁存,同时逐出所有
        // 已持会话(门开启期间设备 RESET/重枚举也不重新捕获)。
        if cfg.forbid_connect {
            {
                let mut held = state.held.lock().expect("held lock");
                if !held.is_empty() {
                    let n = held.len();
                    held.clear();
                    let _ = app.emit(
                        "flash://event",
                        FlashEventPayload::new(
                            "watcher",
                            "forbid",
                            format!("设备连接已禁止,逐出已持会话({n} 个)"),
                            None,
                            LogLevel::Warn,
                        ),
                    );
                }
            }
            // 门开启只提示一条,不每 tick 刷屏
            if !forbid_announced {
                forbid_announced = true;
                let _ = app.emit(
                    "flash://event",
                    FlashEventPayload::new(
                        "watcher",
                        "forbid",
                        String::from("设备连接已禁止(所有设备任何状态均不连接)"),
                        None,
                        LogLevel::Warn,
                    ),
                );
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        forbid_announced = false;
        // 快路径:只扫 SetupDi/注册表(不做任何 USB I/O,保证 100ms 节奏)
        let scan = hcflasher_core::win_driver::list_driver_devices();
        let present: std::collections::HashSet<String> =
            scan.iter().map(|d| d.symlink.clone()).collect();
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
                // 设备从枚举消失 = 用户 RESET / 重新上电(新到达):从
                // suppress_auto 移除,重新有资格自动烧录。但自动复位重启
                // 梯子造成的消失发生在任务结束后几秒内 —— 冷却期内的消失
                // 不解除抑制(否则"成功 → 复位 → 又自动烧"死循环复活,
                // 真机 v0.3.0 实测确认)。
                let _ = state.suppress_auto.lock().map(|mut s| {
                    if s.get(&k).is_some_and(|t| t.elapsed() >= SUPPRESS_COOLDOWN) {
                        s.remove(&k);
                    }
                });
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
        // 自动烧录:配置开启时遍历 held —— 未被 active 占用、未被本次
        // 会话烧写过(suppress_auto,防"成功 → 复位重枚举 → 又自动烧"
        // 死循环)且就绪(watch 持有)时长 >= delay_secs 的设备自动开烧。
        // spawn_flash_job 会消费 held 条目并占用 active。
        if cfg.auto_start {
            let selected = state
                .selected_firmware
                .lock()
                .expect("selected_firmware lock")
                .clone();
            let last = state.last_flash.lock().expect("last_flash lock").clone();
            // 选项来源:UI 实时偏好(set_flash_prefs 推送)优先 —— 保证
            // "界面所见 = 实际烧写行为";未同步过时回退 last_flash,再回退
            // 默认(空, true)
            let prefs = state
                .ui_prefs
                .lock()
                .expect("ui_prefs lock")
                .clone();
            let (skip_parts, auto_reset) = prefs
                .or_else(|| {
                    last.as_ref()
                        .map(|l| (l.skip_parts.clone(), l.auto_reset))
                })
                .unwrap_or_else(|| (Vec::new(), true));
            // 固件来源:selected_firmware(固件选中即记录)优先,否则回退
            // last_flash.firmware_path;两者皆无 → 不触发(调试级去重提示)。
            let firmware_path =
                selected.or_else(|| last.as_ref().map(|l| l.firmware_path.clone()));
            match firmware_path {
                Some(firmware_path) => {
                    let now = Instant::now();
                    let suppress = state
                        .suppress_auto
                        .lock()
                        .expect("suppress_auto lock")
                        .clone();
                    let ready: Vec<String> = {
                        let held = state.held.lock().expect("held lock");
                        held.iter()
                            .filter(|(k, e)| {
                                !active.contains(*k)
                                    && !suppress.contains_key(*k)
                                    && now.duration_since(e.since).as_secs()
                                        >= u64::from(cfg.delay_secs)
                            })
                            .map(|(k, _)| k.clone())
                            .collect()
                    };
                    for key in ready {
                        let _ = app.emit(
                            "flash://event",
                            FlashEventPayload::new(
                                &key,
                                "autostart",
                                format!("自动开始烧写(就绪 {}s 后)", cfg.delay_secs),
                                None,
                                LogLevel::Warn,
                            ),
                        );
                        if let Err(e) = spawn_flash_job(
                            app.clone(),
                            &state,
                            &key,
                            &firmware_path,
                            skip_parts.clone(),
                            auto_reset,
                        ) {
                            // 每实例只警告一次,避免每 tick 刷屏
                            if warned.insert(format!("autostart:{key}")) {
                                let _ = app.emit(
                                    "flash://event",
                                    FlashEventPayload::new(
                                        &key,
                                        "autostart-failed",
                                        format!("自动烧写启动失败(持续重试中): {e}"),
                                        None,
                                        LogLevel::Warn,
                                    ),
                                );
                            }
                        } else {
                            warned.remove(&format!("autostart:{key}"));
                        }
                    }
                }
                None => {
                    // 尚无固件可选:每实例去重的调试级提示,不触发烧写
                    let held_keys: Vec<String> = {
                        let held = state.held.lock().expect("held lock");
                        held.keys()
                            .filter(|k| !active.contains(*k))
                            .cloned()
                            .collect()
                    };
                    for key in held_keys {
                        if warned.insert(format!("autostart-nofw:{key}")) {
                            let _ = app.emit(
                                "flash://event",
                                FlashEventPayload::new(
                                    &key,
                                    "autostart",
                                    String::from("自动烧录待固件选择(请先在界面选择固件)"),
                                    None,
                                    LogLevel::Debug,
                                ),
                            );
                        }
                    }
                }
            }
        }
        'device: for d in scan {
            let symlink = d.symlink;
            // 会话互斥:烧写进行中不 open 不锁存。active 必须取实时状态 ——
            // 本 tick 的自动烧录已 spawn 并插入 active,tick 开头的克隆已
            // 陈旧,用它会向烧写中的目标二次 CreateFile + 补写 0xA5(审查
            // 发现:每次自动烧录首次必中)。
            if state.active.lock().expect("active lock").contains(&symlink) {
                continue;
            }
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
                    held.insert(
                        symlink.clone(),
                        HeldEntry {
                            transport: Box::new(t),
                            since: Instant::now(),
                        },
                    );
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

/// 读取 watcher 自动烧录/连接门配置(会话级)。
/// 契约:`{autoStart, delaySecs, forbidConnect}`。
#[tauri::command]
pub fn get_watcher_cfg(state: State<'_, JobRegistry>) -> WatcherCfg {
    *state.watcher_cfg.lock().expect("watcher_cfg lock")
}

/// 读取应用配置(watcher 配置 / UI 烧写偏好 / 最近固件路径)。
/// 契约:`{watcher?, prefs?, firmwarePath?}`(缺省节由前端给默认值)。
#[tauri::command]
pub fn get_app_config(state: State<'_, JobRegistry>) -> serde_json::Value {
    // watcher 节以运行时注册表为准(注册时已从文件播种)
    let mut cfg = load_app_config();
    if let Ok(w) = state.watcher_cfg.lock() {
        cfg["watcher"] = serde_json::json!({
            "autoStart": w.auto_start,
            "delaySecs": w.delay_secs,
            "forbidConnect": w.forbid_connect,
            "soundOn": w.sound_on,
        });
    }
    cfg
}

/// 合并保存应用配置(顶层键级 merge:watcher / prefs / firmwarePath)。
#[tauri::command]
pub fn save_app_config(_state: State<'_, JobRegistry>, patch: serde_json::Value) {
    // state 参数保留占位(命令签名统一);配置读写直接走文件
    let mut cfg = load_app_config();
    if let (Some(obj), Some(p)) = (cfg.as_object_mut(), patch.as_object()) {
        for (k, v) in p {
            obj.insert(k.clone(), v.clone());
        }
    }
    persist_app_config(&cfg);
}

/// 追加一条烧写记录到 `hcflasher-records.csv`(exe 旁,同配置目录策略;
/// 带 UTF-8 BOM,Excel 直开)。字段含逗号/引号/换行时按 RFC 4180 转义。
/// 契约:`{time, device, firmware, result, duration, note}`(duration 可空)。
#[tauri::command]
pub fn append_record_csv(
    time: String,
    device: String,
    firmware: String,
    result: String,
    duration: Option<String>,
    note: String,
) -> Result<(), String> {
    let esc = |f: &str| {
        if f.contains(',') || f.contains('"') || f.contains('\n') {
            format!("\"{}\"", f.replace('"', "\"\""))
        } else {
            f.to_string()
        }
    };
    let dir = resolve_app_config_path()
        .parent()
        .map(|d| d.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join("hcflasher-records.csv");
    let mut out = String::new();
    if !path.exists() {
        out.push('\u{FEFF}');
        out.push_str("时间,设备,固件,结果,耗时(秒),备注\r\n");
    }
    let dur = duration.unwrap_or_default();
    out.push_str(&format!(
        "{},{},{},{},{},{}\r\n",
        esc(&time),
        esc(&device),
        esc(&firmware),
        esc(&result),
        esc(&dur),
        esc(&note)
    ));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("写入烧写记录失败: {e}"))?;
    use std::io::Write as _;
    file.write_all(out.as_bytes())
        .map_err(|e| format!("写入烧写记录失败: {e}"))
}

/// 设置 watcher 自动烧录/连接门配置;`delay_secs` 夹在 1..=60 秒。
/// 契约:参数 `forbidConnect` = 全局连接门(禁止所有设备任何状态连接)。
///
/// # Errors
/// 注册表锁中毒(正常不会发生)。
#[tauri::command]
pub fn set_watcher_cfg(
    state: State<'_, JobRegistry>,
    auto_start: bool,
    delay_secs: u32,
    forbid_connect: bool,
    sound_on: bool,
) -> Result<(), String> {
    let mut cfg = state
        .watcher_cfg
        .lock()
        .map_err(|_| "watcher_cfg poisoned")?;
    *cfg = WatcherCfg {
        auto_start,
        delay_secs: delay_secs.clamp(1, 60),
        forbid_connect,
        sound_on,
    };
    // 用户手动改配置 = 接管连接控制:取消 8 秒自动恢复(不再强关)
    if let Ok(mut a) = state.auto_forbid.lock() {
        *a = false;
    }
    // 持久化 watcher 节(重启恢复;UI 侧另经 save_app_config 固件路径)
    let mut file = load_app_config();
    file["watcher"] = serde_json::json!({
        "autoStart": auto_start,
        "delaySecs": cfg.delay_secs,
        "forbidConnect": forbid_connect,
        "soundOn": sound_on,
    });
    persist_app_config(&file);
    Ok(())
}

/// UI 当前烧写偏好推送(分区跳过列表 + 自动复位):自动烧录的选项来源,
/// 保证"界面所见 = 实际烧写行为"。UI 侧每次变化即调用;None(未同步)时
/// watcher 回退 last_flash 快照。
/// 契约:`{skipParts: string[], autoReset: boolean}`。
#[tauri::command]
pub fn set_flash_prefs(
    state: State<'_, JobRegistry>,
    skip_parts: Vec<String>,
    auto_reset: bool,
    part_ctrl: bool,
) -> Result<(), String> {
    let mut prefs = state.ui_prefs.lock().map_err(|_| "ui_prefs poisoned")?;
    *prefs = Some((skip_parts.clone(), auto_reset));
    // 持久化 prefs 节(重启恢复;partChecked 由 skipParts 派生)
    let mut file = load_app_config();
    file["prefs"] = serde_json::json!({
        "skipParts": skip_parts,
        "autoReset": auto_reset,
        "partCtrl": part_ctrl,
    });
    persist_app_config(&file);
    Ok(())
}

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
    /// 烧录阶段号(0..=6,`phase_of_event` 状态机);事件不属于任何阶段
    /// (watcher/UI 自身事件、诊断事件)为 null。契约:`phase: number|null`。
    pub phase: Option<u8>,
    /// Log level for the UI tag.
    pub level: LogLevel,
}

impl FlashEventPayload {
    /// 构造一条无阶段信息的事件(watcher/UI 自身事件用,phase = None)。
    fn new(device: &str, kind: &str, message: String, percent: Option<u8>, level: LogLevel) -> Self {
        Self::new_with_phase(device, kind, message, percent, level, None)
    }

    /// 带 phase(阶段号)的构造路径:烧录事件经 [`Self::from_event`] 由
    /// `phase_of_event` 填充;watcher/UI 自身事件用 [`Self::new`]。
    fn new_with_phase(
        device: &str,
        kind: &str,
        message: String,
        percent: Option<u8>,
        level: LogLevel,
        phase: Option<u8>,
    ) -> Self {
        Self {
            device: device.to_string(),
            kind: kind.to_string(),
            message,
            percent,
            phase,
            level,
        }
    }

    /// [`FlashEvent`] → payload:先逐事件生成 kind/message/percent/level,
    /// 再由阶段状态机 [`phase_of_event`] 填充 `phase`(非阶段事件 = None)。
    fn from_event(device: &str, event: &FlashEvent) -> Self {
        let mut payload = Self::describe(device, event);
        payload.phase = phase_of_event(event).map(|(p, _)| p);
        payload
    }

    /// 仅生成 kind/message/percent/level 的逐事件描述(不含 phase)。
    fn describe(device: &str, event: &FlashEvent) -> Self {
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
                // u64 中间量:>42.9MiB 镜像的 u32 乘法会回绕(release)/panic(debug)
                let percent = if total == 0 {
                    0u32
                } else {
                    ((u64::from(written) * 100) / u64::from(total)).min(99) as u32
                };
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
            FlashEvent::PartitionSkipped { name } => Self::new(
                device,
                "skip",
                format!("分区跳过补丁:{name} 条目已清零,设备端将跳过该分区烧写"),
                None,
                LogLevel::Warn,
            ),
            FlashEvent::PartitionPatchDone { count } => Self::new(
                device,
                "skip",
                if *count > 0 {
                    format!("分区跳过补丁完成:{count} 个分区被跳过(payload_header.crc 已重算)")
                } else {
                    String::from("分区跳过补丁完成:无命中条目(按固件定义全部烧录)")
                },
                None,
                if *count > 0 { LogLevel::Info } else { LogLevel::Debug },
            ),
            FlashEvent::SessionReleased => Self::new(
                device,
                "released",
                String::from("会话已释放(写 0x00 复位 GPIO)"),
                None,
                LogLevel::Ok,
            ),
            FlashEvent::WatchdogRearmed { family } => Self::new(
                device,
                "watchdog-rearmed",
                format!("看门狗已重配({family} 序列),设备即将复位重启进新固件"),
                None,
                LogLevel::Ok,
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
/// marker, `ddrinfo` location and modification time. 读取成功即记录
/// `selected_firmware` —— 固件选中即记录,watcher 自动烧录的固件来源
/// (优先于 last_flash.firmware_path)。
#[tauri::command]
pub fn firmware_info(state: State<'_, JobRegistry>, path: String) -> Result<FirmwareInfo, String> {
    use hcflasher_core::firmware::FirmwareImage;

    let meta = std::fs::metadata(&path).map_err(|e| format!("读取文件失败: {e}"))?;
    if !meta.is_file() {
        return Err("不是常规文件".into());
    }
    let data = std::fs::read(&path).map_err(|e| format!("读取文件失败: {e}"))?;
    let mut image = FirmwareImage::new(data);
    let crc = image.fix_crc();
    // 固件选中即记录(自动烧录固件来源);锁中毒(正常不会发生)时
    // 降级为仅展示元数据。
    if let Ok(mut sel) = state.selected_firmware.lock() {
        *sel = Some(path.clone());
    }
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
        partitions: image
            .partitions()
            .into_iter()
            .map(|(name, size)| PartitionInfo { name, size })
            .collect(),
    })
}

/// 容器烧写分区(前端分区勾选列表):name = partinfo 名字,
/// size = 条目 length 字节数。
#[derive(Serialize)]
pub struct PartitionInfo {
    name: String,
    size: u32,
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
    /// 容器烧写分区清单(仅 entry_type==0 的 normal 分区;非容器为空)。
    partitions: Vec<PartitionInfo>,
}

/// Dump key DDR regions (boot params, updater, FOTA) to files for
/// offline comparison with the original tool's writes.
#[tauri::command]
pub fn snapshot_ddr(app: AppHandle, state: State<'_, JobRegistry>, id: String) -> Result<String, String> {
    let device_id = DeviceId {
        symlink: id.clone(),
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
            // 早退必须释放会话互斥,否则该设备被永久排除(审查发现)
            let _ = app2.state::<JobRegistry>().active.lock().unwrap().remove(&job_key);
            return;
        }
        let chip = u32::from_le_bytes(id_buf);
        emit(format!("芯片 ID {chip:#010x}"), LogLevel::Info);
        // boot 参数块
        let mut boot = [0u8; 0x400];
        if transport.read_mem(0xA000_0000, &mut boot).is_err() {
            emit("读 boot 参数块失败".into(), LogLevel::Err);
            let _ = app2.state::<JobRegistry>().active.lock().unwrap().remove(&job_key);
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

/// 应用配置文件(exe 旁 `hcflasher.json`,不可写回退 appdata —— 与日志
/// 同目录策略):watcher 配置 / UI 烧写偏好 / 最近固件路径,重启恢复。
static APP_CONFIG_PATH: OnceLock<PathBuf> = OnceLock::new();

fn resolve_app_config_path() -> PathBuf {
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        let p = dir.join("hcflasher.json");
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
    dir.join("hcflasher.json")
}

fn load_app_config() -> serde_json::Value {
    let path = APP_CONFIG_PATH.get_or_init(resolve_app_config_path);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

fn persist_app_config(cfg: &serde_json::Value) {
    let path = APP_CONFIG_PATH.get_or_init(resolve_app_config_path);
    if let Ok(txt) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(path, txt);
    }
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

/// Start flashing on the dongle identified by `id` (vendor-driver symlink,
/// as returned by `list_devices`).
///
/// Runs on a background thread; progress arrives via `flash://event`
/// window events. One job per dongle at a time. 本次固件与选项
/// (`firmware_path` / `skip_parts` / `auto_reset`)记录为 `last_flash`,
/// 供 watcher 自动烧录沿用。
///
/// # Errors
/// 设备正在烧写中、固件读取失败(同步校验);异步错误走事件。
#[tauri::command]
pub fn flash_device(
    app: AppHandle,
    state: State<'_, JobRegistry>,
    id: String,
    firmware_path: String,
    skip_parts: Vec<String>,
    auto_reset: bool,
) -> Result<String, String> {
    {
        let mut last = state
            .last_flash
            .lock()
            .map_err(|_| "last_flash poisoned")?;
        *last = Some(LastFlash {
            firmware_path: firmware_path.clone(),
            skip_parts: skip_parts.clone(),
            auto_reset,
        });
    }
    spawn_flash_job(app, &state, &id, &firmware_path, skip_parts, auto_reset)?;
    Ok(id)
}

/// Spawn one flashing worker thread for `id` with the given firmware and
/// options. 手动烧录([`flash_device`])与 watcher 自动烧录共用同一入口;
/// 手动路径行为与抽取前完全一致。
///
/// # Errors
/// 设备正在烧写中、固件读取失败(同步校验部分);异步错误走事件。
fn spawn_flash_job(
    app: AppHandle,
    state: &State<'_, JobRegistry>,
    id: &str,
    firmware_path: &str,
    skip_parts: Vec<String>,
    auto_reset: bool,
) -> Result<(), String> {
    let key = id.to_string();
    let device_id = DeviceId {
        symlink: key.clone(),
    };
    // 会话互斥(原子):handles 查重与 active 占用并入同一锁临界区,且
    // 提前到固件读取之前 —— 修复 TOCTOU:autostart(watcher 线程)与手动
    // 点击(IPC 线程)并发时,旧实现两次查重都在 push/insert 之前通过,
    // 同一设备双开烧写线程(第二个 CreateFile 破坏厂商驱动 pipe 状态)。
    {
        let handles = state.handles.lock().map_err(|_| "job registry poisoned")?;
        if handles.iter().any(|(k, _)| *k == key) {
            return Err(format!("设备 {key} 正在烧写中"));
        }
        let mut active = state.active.lock().map_err(|_| "active registry poisoned")?;
        if !active.insert(key.clone()) {
            return Err(format!("设备 {key} 正在烧写中"));
        }
    }
    // 以下同步阶段(fs::read/旁路配置)若失败,必须释放 active 占用
    let release_active = |s: &State<'_, JobRegistry>| {
        let _ = s.active.lock().map(|mut a| a.remove(&key));
    };
    let path = PathBuf::from(firmware_path);
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(e) => {
            release_active(state);
            return Err(format!("读取固件失败: {e}"));
        }
    };
    if data.len() < 0x40 {
        release_active(state);
        return Err("固件文件太小(不足 0x40 字节头)".into());
    }
    // 旁路实验配置:<固件名>.hcflasher.json(可选)
    // { "skip_fota_download": true, "updater_source": "builtin", "boot_opts": "0xAAAA5555" }
    let sidecar = PathBuf::from(firmware_path).with_extension("hcflasher.json");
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
    // (active 占用已在函数头原子完成)
    // Prefer a device captured by the watcher (the brief enumeration window
    // has likely closed by now); fall back to opening fresh inside the job.
    let held = state
        .held
        .lock()
        .map_err(|_| "held registry poisoned")
        .ok()
        .and_then(|mut h| h.remove(&key).map(|e| e.transport));
    let handle = std::thread::spawn(move || {
        use tauri::Manager;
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
                skip_parts: skip_parts.clone(),
                auto_reset,
                ..FlashOptions::default()
            };
            // panic 保护:worker 内任何 panic(现实中 = 内部缺陷)若不接住,
            // active 永久泄漏、无 failed 事件、UI 永久"烧写中"(审查发现)
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                flash_fota(transport.as_mut(), &mut image, &options, &mut on_event)
            })) {
                Ok(r) => r,
                Err(_) => Err(hcflasher_core::fota::FlashError::Firmware(
                    "任务线程 panic(内部缺陷,请附带日志上报)".into(),
                )),
            };
            match result {
                Ok(()) => {
                    // 烧写成功。"禁止连接"已改为全局门 forbid_connect
                    // (见 WatcherCfg):不再针对单设备做成功后拉黑,
                    // 自动烧录防死循环由线程结束时的 suppress_auto 承担。
                    // 自动复位启用时直接置 forbid_connect(原版逆向确证:
                    // 成功路径写 state+0x3360 = 1,与 "Disable Connection"
                    // 复选框是同一标志 —— 0x419822 勾选分支置 1、0x419842
                    // 取消分支(日志 "Enable Connection")清 0 恢复捕获)。
                    // 否则看门狗复位重启的设备会被 watcher 立即重锁存,卡
                    // 在烧录等待态无法引导新固件(真机 v0.3.0 复测确认)。
                    // 仅内存置位不持久化:对齐原版 ctor 清零,重启默认恢复
                    // 捕获。8 秒后定时器自动恢复(用户 RESET = 重新烧写);
                    // 用户在窗口内手动改过烧录行为配置则不自动恢复(用户
                    // 接管)。取消勾选开关仍可立即手动恢复(原版 Enable
                    // Connection)。
                    if auto_reset {
                        let registry = app.state::<JobRegistry>();
                        let already = match registry.watcher_cfg.lock() {
                            Ok(c) => c.forbid_connect,
                            Err(_) => true,
                        };
                        if !already {
                            if let Ok(mut c) = registry.watcher_cfg.lock() {
                                c.forbid_connect = true;
                            }
                            if let Ok(mut a) = registry.auto_forbid.lock() {
                                *a = true;
                            }
                            let _ = app.emit(
                                "flash://event",
                                FlashEventPayload::new(
                                    &job_key,
                                    "gate",
                                    String::from("烧写成功 · 已暂停捕获让设备引导新固件,8 秒后自动恢复(取消勾选「禁止设备连接」可立即恢复)"),
                                    None,
                                    LogLevel::Ok,
                                ),
                            );
                            // 8 秒自动恢复:用户窗口内手动改过配置则不生效
                            let app2 = app.clone();
                            let job_key2 = job_key.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_secs(8));
                                let reg = app2.state::<JobRegistry>();
                                let auto = reg
                                    .auto_forbid
                                    .lock()
                                    .map(|a| *a)
                                    .unwrap_or(false);
                                if !auto {
                                    return;
                                }
                                let mut resumed = false;
                                if let Ok(mut c) = reg.watcher_cfg.lock()
                                    && c.forbid_connect
                                {
                                    c.forbid_connect = false;
                                    resumed = true;
                                }
                                if let Ok(mut a) = reg.auto_forbid.lock() {
                                    *a = false;
                                }
                                if resumed {
                                    let _ = app2.emit(
                                        "flash://event",
                                        FlashEventPayload::new(
                                            &job_key2,
                                            "auto-resume",
                                            String::from("8 秒到 · 已自动恢复捕获(手动 RESET 可再次烧写)"),
                                            None,
                                            LogLevel::Info,
                                        ),
                                    );
                                }
                            });
                        }
                    }
                    break;
                }
                Err(e) => {
                    // PostFinish(FINISH=0 之后的复位/看门狗收尾失败)绝不
                    // 重试 —— 设备已回报烧写成功、会话已释放、看门狗可能
                    // 半配,重跑全流程会再次 EXEC 打断 NOR 写入(fota.rs
                    // UpdaterNoReturn 文档同诫)。
                    if let hcflasher_core::fota::FlashError::PostFinish(msg) = &e {
                        let _ = app.emit(
                            "flash://event",
                            FlashEventPayload::new(
                                &job_key,
                                "post-finish",
                                format!("烧写已完成,但复位收尾失败: {msg}(不要重复烧写;设备如未重启请手动复位)"),
                                None,
                                LogLevel::Warn,
                            ),
                        );
                        break;
                    }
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
                    // DeviceResult(FINISH≠0)已由 finished-Err 事件报告,
                    // 这里不再重复发 "failed" —— 否则前端把同一次失败同时
                    // 计入成功与失败(统计虚增,审查发现)。
                    if !matches!(e, hcflasher_core::fota::FlashError::DeviceResult(_, _)) {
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
                    }
                    break;
                }
            }
        }
        // 任务结束(成败均然):插入 suppress_auto(带时间戳)—— 自动烧录
        // 不再触发该设备,防"成功 → 复位重枚举 → 3s 后又自动烧"死循环
        // (真机反馈:第二次 DDR init 失败;v0.3.0 复测:看门狗复位后
        // 梯子重捕获照样触发)。设备消失时的解除有 SUPPRESS_COOLDOWN
        // 冷却期(自动复位重启梯子 ~5.4s < 15s);冷却期后的用户 RESET
        // 照旧恢复资格;手动 flash_device 不受影响(用户显式点击总是允许)。
        let _ = app
            .state::<JobRegistry>()
            .suppress_auto
            .lock()
            .map(|mut s| s.insert(job_key.clone(), Instant::now()));
        // 释放会话互斥,设备可重新就绪/再次捕获。
        let _ = app
            .state::<JobRegistry>()
            .active
            .lock()
            .map(|mut a| a.remove(&job_key));
    });
    state
        .handles
        .lock()
        .map_err(|_| "job registry poisoned")?
        .push((key.clone(), handle));
    Ok(())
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
    // 启动时从配置文件播种(watcher 配置 + UI 烧写偏好)—— 重启恢复
    let file_cfg = load_app_config();
    let w = file_cfg.get("watcher").cloned().unwrap_or_default();
    let watcher_cfg = WatcherCfg {
        auto_start: w.get("autoStart").and_then(|x| x.as_bool()).unwrap_or(false),
        delay_secs: w
            .get("delaySecs")
            .and_then(|x| x.as_u64())
            .map(|n| n.clamp(1, 60) as u32)
            .unwrap_or(3),
        forbid_connect: w.get("forbidConnect").and_then(|x| x.as_bool()).unwrap_or(false),
        sound_on: w.get("soundOn").and_then(|x| x.as_bool()).unwrap_or(true),
    };
    let p = file_cfg.get("prefs").cloned().unwrap_or_default();
    let ui_prefs = p
        .get("skipParts")
        .and_then(|x| x.as_array())
        .map(|arr| {
            (
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect::<Vec<String>>(),
                p.get("autoReset").and_then(|x| x.as_bool()).unwrap_or(true),
            )
        });
    builder.manage(JobRegistry {
        handles: Mutex::new(Vec::new()),
        held: Mutex::new(HashMap::new()),
        active: Mutex::new(HashSet::new()),
        watcher_cfg: Mutex::new(watcher_cfg),
        last_flash: Mutex::new(None),
        selected_firmware: Mutex::new(None),
        suppress_auto: Mutex::new(HashMap::new()),
        ui_prefs: Mutex::new(ui_prefs),
        auto_forbid: Mutex::new(false),
    })
    .invoke_handler(tauri::generate_handler![
        list_devices,
        firmware_size,
        firmware_info,
        get_watcher_cfg,
        set_watcher_cfg,
        set_flash_prefs,
        get_app_config,
        save_app_config,
        append_record_csv,
        export_log,
        log_file_path,
        append_log_file,
        run_diag,
        snapshot_ddr,
        flash_device,
        reap_jobs,
    ])
}
