//! The per-device FOTA flashing flow.
//!
//! Recovered from HCProgrammer.exe (`FUN_00417600` upgrade thread +
//! `TransUSB` vtable methods `download_updater`/`download_fota`/`run_updater`
//! + the mailbox wait loop `FUN_0041b5b0`):
//!
//! 1. read the chip ID at [`REG_CHIP_ID`] and classify the family
//! 2. fix up the firmware CRC (word 0) and run the `ddrinfo` register
//!    script (firmware-embedded or external)
//! 3. download the updater into DDR (`0xa0001000`) with boot parameters
//! 4. start the updater and wait for its "alive" magic at `0x8000_01fc`
//! 5. stream the firmware through the `0x8000_0100` chunk channel while
//!    polling progress over the `0x8000_0000` control mailbox
//! 6. finish command; success releases the board via the reset GPIO, then
//!    reconfigures the watchdog so the SoC reboots into the new firmware

use std::thread;
use std::time::{Duration, Instant};

use crate::chip::{classify, ChipType};
use crate::crc32::crc32;
use crate::ddr::{run_script, DdrError};
use crate::firmware::FirmwareImage;
use crate::protocol::{
    self, describe_result, MailboxCtrl, MailboxData, BOOT_MAGIC_FULL_FOTA, DDR_BOOT_FLAG,
    DDR_BOOT_FOTA_DST, DDR_BOOT_FW_SIZE, DDR_BOOT_MAGIC, DDR_BOOT_OPTS, DDR_FOTA_FULL,
    DDR_FOTA_HEADER, DDR_FULL_MARGIN, DDR_UPDATER_ADDR, FOTA_HEADER_LEN, MAILBOX_ALIVE_ADDR,
    MAILBOX_ALIVE_MAGIC, MAILBOX_CMD_FINISH, MAILBOX_CMD_PROGRESS, MAILBOX_CMD_START,
    MAILBOX_CTRL, MAILBOX_DATA, REG_CHIP_ID, REG_GPIO_RESET, REG_SESSION_MAGIC, REG_WDT_CTRL,
    REG_WDT_CTRL2, REG_WDT_LOAD, REG_WDT_LOCK, SESSION_MAGIC_PROGRAMMER,
};
use crate::transport::{Transport, TransportError};
use crate::updater::builtin_updater;

/// Window size read from the data mailbox (matches the original 0x100 read).
const MAILBOX_DATA_WINDOW: usize = 0x100;
/// Window size read from the control mailbox.
const MAILBOX_CTRL_WINDOW: usize = 0x10;
/// Default alive-handshake timeout (original: 40 × 250 ms).
const DEFAULT_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default post-EXEC observation window: the target may stay off the bus
/// for the whole autonomous NOR programming (~15 MB, tens of seconds).
const DEFAULT_UPDATER_RETURN_TIMEOUT: Duration = Duration::from_secs(120);
/// Post-EXEC status log cadence.
const UPDATER_WAIT_STATUS: Duration = Duration::from_secs(15);
/// Default control-reply timeout (generous: flashing firmware chunks can
/// legitimately stall the device for a while).
const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(120);
/// Delay between alive polls (original: `Sleep(250)`).
const ALIVE_POLL: Duration = Duration::from_millis(250);
/// Delay between progress polls (original: `Sleep(100)`).
const PROGRESS_POLL: Duration = Duration::from_millis(100);
/// Delay between control-mailbox reply polls (original: `Sleep(5)`).
const CTRL_POLL: Duration = Duration::from_millis(5);
/// Delay between the session-release write (0x00 @GPIO_RESET) and the
/// watchdog rearm (original: `Sleep(1000)`; exact purpose unconfirmed —
/// copied verbatim, gives the device a window to settle the release).
const RELEASE_TO_WDT_DELAY: Duration = Duration::from_secs(1);

/// Errors from the flashing flow.
#[derive(Debug, thiserror::Error)]
pub enum FlashError {
    /// Transport-level failure.
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),
    /// DDR script failure.
    #[error("ddr init error: {0}")]
    Ddr(#[from] DdrError),
    /// Firmware problem (too small, no `ddrinfo`, ...).
    #[error("firmware error: {0}")]
    Firmware(String),
    /// Firmware header/format problem.
    #[error("firmware format error: {0}")]
    FirmwareFormat(#[from] crate::firmware::FirmwareError),
    /// The chip ID did not match a known family.
    #[error("unknown chip id {0:#010x}")]
    UnknownChipId(u32),
    /// The updater never reported alive.
    #[error("updater did not become alive within timeout")]
    AliveTimeout,
    /// EXEC 已发出但目标未在观察窗内回到 USB 会话。full-FOTA-DDR 模式下
    /// updater 会自主完成烧写(不依赖 host);**不可重试** —— 重跑全流程
    /// 会再次 EXEC,有打断 NOR 写入的风险。请重启目标核实固件版本。
    #[error("EXEC 后目标未回到 USB 会话(等待 {0}s);updater 可能已自主完成烧写 —— 请重启目标核实固件版本,不要重复烧写前先确认")]
    UpdaterNoReturn(u64),
    /// A control-mailbox reply never became ready.
    #[error("device stopped answering the control mailbox")]
    ReplyTimeout,
    /// The device reported a failing finish code.
    #[error("device reported failure: {0} ({1:#x})")]
    DeviceResult(&'static str, i32),
    /// The device requested a firmware chunk beyond the image end.
    #[error("device requested chunk at {offset:#010x} beyond firmware size {size:#x}")]
    ChunkOutOfRange { offset: u32, size: usize },
    /// 烧写本体已成功(FINISH=0 已回报),仅复位/看门狗收尾失败。调用方
    /// **不得**重试全流程 —— 会话已释放、看门狗可能半配,重跑会再次 EXEC
    /// 打断 NOR 写入(与 [`FlashError::UpdaterNoReturn`] 同诫)。
    #[error("flash completed but reset finish-up failed: {0}")]
    PostFinish(String),
}

/// Progress/trace events emitted during a flash run.
///
/// 注:含动态字符串的变体(`PartitionSkipped`)不再 `Copy`,仅 `Clone`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlashEvent {
    /// Chip identified.
    ChipId { id: u32, family: &'static str },
    /// DDR script finished; reports the derived device DDR size (bytes).
    DdrInit { ddr_size: u32 },
    /// Updater written to DDR.
    UpdaterWritten { bytes: usize },
    /// Whole-FOTA-in-DDR mode selected (true) or header-only (false).
    FotaMode { full: bool },
    /// Updater alive handshake seen.
    UpdaterAlive,
    /// Progress percentage reported by the device (0-99 until finish).
    Progress { percent: u8 },
    /// A firmware chunk was served to the device.
    ChunkServed { offset: u32, bytes: usize, dst: u32, crc: u32 },
    /// Device-side finish result (0 = success).
    Finished { code: i32 },
    /// Firmware word-0 CRC recomputed before download.
    CrcFixed { old: u32, new: u32 },
    /// Whole-FOTA DDR download progress (full mode).
    FotaWriteProgress { written: u32, total: u32 },
    /// Watchdog-disable experiment write done (0xB8818504 ← 0).
    WatchdogDisabled,
    /// Whole-FOTA DDR download finished successfully (full mode).
    DownloadFotaDone,
    /// EXEC issued (the original's "Run Updater").
    RunUpdater,
    /// Updater alive handshake succeeded ("Run Updater success").
    RunUpdaterOk,
    /// Updater alive handshake failed ("Run Updater fail").
    RunUpdaterFail,
    /// Mailbox streaming phase started ("Upgrade on-going").
    UpgradeOngoing,
    /// Post-mortem probes after an alive timeout.
    PostMortem {
        code_intact: bool,
        bss_zero: bool,
        alive_value: u32,
        code_head: [u8; 16],
        bss_head: [u8; 16],
    },
    /// Post-download probe of the boot parameter block.
    BootParamsProbe {
        magic: u32,
        dst: u32,
        opts: u32,
        flag: u32,
        fw_size: u32,
        ok: bool,
    },
    /// 0xA5 latch written to the session GPIO register.
    SessionLatched,
    /// 会话标记(0xB8818A00 半字)检查/补写结果:previous = 原低半字,
    /// written = 是否由 host 补写,final_word = 写后整字读回值
    /// (updater sys_hcprogrammer_check 的门槛;应形如 0x??A51995)。
    SessionMagic {
        previous: u16,
        written: bool,
        final_word: u32,
    },
    /// EXEC 后观察窗的周期状态(updater 自主烧写期间目标可能不回 USB)。
    UpdaterWait {
        elapsed_s: u32,
        device_present: bool,
    },
    /// EXEC 后观察窗的会话标记诊断(0x1995=就绪;0xE66A=updater 会话检查失败标记)。
    WaitDiag {
        marker: u16,
        marker_ok: bool,
        device_present: bool,
    },
    /// Sampled read-back verification of the DDR download.
    VerifySlice { offset: u32, bytes: u32, ok: bool },
    /// 分区跳过补丁:一个条目被整体清零(设备端将跳过该分区烧写)。
    PartitionSkipped { name: String },
    /// 分区跳过补丁完成:count = 实际清零的条目数(0 = 无命中)。
    PartitionPatchDone { count: usize },
    /// 成功路径写 0x00 @[`REG_GPIO_RESET`] 释放会话**之后**发出 —— 前端
    /// 借此把"复位/释放"动作显性化(v0.3.0 真机反馈:复位视觉不可见)。
    /// 释放本身不复位设备;真正的复位由紧随的看门狗重配触发(见下)。
    /// auto_reset=false(会话保持)时不发。
    SessionReleased,
    /// 成功收尾:看门狗已重配(原版 vtable+0x54 `FUN_0041ce80` 序列,按
    /// 芯片族分支),SoC 数秒内复位重启进新固件 —— **"烧录完成后设备
    /// 重启"的机制**(仅释放不复位,v0.3.0 真机问题 2 根因)。仅
    /// auto_reset=true 的成功路径发出;失败路径绝不执行。`family` 为
    /// 芯片族名(与 [`FlashEvent::ChipId`] 一致)。
    WatchdogRearmed { family: &'static str },
}

/// 烧录阶段状态机:把 [`FlashEvent`] 映射到 `(阶段号, 该阶段百分比)`。
///
/// 阶段定义(0..=6,与前端阶段条一致;百分比 `None` = 该阶段无进度值):
///
/// | 阶段 | 名称 | 事件 |
/// |------|------|------|
/// | 0 | 建立会话 | SessionLatched / SessionMagic / ChipId / CrcFixed / PartitionSkipped / PartitionPatchDone |
/// | 1 | 初始化内存 | DdrInit |
/// | 2 | 写入烧录程序 | UpdaterWritten |
/// | 3 | 写入固件 | FotaMode / DownloadFotaDone / VerifySlice / FotaWriteProgress(带百分比) |
/// | 4 | 启动烧录程序 | RunUpdater / RunUpdaterOk / RunUpdaterFail / UpdaterAlive / BootParamsProbe / PostMortem |
/// | 5 | 烧写闪存 | UpgradeOngoing / Progress(百分比透传) |
/// | 6 | 完成 | Finished(成功 = 100)/ SessionReleased / WatchdogRearmed |
///
/// 不属于任何阶段的事件(诊断/高频:WatchdogDisabled、WaitDiag、
/// UpdaterWait、ChunkServed)返回 `None` —— 前端不推阶段进度。
pub fn phase_of_event(ev: &FlashEvent) -> Option<(u8, Option<u8>)> {
    match ev {
        // 0 建立会话
        FlashEvent::SessionLatched
        | FlashEvent::SessionMagic { .. }
        | FlashEvent::ChipId { .. }
        | FlashEvent::CrcFixed { .. }
        | FlashEvent::PartitionSkipped { .. }
        | FlashEvent::PartitionPatchDone { .. } => Some((0, None)),
        // 1 初始化内存
        FlashEvent::DdrInit { .. } => Some((1, None)),
        // 2 写入烧录程序
        FlashEvent::UpdaterWritten { .. } => Some((2, None)),
        // 3 写入固件
        FlashEvent::FotaMode { .. }
        | FlashEvent::DownloadFotaDone
        | FlashEvent::VerifySlice { .. } => Some((3, None)),
        // FotaWriteProgress:written*100/total(u64 中间量防溢出),
        // saturating 后 clamp 0..=99(100 留给 Finished)
        FlashEvent::FotaWriteProgress { written, total } => {
            let percent = if *total == 0 {
                0u8
            } else {
                (u64::from(*written) * 100 / u64::from(*total)).min(99) as u8
            };
            Some((3, Some(percent)))
        }
        // 4 启动烧录程序
        FlashEvent::RunUpdater
        | FlashEvent::RunUpdaterOk
        | FlashEvent::RunUpdaterFail
        | FlashEvent::UpdaterAlive
        | FlashEvent::BootParamsProbe { .. }
        | FlashEvent::PostMortem { .. } => Some((4, None)),
        // 5 烧写闪存:设备端百分比透传
        FlashEvent::UpgradeOngoing => Some((5, None)),
        FlashEvent::Progress { percent } => Some((5, Some(*percent))),
        // 6 完成:成功 = 100,失败无百分比
        FlashEvent::Finished { code } => {
            if *code == 0 {
                Some((6, Some(100)))
            } else {
                Some((6, None))
            }
        }
        // 会话释放(复位)与看门狗重配都归入完成阶段
        FlashEvent::SessionReleased => Some((6, None)),
        FlashEvent::WatchdogRearmed { .. } => Some((6, None)),
        // 其余(诊断/高频)事件不推阶段
        FlashEvent::WatchdogDisabled
        | FlashEvent::WaitDiag { .. }
        | FlashEvent::UpdaterWait { .. }
        | FlashEvent::ChunkServed { .. } => None,
    }
}

/// Tunables for one flash run.
#[derive(Debug, Clone)]
pub struct FlashOptions {
    /// Boot options word written to [`DDR_BOOT_OPTS`]
    /// (`0xAAAA5555` over USB in the original).
    pub boot_opts: u32,
    /// External `ddrinfo` script overriding the firmware-embedded one
    /// (raw little-endian words, header included). `None` = scan firmware.
    pub external_ddr_script: Option<Vec<u32>>,
    /// Skip the reset-GPIO write after success (diagnostics).
    pub skip_reset_gpio: bool,
    /// How long to wait for the updater's alive handshake.
    pub alive_timeout: Duration,
    /// EXEC 之后的观察窗:目标复位自身 USB 后可能长时间不回到总线
    /// (updater 自主烧写 NOR,实测数十秒)。窗内轮询 alive/设备回归,
    /// 超时则报 [`FlashError::UpdaterNoReturn`](不可重试)。
    pub updater_return_timeout: Duration,
    /// The transport was already latched (0xA5 written) when captured by
    /// the watcher — the original writes it exactly once per session.
    pub session_already_latched: bool,
    /// 诊断开关:跳过整包 FOTA 下载(仅下载 updater 后直接 EXEC),
    /// 用于判别"EXEC 失效"还是"大批量写入破坏目标状态"。
    pub skip_fota_download: bool,
    /// 诊断开关:EXEC 前写 0xB8818504=0(sfburn.ini AutoRun 同款;该寄存器
    /// 已确证为看门狗控制寄存器 —— 与成功路径的重配序列 [`rearm_watchdog`]
    /// 同一目标,写 0 = 停喂)。
    pub watchdog_disable: bool,
    /// updater 来源:"embedded"(固件内嵌,原版默认)或 "builtin"(内置镜像)。
    pub updater_source: String,
    /// How long to wait for each control-mailbox reply before giving up.
    ///
    /// The original polls forever; a bounded wait turns a mid-flash device
    /// failure into a clean error instead of a hung thread.
    pub reply_timeout: Duration,
    /// 跳过的分区名列表(分区跳过补丁,见 [`Self::skip_parts`] 流程注)。
    /// **默认空 = 按固件定义全部烧录**。仅对容器固件的条目表生效。
    pub skip_parts: Vec<String>,
    /// 烧写成功后是否自动复位设备:写 0x00 @[`REG_GPIO_RESET`] 释放会话 +
    /// 等 1s 后重配看门狗踢出复位(原版 `state+0x335c` 门控,默认开)。
    /// 与 `skip_reset_gpio` 同时成立才执行;关闭时成功后保持会话不释放
    /// (设备不复位、不重枚举、updater 仍活着)。**默认 true**。
    pub auto_reset: bool,
}

impl Default for FlashOptions {
    fn default() -> Self {
        Self {
            boot_opts: protocol::BOOT_OPTS_USB,
            external_ddr_script: None,
            skip_reset_gpio: false,
            alive_timeout: DEFAULT_ALIVE_TIMEOUT,
            updater_return_timeout: DEFAULT_UPDATER_RETURN_TIMEOUT,
            session_already_latched: false,
            skip_fota_download: false,
            watchdog_disable: false,
            updater_source: String::from("embedded"),
            reply_timeout: DEFAULT_REPLY_TIMEOUT,
            skip_parts: Vec::new(),
            auto_reset: true,
        }
    }
}

/// Run the complete FOTA flow against one device.
///
/// `firmware` is fixed-up in place (word 0 CRC) before download, matching
/// the original which recomputes the CRC on every start.
///
/// # Errors
/// See [`FlashError`]. Transport failures abort immediately; the device may
/// need a power cycle afterwards.
pub fn flash_fota(
    transport: &mut dyn Transport,
    firmware: &mut FirmwareImage,
    options: &FlashOptions,
    on_event: &mut dyn FnMut(FlashEvent),
) -> Result<(), FlashError> {
    // 0. 锁存烧录会话:单字节 0xA5 → 0xB8818A02(原版 FSM 0x420860 到达
    // 路径写入,空闲重连每次重写;升级窗口内不重写,成功后信箱尾写 0x00
    // 释放同一寄存器)。没有这一步,目标会在枚举窗口超时后引导应用固件,
    // EXEC 无效。watcher 捕获时已写过的会话不重复写。
    // **写后不读回**(v0.2.46 起对齐原版 FSM):原版 FSM 路径无读回;
    // 枚举器初扫的读回 0x5A 语义 = 丢弃设备(非成功标志);且 RESET 后
    // 过渡窗口内(~1.05s)的读命令有楔死 ROM IN 通道风险
    // (docs/latch-mechanism-original.md §9)。
    if !options.session_already_latched {
        transport.write_mem(REG_GPIO_RESET, &[0xA5])?;
    }
    on_event(FlashEvent::SessionLatched);
    // 烧录会话标记(0xB8818A00 低半字 == 0x1995):updater 的
    // sys_hcprogrammer_check 在 main 之前检查,缺失则跳过锁存等待直接
    // 返回(不阻塞烧写,但 USB 会话行为与原版不同)。原版由 ROM 监视器
    // 写入。**必须整字读改写**:ROM 监视器可能把短写实现为整字写,
    // 2 字节补写会清掉 +2 处的 0xA5 锁存 → updater 卡死在锁存等待,
    // main 永不执行(v0.2.33 真机教训)。写后读回验证。
    {
        let mut w = [0u8; 4];
        transport.read_mem(REG_SESSION_MAGIC, &mut w)?;
        let word = u32::from_le_bytes(w);
        let previous = (word & 0xFFFF) as u16;
        let mut final_word = word;
        if previous != SESSION_MAGIC_PROGRAMMER {
            final_word = (word & 0xFFFF_0000) | SESSION_MAGIC_PROGRAMMER as u32;
            transport.write_mem(REG_SESSION_MAGIC, &final_word.to_le_bytes())?;
            let mut back = [0u8; 4];
            transport.read_mem(REG_SESSION_MAGIC, &mut back)?;
            final_word = u32::from_le_bytes(back);
        }
        // 读回校验:补写未生效(ROM 对整字写的实现差异)时 updater 的
        // sys_hcprogrammer_check 会直接返回 → EXEC 后所有读挂起,只能等
        // WaitDiag 0xE66A 事后指认 —— 在 EXEC 前重写一次兜底(审查发现 L5)。
        if previous != SESSION_MAGIC_PROGRAMMER
            && final_word & 0xFFFF != u32::from(SESSION_MAGIC_PROGRAMMER)
        {
            transport.write_mem(REG_SESSION_MAGIC, &final_word.to_le_bytes())?;
            let mut check = [0u8; 4];
            transport.read_mem(REG_SESSION_MAGIC, &mut check)?;
            final_word = u32::from_le_bytes(check);
        }
        on_event(FlashEvent::SessionMagic {
            previous,
            written: previous != SESSION_MAGIC_PROGRAMMER,
            final_word,
        });
    }

    // 1. chip identification
    let mut id_buf = [0u8; 4];
    transport.read_mem(REG_CHIP_ID, &mut id_buf)?;
    let id = u32::from_le_bytes(id_buf);
    let Some(chip) = classify(id) else {
        return Err(FlashError::UnknownChipId(id));
    };
    on_event(FlashEvent::ChipId { id, family: chip.name() });

    // 1.5 分区跳过补丁(默认关闭:skip_parts 空 = 按固件定义全部烧录)。
    //
    // 在 CRC 修复之前执行 —— 补丁改的是镜像内条目表,之后的 fix_crc 会
    // 自动重算 word0(§6 链式 CRC:流式 crc32 拼接等价于整文件计算,
    // 见 crc32.rs 与 fix_crc 注释,补丁只改内容不改口径)。
    // 不按运行时 full/header-only 模式门控:该判定依赖 DDR 容量,要在
    // DDR init 之后才可知,而条目表两种模式下都在镜像内由设备端解析,
    // 补丁对两种模式语义一致;仅要求镜像为合法分区容器(is_container)。
    // **设备端对零化条目的处理需真机验证**(对齐厂商打包器 -s/--skip
    // 思路,但 zero-entry 路径未在真机确认)。
    if !options.skip_parts.is_empty() && firmware.is_container() {
        let count = patch_skip_partitions(firmware, &options.skip_parts, on_event);
        on_event(FlashEvent::PartitionPatchDone { count });
    }

    // 2. firmware CRC fix-up (the device validates against it)
    let crc_before = firmware.stored_crc().unwrap_or(0);
    let crc_after = firmware.fix_crc();
    on_event(FlashEvent::CrcFixed { old: crc_before, new: crc_after });
    if firmware.size() < FOTA_HEADER_LEN {
        return Err(FlashError::Firmware(format!(
            "image too small: {} bytes",
            firmware.size()
        )));
    }

    // 3. DDR init
    let script: &[u32] = match &options.external_ddr_script {
        Some(s) => s,
        None => &firmware
            .ddrinfo_script()
            .ok_or_else(|| FlashError::Firmware("no ddrinfo script in firmware".into()))?,
    };
    let ddr_size = run_script(transport, script)?;
    on_event(FlashEvent::DdrInit { ddr_size });

    // 4. download updater + boot parameters (order matches FUN_0041b2a0)
    let fw_size = firmware.size() as u32;
    transport.write_mem(DDR_BOOT_FW_SIZE, &fw_size.to_le_bytes())?;
    let full = ddr_size != 0 && ddr_size >= fw_size.saturating_add(DDR_FULL_MARGIN);
    // EC(magic)两种模式都写确定值:full = 0xABCD_1234(updater 据此选
    // 整包直写),header-only = 0(updater 走信箱拉流)。旧实现 header-only
    // 不写 EC,区域是 DDR init 后的未初始化垃圾,4c 探针无条件要求
    // FULL magic → header-only 每次必然"boot 参数被破坏"(审查发现 H3)。
    if full {
        transport.write_mem(DDR_BOOT_FOTA_DST, &DDR_FOTA_FULL.to_le_bytes())?;
        transport.write_mem(DDR_BOOT_OPTS, &options.boot_opts.to_le_bytes())?;
        transport.write_mem(DDR_BOOT_MAGIC, &BOOT_MAGIC_FULL_FOTA.to_le_bytes())?;
    } else {
        transport.write_mem(DDR_BOOT_FOTA_DST, &DDR_FOTA_HEADER.to_le_bytes())?;
        transport.write_mem(DDR_BOOT_OPTS, &options.boot_opts.to_le_bytes())?;
        transport.write_mem(DDR_BOOT_MAGIC, &0u32.to_le_bytes())?;
        transport.write_mem(DDR_FOTA_HEADER, firmware.header()?)?;
    }
    transport.write_mem(DDR_BOOT_FLAG, &0u32.to_le_bytes())?;
    // ★ 实机 DDR 快照证实:原版下载的是内置 hc16xx 镜像(dump-updater 与
    // builtin blob 逐字节 0 差异),而非固件内嵌分区 —— 内嵌分区首字节
    // (80 03 02 92)与裸加载镜像不同,疑似压缩/包装格式,CPU 跳进去执行
    // 的是垃圾(死后探针:代码区=内嵌镜像头、BSS 未清零、alive 永不出现)。
    // 内嵌分区的解包格式逆向完成前,一律使用内置镜像。
    let updater = builtin_updater(chip);
    transport.write_mem(DDR_UPDATER_ADDR, updater)?;
    on_event(FlashEvent::UpdaterWritten { bytes: updater.len() });
    on_event(FlashEvent::FotaMode { full });

    on_event(FlashEvent::DownloadFotaDone);
    // 4b. Download FOTA (the original's vtable +0x20 / `FUN_0041b560`):
    // when the device DDR holds the whole image, stream it to 0xA0400000.
    // In header-only mode the updater pulls the payload through the
    // mailbox during the wait phase instead. skip_fota_download 为诊断开关。
    if full && !options.skip_fota_download {
        const SLICE: usize = 0x40000; // 256 KiB per progress step
        let total = firmware.size() as u32;
        let image = firmware.as_bytes();
        let mut off = 0usize;
        while off < total as usize {
            let end = (off + SLICE).min(total as usize);
            transport.write_mem(DDR_FOTA_FULL + off as u32, &image[off..end])?;
            off = end;
            on_event(FlashEvent::FotaWriteProgress {
                written: off as u32,
                total,
            });
        }
        // 采样校验:随机抽 4 个 1KiB 块读回比对,证明数据真实落在目标 DDR。
        // 采样偏移与长度都对齐到 4 字节 —— 设备侧 DDR 读取按字访问,非对齐
        // 读会返回错位数据造成假阳性。<0x800 的镜像放不下两次采样,直接
        // 跳过(下溢会 panic,审查发现 L4)。
        if total as usize >= 0x800 {
        let mut seed = total ^ 0x9E37_79B9;
        for _ in 0..4 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let raw = (seed as usize) % (total as usize - 0x400);
            let off = raw & !3; // 对齐采样起点
            let expect = &image[off..off + 0x400];
            let mut got = vec![0u8; 0x400];
            transport.read_mem(DDR_FOTA_FULL + off as u32, &mut got)?;
            let ok = got.as_slice() == expect;
            on_event(FlashEvent::VerifySlice {
                offset: off as u32,
                bytes: 0x400,
                ok,
            });
            if !ok {
                // 失败模式诊断:第一个差异位置 + 两侧 16 字节十六进制 + 分类
                let first_diff = got
                    .iter()
                    .zip(expect.iter())
                    .position(|(g, e)| g != e)
                    .unwrap_or(0);
                let lo = first_diff.saturating_sub(8);
                let hi = (first_diff + 8).min(0x400);
                let got_hex: String = got[lo..hi].iter().map(|b| format!("{b:02x}")).collect();
                let exp_hex: String = expect[lo..hi].iter().map(|b| format!("{b:02x}")).collect();
                let kind = if got.iter().all(|&b| b == 0xFF) {
                    "读回全 0xFF(区域未写入/被擦除?)"
                } else if got.iter().all(|&b| b == 0x00) {
                    "读回全 0x00(区域为空?)"
                } else {
                    "数据损坏或错位"
                };
                return Err(FlashError::Firmware(format!(
                    "DDR 写入校验失败 @ {off:#010x}+{first_diff:#x}: 期望 {exp_hex} / 实得 {got_hex}({kind})"
                )));
            }
        }
        }
    }

    // 4c. 探针:FOTA 大批量写入后,读回 boot 参数区核对 —— 若 dongle 写路径
    // 有越界/破坏,这里会直接暴露(参数区紧邻 updater 镜像下方)
    {
        // boot 参数布局:1ec=magic 1f0=fw_size 1f4=dst 1f8=opts 1fc=flag
        let mut bp = [0u8; 0x14]; // 0xa00001ec..0xa0000200
        transport.read_mem(DDR_BOOT_MAGIC, &mut bp)?;
        let magic = u32::from_le_bytes(bp[0..4].try_into().expect("20 bytes"));
        let fw_size = u32::from_le_bytes(bp[4..8].try_into().expect("20 bytes"));
        let dst = u32::from_le_bytes(bp[8..12].try_into().expect("20 bytes"));
        let opts = u32::from_le_bytes(bp[12..16].try_into().expect("20 bytes"));
        let flag = u32::from_le_bytes(bp[16..20].try_into().expect("20 bytes"));
        let ok = magic == if full { BOOT_MAGIC_FULL_FOTA } else { 0 }
            && dst == (if full { DDR_FOTA_FULL } else { DDR_FOTA_HEADER })
            && opts == options.boot_opts
            && flag == 0
            && fw_size == firmware.size() as u32;
        on_event(FlashEvent::BootParamsProbe {
            magic,
            dst,
            opts,
            flag,
            fw_size,
            ok,
        });
        if !ok {
            return Err(FlashError::Firmware(format!(
                "FOTA 写入后 boot 参数被破坏: magic={magic:#010x} fw_size={fw_size:#010x} dst={dst:#010x} opts={opts:#010x} flag={flag:#010x}"
            )));
        }
    }

    on_event(FlashEvent::DownloadFotaDone);
    // 4d. 可选:看门狗禁用实验(sfburn.ini AutoRun 在运行 updater 前写
    // 0xB8818504=0;若目标看门狗会在 EXEC 后复位 CPU,这一步能救活)
    if options.watchdog_disable {
        transport.write_mem(0xB881_8504, &0u32.to_le_bytes())?;
        on_event(FlashEvent::WatchdogDisabled);
    }

    // 5. Run Updater(vtable+0x24):EXEC + 观察窗
    //
    // EXEC 后目标复位自身 USB 并可能长时间不回到总线 —— full-FOTA-DDR
    // 模式下 updater 自主完成 NOR 烧写,不依赖 host(v0.2.32 真机:断电
    // 后固件已更新)。因此:目标在位时按原 alive 节奏等握手;目标离线时
    // 转入观察窗(默认 120s),周期报告状态;窗末目标仍未回归则报
    // UpdaterNoReturn(不可重试 —— 重跑全流程会再次 EXEC,可能打断
    // NOR 写入)。
    on_event(FlashEvent::RunUpdater);
    transport.exec(DDR_UPDATER_ADDR)?;
    let started = Instant::now();
    let alive_deadline = started + options.alive_timeout;
    let observe_deadline = started + options.updater_return_timeout;
    let mut alive = false;
    // 循环体首读必然先赋值(loop 至少执行一次),故不设初值
    let mut device_seen;
    let mut next_status = started + UPDATER_WAIT_STATUS;
    loop {
        let mut b = [0u8; 4];
        match transport.read_mem(MAILBOX_ALIVE_ADDR, &mut b) {
            Ok(_) => {
                device_seen = true;
                if u32::from_le_bytes(b) == MAILBOX_ALIVE_MAGIC {
                    alive = true;
                    break;
                }
            }
            Err(_) => device_seen = false,
        }
        let now = Instant::now();
        if device_seen && now >= alive_deadline {
            break;
        }
        if now >= observe_deadline {
            break;
        }
        if now >= next_status {
            // 会话标记诊断:updater 的 sys_hcprogrammer_check 在超时路径会把
            // 0xB8818A00 低半字改写为 0xE66A(会话检查失败)。EXEC 后若它从
            // 0x1995 变回 0xE66A = updater 的会话检查再次失败 —— 直接指认
            // "锁存/标记链路仍差一环"。
            let mut m = [0u8; 2];
            let (marker, marker_ok) = match transport.read_mem(REG_SESSION_MAGIC, &mut m) {
                Ok(_) => (u16::from_le_bytes(m), true),
                Err(_) => (0, false),
            };
            on_event(FlashEvent::UpdaterWait {
                elapsed_s: started.elapsed().as_secs() as u32,
                device_present: device_seen,
            });
            on_event(FlashEvent::WaitDiag {
                marker,
                marker_ok,
                device_present: device_seen,
            });
            next_status = now + UPDATER_WAIT_STATUS;
        }
        thread::sleep(if device_seen { ALIVE_POLL } else { Duration::from_secs(1) });
    }
    if !alive {
        if !device_seen {
            on_event(FlashEvent::RunUpdaterFail);
            return Err(FlashError::UpdaterNoReturn(
                started.elapsed().as_secs(),
            ));
        }
        // 死后探针(目标在位但 alive 未出现):判断 CPU 是否执行过任何指令
        // 1) updater 代码区头 64B(若 CPU 跑过且自修改,会变)
        // 2) BSS 区头 64B(crt0 会清零 .bss;未执行则保持下载时的 DDR 内容)
        // 3) alive 地址当前值
        let mut code = [0u8; 0x40];
        let _ = transport.read_mem(DDR_UPDATER_ADDR, &mut code);
        let mut bss = [0u8; 0x40];
        let bss_addr = DDR_UPDATER_ADDR + 0x805a8;
        let _ = transport.read_mem(bss_addr, &mut bss);
        let mut alive_now = [0u8; 4];
        let _ = transport.read_mem(MAILBOX_ALIVE_ADDR, &mut alive_now);
        let expect_code = &updater[..0x40.min(updater.len())];
        let code_same = code.as_slice() == expect_code;
        let bss_zero = bss.iter().all(|&b| b == 0);
        on_event(FlashEvent::PostMortem {
            code_intact: code_same,
            bss_zero,
            alive_value: u32::from_le_bytes(alive_now),
            code_head: code[..16].try_into().expect("64 bytes"),
            bss_head: bss[..16].try_into().expect("64 bytes"),
        });
        on_event(FlashEvent::RunUpdaterFail);
        return Err(FlashError::AliveTimeout);
    }
    on_event(FlashEvent::RunUpdaterOk);

    // 6. mailbox streaming loop(原版日志的 "Upgrade on-going")
    on_event(FlashEvent::UpgradeOngoing);
    // USBPcap 对照(原版整包直写会话):EXEC→alive 之后原版只发 PROGRESS
    // (0x1001)轮询与 FINISH(0x1002),**从不发 START(0x1000)** ——
    // 整包已在 DDR,updater 自主推进。START 仅 header-only 模式(信箱
    // 拉流)使用。
    if !full {
        send_ctrl(transport, MAILBOX_CMD_START)?;
    }
    let mut high_rounds = 0u32;
    loop {
        // Serve pending chunk requests first.
        let mut window = [0u8; MAILBOX_DATA_WINDOW];
        transport.read_mem(MAILBOX_DATA, &mut window)?;
        if let Some(req) = MailboxData::from_bytes(&window)
            && req.state == 2
            && req.cmd == 1
            && req.chunk_size == 0x1000
        {
            serve_chunk(transport, firmware, req, on_event)?;
            continue;
        }
        // Progress query.
        send_ctrl(transport, MAILBOX_CMD_PROGRESS)?;
        let percent = i32::from_le_bytes(poll_ctrl(transport, options)?.to_le_bytes());
        // FINISH 时机 = 进度 == 100(原版 FUN_0041b5b0 逐字对照)。99% 时
        // 最后几个 NOR 块仍在编程/校验,提前问"完成了吗"只会得到 -1
        // (v0.2.42 真机:98% → FINISH → 0xffffffff)。防卡死保险:连续
        // 100 轮 ≥99(≈11s)仍未到 100,强发 FINISH 探测真实状态。
        if percent >= 100 {
            send_ctrl(transport, MAILBOX_CMD_FINISH)?;
            let code = i32::from_le_bytes(poll_ctrl(transport, options)?.to_le_bytes());
            on_event(FlashEvent::Finished { code });
            if code == 0 {
                finish_success(transport, chip, options, on_event)?;
                return Ok(());
            }
            return Err(FlashError::DeviceResult(describe_result(code), code));
        }
        high_rounds = if percent >= 99 { high_rounds + 1 } else { 0 };
        let force_finish = high_rounds >= 100;
        if force_finish {
            send_ctrl(transport, MAILBOX_CMD_FINISH)?;
            let code = i32::from_le_bytes(poll_ctrl(transport, options)?.to_le_bytes());
            on_event(FlashEvent::Finished { code });
            if code == 0 {
                finish_success(transport, chip, options, on_event)?;
                return Ok(());
            }
            return Err(FlashError::DeviceResult(describe_result(code), code));
        }
        on_event(FlashEvent::Progress {
            percent: percent.clamp(0, 99) as u8,
        });
        thread::sleep(PROGRESS_POLL);
    }
}

/// 分区跳过补丁:把 `skip_parts` 命中的烧写条目在 payload_header 条目表里
/// 整体清零(32B),设备端解析条目表时跳过对应分区,不再烧写其内容。
///
/// 权威格式(docs/HC_FOTA_FORMAT_HANDOFF.md):
/// - payload_header @文件 0x40(1024B):crc@0x40 / entry_number@0x44 /
///   条目表 31×32B @0x60 起;
/// - partinfo 名字表与条目按索引一一对应(names[i] ↔ entry[i]),取自
///   [`FirmwareImage::partinfo_names`];
/// - §6 CRC 链式算法:`payload_header.crc = crc32(0, 表[crc 清 0], 1024)`
///   续 `crc32(payload)`;payload = 文件 0x440.. 末尾。之后的 fix_crc 会
///   重算 word0 —— 流式 CRC32 拼接等价于整文件计算,补丁只改内容。
///
/// 命中判定:条目名 ∈ skip_parts 且条目非空(len>0)。返回清零的条目数;
/// 无命中时不改镜像、直接返回 0。
///
/// **设备端对零化条目的处理需真机验证**(厂商打包器 `-s/--skip` 是打包期
/// 跳过,zero-entry 是烧录期跳过,路径未在真机确认)。
fn patch_skip_partitions(
    firmware: &mut FirmwareImage,
    skip_parts: &[String],
    on_event: &mut dyn FnMut(FlashEvent),
) -> usize {
    let Some(names) = firmware.partinfo_names() else {
        return 0;
    };
    let entries = firmware.payload_entries();
    // 与 partitions()(UI 数据源)同口径:只匹配 entry_type==0(normal)
    // 且名字非空的条目 —— 否则 skip_parts 里的 "updater"/"ddrinfo" 等名字
    // 会命中 type 2/3/4 条目,或空名命中全零名字槽(审查发现 L1)。
    let hit: Vec<(usize, String)> = entries
        .iter()
        .enumerate()
        .filter(|(i, e)| {
            e.entry_type == 0
                && e.length > 0
                && names
                    .get(*i)
                    .is_some_and(|n| !n.is_empty() && skip_parts.iter().any(|s| s == n))
        })
        .map(|(i, _)| (i, names[i].clone()))
        .collect();
    if hit.is_empty() {
        return 0;
    }
    {
        let data = firmware.as_bytes_mut();
        for (i, name) in &hit {
            // 32B 条目整体清零(含 index/offset/length/erase 等全部字段)
            let base = 0x60 + i * 32;
            data[base..base + 32].fill(0);
            on_event(FlashEvent::PartitionSkipped { name: name.clone() });
        }
        // 按 §6 重算 payload_header.crc:字段本身清 0 参与计算,payload
        // = 0x440 起到文件尾(= uncompressed_length − 1024,自洽)
        data[0x40..0x44].copy_from_slice(&0u32.to_le_bytes());
        let mut crc = crc32(0, &data[0x40..0x440]);
        crc = crc32(crc, &data[0x440..]);
        data[0x40..0x44].copy_from_slice(&crc.to_le_bytes());
    }
    hit.len()
}

/// FINISH=0 成功收尾(原版信箱循环尾 `FUN_0041b5b0` 顺序,逐字对照):
///
/// 1. 写 0x00 @[`REG_GPIO_RESET`] 释放会话 → [`FlashEvent::SessionReleased`]
/// 2. `Sleep(1000)`(原版照抄;确切目的未确证,给设备端处理释放留窗口)
/// 3. 看门狗重配(原版 vtable+0x54,按芯片族分支)→
///    [`FlashEvent::WatchdogRearmed`]
///
/// 看门狗踢出后 SoC 数秒内复位重启进新固件 —— **仅靠 0x00 释放不复位**
/// (v0.3.0 真机问题 2 根因:释放后 updater 永远活着)。重配必须发生在
/// 本函数内、返回后 job 线程随即关句柄(与原版 vtable+0x60 一致);
/// **失败路径绝不调用本函数**。auto_reset=false(会话保持)时只返回、
/// 不释放也不踢看门狗。
fn finish_success(
    transport: &mut dyn Transport,
    chip: ChipType,
    options: &FlashOptions,
    on_event: &mut dyn FnMut(FlashEvent),
) -> Result<(), FlashError> {
    if options.auto_reset && !options.skip_reset_gpio {
        // 收尾错误映射为 PostFinish:此时 Finished{0} 已回报、NOR 已写完,
        // 收尾失败必须与"烧写失败"区分 —— 调用方对 Transport 类错误会重试
        // 全流程,对一台已烧好的设备重跑 = 再次 EXEC(审查发现 M1)。
        // HC17xx 序列中断会把看门狗留在解锁态(LOCK=0x1ACCE551),错误信息
        // 中提示手动复位兜底。
        let r = (|| -> Result<(), FlashError> {
            transport.write_mem(REG_GPIO_RESET, &[0])?;
            // 释放动作显性化(v0.3.0 真机反馈:复位视觉不可见)
            on_event(FlashEvent::SessionReleased);
            thread::sleep(RELEASE_TO_WDT_DELAY);
            rearm_watchdog(transport, chip)
        })();
        if let Err(e) = r {
            return Err(FlashError::PostFinish(format!(
                "{e}(HC17xx 设备的看门狗可能停留在解锁态;设备如未自动重启请手动复位)"
            )));
        }
        on_event(FlashEvent::WatchdogRearmed { family: chip.name() });
    }
    Ok(())
}

/// 看门狗重配(原版 vtable+0x54 `FUN_0041ce80` 逐字对照,32 位寄存器写)。
///
/// 族码 = 芯片分类(与 updater 选择同源,原版 record+0x74):
///
/// | 族 | 序列 |
/// |----|------|
/// | HC15xx/HC16xx | `LOAD ← 0xFFF9_900C` → `CTRL ← 0x26`(直配,无锁)|
/// | HC17xx-A(0x1700Axxx)| `LOCK ← 0x1ACCE551`(解锁)→ `LOAD ← 0xFFFF_FFF0` → `CTRL ← 2` → `CTRL2 ← 0xC100` → `LOCK ← 0`(重锁)|
///
/// 写入后看门狗开始倒计时(数秒级),**调用后不得再做任何设备操作**。
fn rearm_watchdog(transport: &mut dyn Transport, chip: ChipType) -> Result<(), FlashError> {
    match chip {
        ChipType::Hc15xx | ChipType::Hc16xx => {
            transport.write_mem(REG_WDT_LOAD, &0xFFF9_900Cu32.to_le_bytes())?;
            transport.write_mem(REG_WDT_CTRL, &0x26u32.to_le_bytes())?;
        }
        ChipType::Hc17xx => {
            // 0x1ACCE551("ACCESS-ENABLE"谐音,ARM 看门狗解锁魔数)
            transport.write_mem(REG_WDT_LOCK, &0x1ACC_E551u32.to_le_bytes())?;
            transport.write_mem(REG_WDT_LOAD, &0xFFFF_FFF0u32.to_le_bytes())?;
            transport.write_mem(REG_WDT_CTRL, &0x2u32.to_le_bytes())?;
            transport.write_mem(REG_WDT_CTRL2, &0xC100u32.to_le_bytes())?;
            transport.write_mem(REG_WDT_LOCK, &0u32.to_le_bytes())?;
        }
    }
    Ok(())
}

/// Write the 16-byte control request.
fn send_ctrl(transport: &mut dyn Transport, cmd: u32) -> Result<(), FlashError> {
    let req = MailboxCtrl { kind: 1, cmd, state: 1 };
    transport.write_mem(MAILBOX_CTRL, &req.to_bytes())?;
    Ok(())
}

/// Poll the control mailbox until the device marks the reply ready
/// (word 2 == 2); returns the reply word 3 (percent / result code).
fn poll_ctrl(transport: &mut dyn Transport, options: &FlashOptions) -> Result<u32, FlashError> {
    let mut buf = [0u8; MAILBOX_CTRL_WINDOW];
    let deadline = Instant::now() + options.reply_timeout;
    loop {
        transport.read_mem(MAILBOX_CTRL, &mut buf)?;
        let state = u32::from_le_bytes(buf[8..12].try_into().expect("window is 16 bytes"));
        if state == 2 {
            return Ok(u32::from_le_bytes(buf[12..16].try_into().expect("window is 16 bytes")));
        }
        if Instant::now() >= deadline {
            return Err(FlashError::ReplyTimeout);
        }
        thread::sleep(CTRL_POLL);
    }
}

/// Serve one chunk request from the firmware image.
fn serve_chunk(
    transport: &mut dyn Transport,
    firmware: &FirmwareImage,
    req: MailboxData,
    on_event: &mut dyn FnMut(FlashEvent),
) -> Result<(), FlashError> {
    let size = firmware.size();
    let mut n = req.nbytes;
    if req.offset as usize >= size || (req.offset as usize) + n as usize > size {
        // The original clamps to the image end when its trailing-data flag
        // is unset; clamping unconditionally is safe for both variants.
        if req.offset as usize >= size {
            return Err(FlashError::ChunkOutOfRange {
                offset: req.offset,
                size,
            });
        }
        n = (size - req.offset as usize) as u32;
    }
    let chunk = &firmware.as_bytes()[req.offset as usize..req.offset as usize + n as usize];

    // 应答记录按协议口径构造:state=2、cmd 1→2(§11 差异项,原版如此)。
    // 旧实现 cmd 回显 1 —— 与请求谓词同形,host 下轮读到自己的应答会再
    // 服务一遍(自回显冗余/双消费竞态窗口,审查发现 L6)。
    // CRC 覆盖应答记录(crc 字段清零)‖ chunk:截断时 nbytes=n,若沿用
    // 请求记录(nbytes=req.nbytes)算 CRC,设备端按收到的应答重算必不匹配
    // (审查发现 M9)。
    let reply = MailboxData {
        state: 2,
        chunk_size: req.chunk_size,
        cmd: 2,
        offset: req.offset,
        dst: req.dst,
        nbytes: n,
        crc: 0,
    };
    let mut rec = reply.to_bytes();
    let crc = crc32(crc32(0, &rec), chunk);
    rec[24..28].copy_from_slice(&crc.to_le_bytes());

    transport.write_mem(req.dst, chunk)?;
    transport.write_mem(MAILBOX_DATA, &rec)?;
    on_event(FlashEvent::ChunkServed {
        offset: req.offset,
        bytes: n as usize,
        dst: req.dst,
        crc,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{flash_fota, FlashError, FlashEvent, FlashOptions};
    use crate::protocol::{
        MailboxData, MAILBOX_ALIVE_MAGIC, MAILBOX_CTRL, MAILBOX_DATA, REG_CHIP_ID,
        REG_GPIO_RESET, REG_WDT_CTRL, REG_WDT_CTRL2, REG_WDT_LOAD, REG_WDT_LOCK,
    };
    use crate::transport::{MockTransport, Transport, TransportError};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// 模拟设备侧锁存寄存器:普通存储,读回写入值(0xA5)。
    struct LatchEcho<T: Transport>(T);

    impl<T: Transport> Transport for LatchEcho<T> {
        fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError> {
            if addr == REG_GPIO_RESET && !buf.is_empty() {
                buf[0] = 0xA5;
                if buf.len() > 1 {
                    self.0.read_mem(addr, &mut buf[1..])?;
                }
                return Ok(());
            }
            self.0.read_mem(addr, buf)
        }
        fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError> {
            self.0.write_mem(addr, data)
        }
        fn exec(&mut self, entry: u32) -> Result<(), TransportError> {
            self.0.exec(entry)
        }
    }

    /// Minimal firmware: header + `ddrinfo` script (one DDR-size write) +
    /// payload.
    fn firmware() -> Vec<u8> {
        let mut v = vec![0u8; 0x440];
        let off = 0x40;
        v[off..off + 4].copy_from_slice(&crate::protocol::DDRINFO_MAGIC.to_le_bytes());
        // one entry: Write32 bank1 (0xb8801000) ← 0x02 → DDR size 64 MiB
        v[off + 16..off + 20].copy_from_slice(&0x32u32.to_le_bytes());
        v[off + 20..off + 24].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        v[off + 24..off + 28].copy_from_slice(&0x02u32.to_le_bytes());
        v[off + 28..off + 32].copy_from_slice(&0u32.to_le_bytes());
        // terminator
        v[off + 32..off + 36].copy_from_slice(&0xADDE_CC10u32.to_le_bytes());
        v
    }

    /// A scripted device role played over a `MockTransport`:
    ///
    /// - reads of the data mailbox pop the next scripted chunk request; when
    ///   the script is exhausted the device reports an idle mailbox
    ///   (all-zero record), simulating "request consumed".
    /// - reads of the control mailbox pop the next scripted reply; an empty
    ///   queue means "reply not ready yet" (all-zero window).
    struct ScriptedDevice {
        inner: MockTransport,
        data_script: Arc<Mutex<VecDeque<MailboxData>>>,
        ctrl_script: Arc<Mutex<VecDeque<(u32, u32)>>>,
        served: Arc<Mutex<Vec<(u32, u32)>>>,
    }

    impl ScriptedDevice {
        fn new(script: Vec<MailboxData>) -> Self {
            let inner = MockTransport::new();
            inner.seed_word(REG_CHIP_ID, 0x1600_0001);
            Self {
                inner,
                data_script: Arc::new(Mutex::new(script.into())),
                ctrl_script: Arc::new(Mutex::new(VecDeque::new())),
                served: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn set_alive(&self) {
            self.inner
                .seed_word(crate::protocol::MAILBOX_ALIVE_ADDR, MAILBOX_ALIVE_MAGIC);
        }

        fn queue_ctrl(&self, replies: &[(u32, u32)]) {
            self.ctrl_script
                .lock()
                .expect("lock")
                .extend(replies.iter().copied());
        }
    }

    impl Transport for ScriptedDevice {
        fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError> {
            if addr == MAILBOX_DATA {
                let next = self.data_script.lock().expect("lock").pop_front();
                match next {
                    Some(req) => self.inner.write_mem(MAILBOX_DATA, &req.to_bytes())?,
                    // Idle mailbox: the device consumed the previous answer.
                    None => self.inner.write_mem(MAILBOX_DATA, &[0u8; 28])?,
                }
            }
            if addr == MAILBOX_CTRL {
                let next = self.ctrl_script.lock().expect("lock").pop_front();
                match next {
                    Some((state, value)) => {
                        let mut r = [0u8; 16];
                        r[8..12].copy_from_slice(&state.to_le_bytes());
                        r[12..16].copy_from_slice(&value.to_le_bytes());
                        self.inner.write_mem(MAILBOX_CTRL, &r)?;
                    }
                    None => self.inner.write_mem(MAILBOX_CTRL, &[0u8; 16])?,
                }
            }
            self.inner.read_mem(addr, buf)
        }

        fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError> {
            if addr == MAILBOX_DATA
                && let Some(reply) = MailboxData::from_bytes(data)
                && reply.state == 2
                && reply.nbytes > 0
            {
                self.served
                    .lock()
                    .expect("lock")
                    .push((reply.offset, reply.nbytes));
            }
            self.inner.write_mem(addr, data)
        }

        fn exec(&mut self, _entry: u32) -> Result<(), TransportError> {
            Ok(())
        }
    }

    #[test]
    fn happy_path_single_chunk_then_progress() {
        let fw = firmware();
        let chunk_req = MailboxData {
            state: 2,
            chunk_size: 0x1000,
            cmd: 1,
            offset: 0,
            dst: 0xA040_0000,
            nbytes: fw.len() as u32,
            crc: 0,
        };
        let dev = ScriptedDevice::new(vec![chunk_req]);
        dev.set_alive();
        dev.queue_ctrl(&[(2, 100), (2, 0)]); // progress=100 → finish(code=0)

        let served = Arc::clone(&dev.served);
        let mut image = crate::firmware::FirmwareImage::new(fw);
        // fix_crc zeroes word 0 first (matches the device-side check).
        let mut normalized = image.as_bytes().to_vec();
        normalized[0..4].copy_from_slice(&0u32.to_le_bytes());
        let expected_crc = crate::crc32::crc32(0, &normalized);
        let events = Arc::new(Mutex::new(Vec::new()));
        let events2 = Arc::clone(&events);
        let mut on_event = move |e: FlashEvent| {
            events2.lock().expect("lock").push(e);
        };
        flash_fota(&mut LatchEcho(dev), &mut image, &FlashOptions::default(), &mut on_event)
            .expect("flash succeeds");

        let served = served.lock().expect("lock").clone();
        assert_eq!(served.len(), 1, "one chunk served: {served:?}");
        assert_eq!(served[0].0, 0);
        assert_eq!(served[0].1 as usize, 0x440);

        let events = events.lock().expect("lock").clone();
        assert!(events.iter().any(|e| matches!(
            e,
            FlashEvent::ChipId { family: "HC16xx", .. }
        )));
        assert!(events
            .iter()
            .any(|e| matches!(e, FlashEvent::FotaMode { full: true })));
        assert!(events
            .iter()
            .any(|e| matches!(e, FlashEvent::Finished { code: 0 })));
        // 成功路径(auto_reset 默认开)写 0x00 释放后必须发出 SessionReleased
        // (v0.3.0 真机反馈:复位视觉不可见)
        assert!(events
            .iter()
            .any(|e| matches!(e, FlashEvent::SessionReleased)));
        // CRC fix-up happened on the image.
        assert_eq!(image.stored_crc(), Some(expected_crc));
    }

    #[test]
    fn device_failure_code_surfaces() {
        let fw = firmware();
        let chunk_req = MailboxData {
            state: 2,
            chunk_size: 0x1000,
            cmd: 1,
            offset: 0,
            dst: 0xA040_0000,
            nbytes: 0x1000,
            crc: 0,
        };
        let dev = ScriptedDevice::new(vec![chunk_req]);
        dev.set_alive();
        // progress=100 triggers the finish command, whose scripted reply is
        // the device-side "upgrade" failure code.
        dev.queue_ctrl(&[(2, 100), (2, -0x11i32 as u32)]);

        let mut image = crate::firmware::FirmwareImage::new(fw);
        let err = flash_fota(&mut LatchEcho(dev), &mut image, &FlashOptions::default(), &mut |_e: FlashEvent| {})
            .expect_err("device failure must surface");
        assert!(matches!(err, FlashError::DeviceResult("upgrade", -0x11)), "{err:?}");
    }

    #[test]
    fn alive_timeout_aborts() {
        // No alive magic seeded: the handshake poll must time out.
        let dev = ScriptedDevice::new(Vec::new());
        let mut image = crate::firmware::FirmwareImage::new(firmware());
        let opts = FlashOptions {
            alive_timeout: std::time::Duration::from_millis(80),
            ..FlashOptions::default()
        };
        let err = flash_fota(&mut LatchEcho(dev), &mut image, &opts, &mut |_e: FlashEvent| {})
            .expect_err("must time out");
        assert!(matches!(err, FlashError::AliveTimeout), "{err:?}");
    }

    #[test]
    fn unknown_chip_rejected() {
        let t = MockTransport::new();
        t.seed_word(REG_CHIP_ID, 0x1234_5678);
        let mut image = crate::firmware::FirmwareImage::new(firmware());
        let err = flash_fota(&mut LatchEcho(t), &mut image, &FlashOptions::default(), &mut |_e: FlashEvent| {})
            .expect_err("must fail");
        assert!(matches!(err, FlashError::UnknownChipId(0x1234_5678)));
    }

    #[test]
    fn missing_ddrinfo_rejected() {
        let t = LatchEcho(MockTransport::new());
        t.0.seed_word(REG_CHIP_ID, 0x1600_0001);
        let mut image = crate::firmware::FirmwareImage::new(vec![0u8; 0x100]);
        let err = flash_fota(&mut LatchEcho(t), &mut image, &FlashOptions::default(), &mut |_e: FlashEvent| {})
            .expect_err("must fail");
        assert!(matches!(err, FlashError::Firmware(_)), "{err:?}");
    }

    #[test]
    fn progress_events_capped_below_100() {
        let fw = firmware();
        let chunk_req = MailboxData {
            state: 2,
            chunk_size: 0x1000,
            cmd: 1,
            offset: 0,
            dst: 0xA040_0000,
            nbytes: 0x1000,
            crc: 0,
        };
        let dev = ScriptedDevice::new(vec![chunk_req]);
        dev.set_alive();
        dev.queue_ctrl(&[(2, 100), (2, 0)]);
        let mut image = crate::firmware::FirmwareImage::new(fw);
        let events = Arc::new(Mutex::new(Vec::new()));
        let events2 = Arc::clone(&events);
        let mut on_event = move |e: FlashEvent| {
            events2.lock().expect("lock").push(e);
        };
        flash_fota(&mut LatchEcho(dev), &mut image, &FlashOptions::default(), &mut on_event)
            .expect("flash succeeds");
        let events = events.lock().expect("lock").clone();
        assert!(events
            .iter()
            .all(|e| !matches!(e, FlashEvent::Progress { percent: 100 })));
    }

    // ---- 阶段状态机(phase_of_event)映射表测试 ----

    /// 每个代表性事件一条断言:阶段号 + 阶段百分比(含边界)。
    #[test]
    fn phase_of_event_mapping_table() {
        use super::phase_of_event;
        let cases: Vec<(FlashEvent, (u8, Option<u8>))> = vec![
            // 0 建立会话
            (FlashEvent::SessionLatched, (0, None)),
            (
                FlashEvent::SessionMagic { previous: 0, written: true, final_word: 0x1995 },
                (0, None),
            ),
            (FlashEvent::ChipId { id: 0x1600_0001, family: "HC16xx" }, (0, None)),
            (FlashEvent::CrcFixed { old: 0, new: 1 }, (0, None)),
            (FlashEvent::PartitionSkipped { name: "boot".into() }, (0, None)),
            (FlashEvent::PartitionPatchDone { count: 1 }, (0, None)),
            // 1 初始化内存
            (FlashEvent::DdrInit { ddr_size: 0x0400_0000 }, (1, None)),
            // 2 写入烧录程序
            (FlashEvent::UpdaterWritten { bytes: 0x82000 }, (2, None)),
            // 3 写入固件
            (FlashEvent::FotaMode { full: true }, (3, None)),
            (FlashEvent::DownloadFotaDone, (3, None)),
            (FlashEvent::VerifySlice { offset: 0, bytes: 0x400, ok: true }, (3, None)),
            // FotaWriteProgress 百分比 = written*100/total,saturating + clamp 0..=99
            (FlashEvent::FotaWriteProgress { written: 50, total: 100 }, (3, Some(50))),
            (FlashEvent::FotaWriteProgress { written: u32::MAX, total: 1 }, (3, Some(99))),
            (FlashEvent::FotaWriteProgress { written: 0, total: 0 }, (3, Some(0))),
            // 4 启动烧录程序
            (FlashEvent::RunUpdater, (4, None)),
            (FlashEvent::RunUpdaterOk, (4, None)),
            (FlashEvent::RunUpdaterFail, (4, None)),
            (FlashEvent::UpdaterAlive, (4, None)),
            (
                FlashEvent::BootParamsProbe {
                    magic: 0,
                    dst: 0,
                    opts: 0,
                    flag: 0,
                    fw_size: 0,
                    ok: true,
                },
                (4, None),
            ),
            (
                FlashEvent::PostMortem {
                    code_intact: true,
                    bss_zero: false,
                    alive_value: 0,
                    code_head: [0; 16],
                    bss_head: [0; 16],
                },
                (4, None),
            ),
            // 5 烧写闪存:设备端百分比透传
            (FlashEvent::UpgradeOngoing, (5, None)),
            (FlashEvent::Progress { percent: 42 }, (5, Some(42))),
            // 6 完成:成功 100,失败无百分比
            (FlashEvent::Finished { code: 0 }, (6, Some(100))),
            (FlashEvent::Finished { code: -0x11 }, (6, None)),
            // 会话释放(成功路径写 0x00 后发)= 阶段 6
            (FlashEvent::SessionReleased, (6, None)),
            // 看门狗重配(成功收尾,踢出复位)= 阶段 6
            (FlashEvent::WatchdogRearmed { family: "HC16xx" }, (6, None)),
        ];
        for (ev, expect) in &cases {
            assert_eq!(phase_of_event(ev), Some(*expect), "event {ev:?}");
        }
        // 非阶段事件(WaitDiag / WatchdogDisabled / UpdaterWait / ChunkServed)
        // → None:不推阶段
        assert_eq!(
            phase_of_event(&FlashEvent::WaitDiag {
                marker: 0x1995,
                marker_ok: true,
                device_present: true,
            }),
            None
        );
        assert_eq!(phase_of_event(&FlashEvent::WatchdogDisabled), None);
        assert_eq!(
            phase_of_event(&FlashEvent::UpdaterWait { elapsed_s: 3, device_present: false }),
            None
        );
        assert_eq!(
            phase_of_event(&FlashEvent::ChunkServed {
                offset: 0,
                bytes: 0x1000,
                dst: 0,
                crc: 0,
            }),
            None
        );
    }

    // ---- 分区跳过补丁单测 ----

    /// 构造 32B hcfota_entry(upgrade 变体,权威布局,docs/
    /// HC_FOTA_FORMAT_HANDOFF.md §1)。
    #[allow(clippy::too_many_arguments)]
    fn mk_entry(
        idx: u8,
        dev_index: u8,
        dev_type: u8,
        enable: u8,
        off_pay: u32,
        len: u32,
        erase: u32,
        etype: u8,
        off_dev: u32,
    ) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[0] = idx;
        e[1] = dev_index;
        e[2] = dev_type;
        e[3] = enable;
        e[4..8].copy_from_slice(&off_pay.to_le_bytes());
        e[8..12].copy_from_slice(&len.to_le_bytes());
        e[12..16].copy_from_slice(&erase.to_le_bytes());
        e[16] = etype;
        e[20..24].copy_from_slice(&off_dev.to_le_bytes());
        e
    }

    /// 最小容器固件:64B header + 1024B payload_header(3 条目
    /// boot / user_data / partinfo)+ payload(boot/user_data 内容 +
    /// partinfo 名字表)。布局对齐 docs/HC_FOTA_FORMAT_HANDOFF.md。
    fn container_firmware() -> Vec<u8> {
        let mut v = vec![0u8; 0x440];
        v[0x44..0x48].copy_from_slice(&3u32.to_le_bytes());
        v[0x60..0x80].copy_from_slice(&mk_entry(0, 0, 0, 1, 0x0, 0x100, 0x100, 0, 0x0));
        v[0x80..0xA0].copy_from_slice(&mk_entry(1, 0, 0, 1, 0x100, 0x100, 0x100, 0, 0x1000));
        v[0xA0..0xC0].copy_from_slice(&mk_entry(2, 0xFF, 6, 0, 0x200, 0x1F0, 0, 4, 0xFFFF_FFFF));
        v.resize(0x440 + 0x200 + 0x1F0, 0);
        // boot / user_data 内容做可辨识标记
        for b in &mut v[0x440..0x540] {
            *b = 0xAA;
        }
        for b in &mut v[0x540..0x640] {
            *b = 0xBB;
        }
        // partinfo 名字表(names[i] ↔ entry[i],16B 槽位 NUL 终止)
        let pi = 0x440 + 0x200;
        v[pi..pi + 5].copy_from_slice(b"boot\0");
        v[pi + 16..pi + 26].copy_from_slice(b"user_data\0");
        v[pi + 32..pi + 41].copy_from_slice(b"partinfo\0");
        v
    }

    #[test]
    fn partition_skip_patch_zeroes_entries_and_recomputes_crc() {
        let mut image = crate::firmware::FirmwareImage::new(container_firmware());
        assert!(image.is_container(), "最小容器应被识别为分区容器");
        let boot_entry_before = image.as_bytes()[0x60..0x80].to_vec();

        let events = Arc::new(Mutex::new(Vec::new()));
        let events2 = Arc::clone(&events);
        let mut on_event = move |e: FlashEvent| {
            events2.lock().expect("lock").push(e);
        };
        let count =
            super::patch_skip_partitions(&mut image, &["user_data".to_string()], &mut on_event);
        assert_eq!(count, 1, "应恰好清零 user_data 一个条目");

        // 事件:只跳过 user_data,未动 boot
        let events = events.lock().expect("lock").clone();
        assert_eq!(
            events,
            vec![FlashEvent::PartitionSkipped {
                name: "user_data".into()
            }]
        );

        let data = image.as_bytes();
        // user_data 条目 32B 全零;boot 条目原样
        assert!(data[0x80..0xA0].iter().all(|&b| b == 0), "user_data 条目应全零");
        assert_eq!(&data[0x60..0x80], &boot_entry_before[..], "boot 条目不应被改动");

        // payload_header.crc == §6 链式重算值:字段清 0 后
        // crc32(0, ph, 1024) 续 crc32(payload)
        let expect_ph = {
            let mut ph = data[0x40..0x440].to_vec();
            ph[0..4].copy_from_slice(&0u32.to_le_bytes());
            crate::crc32::crc32(crate::crc32::crc32(0, &ph), &data[0x440..])
        };
        assert_eq!(
            u32::from_le_bytes(data[0x40..0x44].try_into().expect("crc field")),
            expect_ph
        );

        // fix_crc 后 word0 == 链式期望值:header[crc 清 0] 续 payload_header
        // 续 payload —— 流式 CRC32 拼接等价于整文件计算(zlib 口径,
        // 与 crc32.rs 一致,其标准校验值 0xCBF43926 已单测钉死)
        let word0 = image.fix_crc();
        let whole = image.as_bytes().to_vec();
        let expect_w0 = {
            let mut w = whole.clone();
            w[0..4].copy_from_slice(&0u32.to_le_bytes());
            let c = crate::crc32::crc32(0, &w[..0x40]);
            let c = crate::crc32::crc32(c, &w[0x40..0x440]);
            crate::crc32::crc32(c, &w[0x440..])
        };
        assert_eq!(word0, expect_w0);
        assert_eq!(image.stored_crc(), Some(expect_w0));
    }

    #[test]
    fn partition_skip_patch_no_hit_leaves_image_untouched() {
        let mut image = crate::firmware::FirmwareImage::new(container_firmware());
        let before = image.as_bytes().to_vec();
        let mut on_event = |_: FlashEvent| {};
        let count = super::patch_skip_partitions(&mut image, &["eromfs".to_string()], &mut on_event);
        assert_eq!(count, 0, "无命中不改镜像");
        assert_eq!(image.as_bytes(), &before[..]);
    }

    #[test]
    fn auto_reset_controls_gpio_release_write() {
        // 默认值:skip_parts 空、auto_reset = true
        let defaults = FlashOptions::default();
        assert!(defaults.skip_parts.is_empty());
        assert!(defaults.auto_reset);

        // auto_reset = true(默认):成功后写 0x00 @REG_GPIO_RESET 复位释放
        let dev = ScriptedDevice::new(Vec::new());
        dev.set_alive();
        dev.queue_ctrl(&[(2, 100), (2, 0)]);
        let mut inner = dev.inner.clone();
        let mut image = crate::firmware::FirmwareImage::new(firmware());
        flash_fota(&mut LatchEcho(dev), &mut image, &FlashOptions::default(), &mut |_| {})
            .expect("flash succeeds");
        let mut b = [0u8; 1];
        inner.read_mem(REG_GPIO_RESET, &mut b).expect("read");
        assert_eq!(b[0], 0x00, "auto_reset=true 应写 0x00 释放设备");

        // auto_reset = false:成功后不写复位,锁存值 0xA5 保留(会话不释放)
        let dev = ScriptedDevice::new(Vec::new());
        dev.set_alive();
        dev.queue_ctrl(&[(2, 100), (2, 0)]);
        let mut inner = dev.inner.clone();
        let mut image = crate::firmware::FirmwareImage::new(firmware());
        let opts = FlashOptions {
            auto_reset: false,
            ..FlashOptions::default()
        };
        flash_fota(&mut LatchEcho(dev), &mut image, &opts, &mut |_| {})
            .expect("flash succeeds");
        let mut b = [0u8; 1];
        inner.read_mem(REG_GPIO_RESET, &mut b).expect("read");
        assert_eq!(b[0], 0xA5, "auto_reset=false 不应写 0x00(会话保持)");
    }

    #[test]
    fn watchdog_rearm_sequence_per_family() {
        // 成功路径(auto_reset=true)必须按原版 vtable+0x54 FUN_0041ce80
        // 序列重配看门狗 —— 看门狗踢出后 SoC 复位重启进新固件("烧录完成
        // 后设备重启"的机制;v0.3.0 真机问题 2:仅写 0x00 释放不复位)。
        let read_word = |t: &mut dyn Transport, addr: u32| {
            let mut b = [0u8; 4];
            t.read_mem(addr, &mut b).expect("read");
            u32::from_le_bytes(b)
        };

        // HC16xx(0x1600xxxx → 族 2):LOAD ← 0xFFF9900C → CTRL ← 0x26
        let dev = ScriptedDevice::new(Vec::new());
        dev.set_alive();
        dev.queue_ctrl(&[(2, 100), (2, 0)]);
        let mut inner = dev.inner.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev2 = Arc::clone(&events);
        let mut image = crate::firmware::FirmwareImage::new(firmware());
        flash_fota(&mut LatchEcho(dev), &mut image, &FlashOptions::default(), &mut |e| {
            ev2.lock().expect("lock").push(e);
        })
        .expect("flash succeeds");
        assert_eq!(read_word(&mut inner, REG_WDT_LOAD), 0xFFF9_900C, "HC16xx 看门狗重载值");
        assert_eq!(read_word(&mut inner, REG_WDT_CTRL), 0x26, "HC16xx 看门狗控制");
        assert_eq!(read_word(&mut inner, REG_WDT_LOCK), 0, "HC16xx 不动锁寄存器");
        // 事件顺序:SessionReleased → WatchdogRearmed(family 与 ChipId 一致)
        let events = events.lock().expect("lock").clone();
        let rel = events
            .iter()
            .position(|e| matches!(e, FlashEvent::SessionReleased))
            .expect("SessionReleased 应发出");
        assert!(
            matches!(
                events.get(rel + 1),
                Some(FlashEvent::WatchdogRearmed { family: "HC16xx" })
            ),
            "SessionReleased 后应紧跟 WatchdogRearmed,实际 {events:?}"
        );

        // HC17xx-A(0x1700Axxx → 族 3):解锁 → 配置 → 重锁
        let dev = ScriptedDevice::new(Vec::new());
        dev.inner.seed_word(REG_CHIP_ID, 0x1700_A001);
        dev.set_alive();
        dev.queue_ctrl(&[(2, 100), (2, 0)]);
        let mut inner = dev.inner.clone();
        let mut image = crate::firmware::FirmwareImage::new(firmware());
        flash_fota(&mut LatchEcho(dev), &mut image, &FlashOptions::default(), &mut |_| {})
            .expect("flash succeeds");
        assert_eq!(read_word(&mut inner, REG_WDT_LOCK), 0, "HC17xx 序列以重锁收尾");
        assert_eq!(read_word(&mut inner, REG_WDT_LOAD), 0xFFFF_FFF0, "HC17xx 看门狗重载值");
        assert_eq!(read_word(&mut inner, REG_WDT_CTRL), 2, "HC17xx 看门狗控制");
        assert_eq!(read_word(&mut inner, REG_WDT_CTRL2), 0xC100, "HC17xx 控制寄存器 2");

        // auto_reset = false:看门狗寄存器一律不动(会话保持)
        let dev = ScriptedDevice::new(Vec::new());
        dev.set_alive();
        dev.queue_ctrl(&[(2, 100), (2, 0)]);
        let mut inner = dev.inner.clone();
        let mut image = crate::firmware::FirmwareImage::new(firmware());
        let opts = FlashOptions {
            auto_reset: false,
            ..FlashOptions::default()
        };
        flash_fota(&mut LatchEcho(dev), &mut image, &opts, &mut |_| {}).expect("flash succeeds");
        assert_eq!(read_word(&mut inner, REG_WDT_LOAD), 0, "auto_reset=false 不应写看门狗");
        assert_eq!(read_word(&mut inner, REG_WDT_CTRL), 0, "auto_reset=false 不应写看门狗");
    }
}
