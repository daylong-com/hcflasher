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
//! 6. finish command; success releases the board via the reset GPIO

use std::thread;
use std::time::{Duration, Instant};

use crate::chip::classify;
use crate::crc32::crc32;
use crate::ddr::{run_script, DdrError};
use crate::firmware::FirmwareImage;
use crate::protocol::{
    self, describe_result, MailboxCtrl, MailboxData, BOOT_MAGIC_FULL_FOTA, DDR_BOOT_FLAG,
    DDR_BOOT_FOTA_DST, DDR_BOOT_FW_SIZE, DDR_BOOT_MAGIC, DDR_BOOT_OPTS, DDR_FOTA_FULL,
    DDR_FOTA_HEADER, DDR_FULL_MARGIN, DDR_UPDATER_ADDR, FOTA_HEADER_LEN, MAILBOX_ALIVE_ADDR,
    MAILBOX_ALIVE_MAGIC, MAILBOX_CMD_FINISH, MAILBOX_CMD_PROGRESS, MAILBOX_CMD_START,
    MAILBOX_CTRL, MAILBOX_DATA, REG_CHIP_ID, REG_GPIO_RESET, REG_SESSION_MAGIC,
    SESSION_MAGIC_PROGRAMMER,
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
/// Default latch-echo wait: the target processes the 0xA5 latch within
/// ~1s and flips the register to 0x5A (observed on real hardware).
const DEFAULT_LATCH_TIMEOUT: Duration = Duration::from_secs(8);
/// Delay between alive polls (original: `Sleep(250)`).
const ALIVE_POLL: Duration = Duration::from_millis(250);
/// Delay between progress polls (original: `Sleep(100)`).
const PROGRESS_POLL: Duration = Duration::from_millis(100);
/// Delay between control-mailbox reply polls (original: `Sleep(5)`).
const CTRL_POLL: Duration = Duration::from_millis(5);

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
}

/// Progress/trace events emitted during a flash run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// 诊断开关:EXEC 前写 0xB8818504=0(sfburn.ini AutoRun 同款,疑似看门狗禁用)。
    pub watchdog_disable: bool,
    /// updater 来源:"embedded"(固件内嵌,原版默认)或 "builtin"(内置镜像)。
    pub updater_source: String,
    /// How long to wait for the 0x5A latch echo after writing 0xA5.
    pub latch_timeout: Duration,
    /// How long to wait for each control-mailbox reply before giving up.
    ///
    /// The original polls forever; a bounded wait turns a mid-flash device
    /// failure into a clean error instead of a hung thread.
    pub reply_timeout: Duration,
}

impl Default for FlashOptions {
    fn default() -> Self {
        Self {
            boot_opts: protocol::BOOT_OPTS_USB,
            external_ddr_script: None,
            skip_reset_gpio: false,
            alive_timeout: DEFAULT_ALIVE_TIMEOUT,
            updater_return_timeout: DEFAULT_UPDATER_RETURN_TIMEOUT,
            latch_timeout: DEFAULT_LATCH_TIMEOUT,
            session_already_latched: false,
            skip_fota_download: false,
            watchdog_disable: false,
            updater_source: String::from("embedded"),
            reply_timeout: DEFAULT_REPLY_TIMEOUT,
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
    if full {
        transport.write_mem(DDR_BOOT_FOTA_DST, &DDR_FOTA_FULL.to_le_bytes())?;
        transport.write_mem(DDR_BOOT_OPTS, &options.boot_opts.to_le_bytes())?;
        transport.write_mem(DDR_BOOT_MAGIC, &BOOT_MAGIC_FULL_FOTA.to_le_bytes())?;
    } else {
        transport.write_mem(DDR_BOOT_FOTA_DST, &DDR_FOTA_HEADER.to_le_bytes())?;
        transport.write_mem(DDR_BOOT_OPTS, &options.boot_opts.to_le_bytes())?;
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
        // 读会返回错位数据造成假阳性。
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
        let ok = magic == BOOT_MAGIC_FULL_FOTA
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
                if !options.skip_reset_gpio {
                    transport.write_mem(REG_GPIO_RESET, &[0])?;
                }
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
                if !options.skip_reset_gpio {
                    transport.write_mem(REG_GPIO_RESET, &[0])?;
                }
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

    // CRC covers the 28-byte request record followed by the chunk bytes
    // (original: crc32(0, record) then crc32(prev, chunk)).
    let mut crc = crc32(0, &req.to_bytes());
    crc = crc32(crc, chunk);

    transport.write_mem(req.dst, chunk)?;
    let reply = MailboxData {
        state: 2,
        chunk_size: req.chunk_size,
        cmd: req.cmd,
        offset: req.offset,
        dst: req.dst,
        nbytes: n,
        crc,
    };
    transport.write_mem(MAILBOX_DATA, &reply.to_bytes())?;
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
        MailboxData, MAILBOX_ALIVE_MAGIC, MAILBOX_CTRL, MAILBOX_DATA, REG_CHIP_ID, REG_GPIO_RESET,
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
}
