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
    MAILBOX_CTRL, MAILBOX_DATA, REG_CHIP_ID, REG_GPIO_RESET,
};
use crate::transport::{Transport, TransportError};
use crate::updater::builtin_updater;

/// Window size read from the data mailbox (matches the original 0x100 read).
const MAILBOX_DATA_WINDOW: usize = 0x100;
/// Window size read from the control mailbox.
const MAILBOX_CTRL_WINDOW: usize = 0x10;
/// Default alive-handshake timeout (original: 40 × 250 ms).
const DEFAULT_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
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
    /// Read-back of the latch register after writing 0xA5 (0xA5=普通存储,
    /// 0x5A=WinUSB 模式回显;两者都继续,仅诊断意义)。
    SessionLatchEcho { echo: u8 },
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
    /// The transport was already latched (0xA5 written) when captured by
    /// the watcher — the original writes it exactly once per session.
    pub session_already_latched: bool,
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
            latch_timeout: DEFAULT_LATCH_TIMEOUT,
            session_already_latched: false,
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
    // 0. 锁存烧录会话:单字节 0xA5 → 0xB8818A02(原版状态机
    // FUN_00420860 在新会话建立时写入,且每个会话只写一次;成功后写
    // 0x00 释放同一寄存器)。没有这一步,目标会在枚举窗口超时后引导
    // 应用固件,EXEC 无效。watcher 捕获时已写过的会话不重复写。
    // 0xA5 锁存(原版 FUN_00420860 新建记录时写入)。随后读回 1 字节:
    // 原版在 == 0x5A 时复制 WinUSB 模式字段,否则仅记录 "Connected" 并
    // 照常继续(0x4204C1 的 else 分支)—— 读回值不是门禁,仅作诊断。
    if !options.session_already_latched {
        transport.write_mem(REG_GPIO_RESET, &[0xA5])?;
    }
    {
        let mut echo = [0u8; 1];
        transport.read_mem(REG_GPIO_RESET, &mut echo)?;
        on_event(FlashEvent::SessionLatchEcho { echo: echo[0] });
        on_event(FlashEvent::SessionLatched);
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
    // 原版默认源 = 固件内嵌 updater(解析器提取,无日志路径;+0x2C2C),
    // 与固件配套。无内嵌分区时回退内置镜像。
    let updater_owned = firmware.embedded_updater();
    let updater: &[u8] = match &updater_owned {
        Some(v) => v,
        None => builtin_updater(chip),
    };
    transport.write_mem(DDR_UPDATER_ADDR, updater)?;
    on_event(FlashEvent::UpdaterWritten { bytes: updater.len() });
    on_event(FlashEvent::FotaMode { full });

    // 4b. Download FOTA (the original's vtable +0x20 / `FUN_0041b560`):
    // when the device DDR holds the whole image, stream it to 0xA0400000.
    // In header-only mode the updater pulls the payload through the
    // mailbox during the wait phase instead.
    if full {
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

    // 5. run the updater and wait for the alive handshake
    transport.exec(DDR_UPDATER_ADDR)?;
    let deadline = Instant::now() + options.alive_timeout;
    let alive = loop {
        let mut b = [0u8; 4];
        transport.read_mem(MAILBOX_ALIVE_ADDR, &mut b)?;
        if u32::from_le_bytes(b) == MAILBOX_ALIVE_MAGIC {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        thread::sleep(ALIVE_POLL);
    };
    if !alive {
        return Err(FlashError::AliveTimeout);
    }
    on_event(FlashEvent::UpdaterAlive);

    // 6. mailbox streaming loop
    send_ctrl(transport, MAILBOX_CMD_START)?;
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
        if percent >= 99 {
            // Finish and verify.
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
