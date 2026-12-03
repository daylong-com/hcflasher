//! Address map, mailbox layouts and constants of the HCProgrammer flow.
//!
//! All names follow the decompiled HCProgrammer.exe. Device DDR lives at
//! `0xa000_0000`, register space at `0xb880_0000`, and the updater↔host
//! mailbox sits at `0x8000_0000`.

/// USB bulk command header magic: host→device "read memory".
pub const CMD_READ_MAGIC: u32 = 0x1992_B0B1;
/// USB bulk command header magic: host→device "write memory".
pub const CMD_WRITE_MAGIC: u32 = 0x1991_A0A1;
/// USB bulk command header magic: host→device "execute at address".
pub const CMD_EXEC_MAGIC: u32 = 0x1993_C0C1;

/// Largest payload the device accepts per read transaction.
pub const USB_READ_CHUNK: usize = 0x200;
/// Largest payload the device accepts per write transaction.
pub const USB_WRITE_CHUNK: usize = 0x400;

/// Read command header length.
pub const USB_CMD_HEADER_LEN: usize = 16;

/// Register bank 0: chip identity base.
pub const REG_CHIP_ID: u32 = 0xB880_0000;
/// Register bank 1: DDR controller; the DDR-size register.
pub const REG_DDR_CTRL: u32 = 0xB880_1000;
/// Register bank 2.
pub const REG_BANK2: u32 = 0xB883_E000;
/// Register bank 3.
pub const REG_BANK3: u32 = 0xB880_1800;
/// GPIO register written with `0` after a successful upgrade (reset/release).
pub const REG_GPIO_RESET: u32 = 0xB881_8A02;
/// 烧录会话标记寄存器(半字,与 [`REG_GPIO_RESET`] 同一 32 位 GPIO 组的
/// 低 16 位;字节通道相互独立)。
///
/// 设备端 updater 的 `sys_hcprogrammer_check`(ELF 0x8000dbf4)读
/// 半字 @0xB8818A00 并要求 == `SESSION_MAGIC_PROGRAMMER`(0x1995),
/// 否则直接返回、不进入升级会话(EXEC 后所有读挂起)。原版流程中该
/// 标记由 ROM 监视器在建立烧录会话时写入;BOOT+RESET 强制进入的
/// USB 模式 ROM 并不写它 —— host 在 EXEC 前补写(先读后写,已存在
/// 则跳过)。
pub const REG_SESSION_MAGIC: u32 = 0xB881_8A00;
/// `sys_hcprogrammer_check` 要求的会话标记值。
pub const SESSION_MAGIC_PROGRAMMER: u16 = 0x1995;

/// 看门狗重载值寄存器(FINISH 成功后重配:HC15xx/HC16xx ← 0xFFF9_900C,
/// HC17xx-A ← 0xFFFF_FFF0;原版 vtable+0x54 `FUN_0041ce80`)。
pub const REG_WDT_LOAD: u32 = 0xB881_8500;
/// 看门狗控制寄存器(HC15xx/HC16xx ← 0x26,HC17xx-A ← 2)。
pub const REG_WDT_CTRL: u32 = 0xB881_8504;
/// 看门狗控制寄存器 2(仅 HC17xx-A 序列使用,← 0xC100)。
pub const REG_WDT_CTRL2: u32 = 0xB881_8508;
/// 看门狗锁寄存器(0x1ACCE551 解锁 / 0 重锁;仅 HC17xx-A 序列使用)。
pub const REG_WDT_LOCK: u32 = 0xB881_851C;

/// Updater load address and execution entry in device DDR.
pub const DDR_UPDATER_ADDR: u32 = 0xA000_1000;
/// Updater arguments block address in device DDR.
pub const DDR_UPDATER_ARGS: u32 = 0xA000_0200;
/// Boot parameter block start (magic word).
pub const DDR_BOOT_MAGIC: u32 = 0xA000_01EC;
/// Boot parameter: firmware size (u32).
pub const DDR_BOOT_FW_SIZE: u32 = 0xA000_01F0;
/// Boot parameter: FOTA destination address (u32).
pub const DDR_BOOT_FOTA_DST: u32 = 0xA000_01F4;
/// Boot parameter: boot options word (u32).
pub const DDR_BOOT_OPTS: u32 = 0xA000_01F8;
/// Boot parameter: host-side flag cleared before the updater runs (u32).
pub const DDR_BOOT_FLAG: u32 = 0xA000_01FC;
/// FOTA header pre-load address (small-DDR path).
pub const DDR_FOTA_HEADER: u32 = 0xA000_0F00;
/// Full-FOTA destination when device DDR is large enough.
pub const DDR_FOTA_FULL: u32 = 0xA040_0000;
/// Minimum device DDR required to ship the whole FOTA image at once.
pub const DDR_FULL_MARGIN: u32 = 0x400_000;

/// Boot options word used in USB connection mode (`TransUSB` member +0x10C).
pub const BOOT_OPTS_USB: u32 = 0xAAAA_5555;
/// Boot options word used in UART connection mode (`TransUART` member +0x10C).
pub const BOOT_OPTS_UART: u32 = 0xA5A5_5A5A;
/// Boot magic signalling "device DDR holds the whole FOTA image".
pub const BOOT_MAGIC_FULL_FOTA: u32 = 0xABCD_1234;

/// Mailbox control block (16 bytes at `0x8000_0000`): host commands.
pub const MAILBOX_CTRL: u32 = 0x8000_0000;
/// Mailbox data channel (0x100 window at `0x8000_0100`): chunk requests.
pub const MAILBOX_DATA: u32 = 0x8000_0100;
/// Updater→host "I am alive" magic read back from `0x8000_01FC`.
pub const MAILBOX_ALIVE_ADDR: u32 = 0x8000_01FC;
/// Value proving the on-device updater is running.
pub const MAILBOX_ALIVE_MAGIC: u32 = 0xEEEE_AAAA;

/// Mailbox control: begin the flashing session.
pub const MAILBOX_CMD_START: u32 = 0x1000;
/// Mailbox control: query progress (percent, reply in `offset`).
pub const MAILBOX_CMD_PROGRESS: u32 = 0x1001;
/// Mailbox control: finish and verify (reply in `offset`).
pub const MAILBOX_CMD_FINISH: u32 = 0x1002;

/// Size of the FOTA header pre-loaded into DDR in the small-DDR path.
pub const FOTA_HEADER_LEN: usize = 0x40;

/// Container magic at firmware word 4: sectioned image follows.
pub const FOTA_CONTAINER_MAGIC: u32 = 0x5A5A_A5A5;
/// `ddrinfo` register-script magic (first word of the script block).
pub const DDRINFO_MAGIC: u32 = 0xCC10_ADDE;
/// `ddrinfo` terminator word: script complete.
pub const DDRINFO_END: u32 = 0xADDE_CC10;
/// `ddrinfo` no-op entry word.
pub const DDRINFO_SKIP: u32 = 0xAABB_CCDD;

/// Device-side error codes reported by the finish command (word `+0x0C` of
/// the control reply, as `i32`).
pub mod result_code {
    /// Upgrade completed successfully.
    pub const OK: i32 = 0;
    /// Firmware header CRC mismatch on device.
    pub const ERR_HEADER_CRC: i32 = -0x10;
    /// Firmware payload CRC mismatch on device.
    pub const ERR_PAYLOAD_CRC: i32 = -0x0F;
    /// Product check failed on device.
    pub const ERR_PRODUCT_CHECK: i32 = -0x0E;
    /// Version check failed on device.
    pub const ERR_VERSION_CHECK: i32 = -0x0D;
    /// Device-side decompression failure.
    pub const ERR_DECOMPRESS: i32 = -0x0C;
    /// Generic device-side download failure.
    pub const ERR_DOWNLOAD: i32 = -0x0B;
    /// Generic device-side upgrade failure.
    pub const ERR_UPGRADE: i32 = -0x11;
}

/// Human-readable text for a device-side finish result code.
#[must_use]
pub fn describe_result(code: i32) -> &'static str {
    match code {
        result_code::OK => "success",
        result_code::ERR_HEADER_CRC => "header crc",
        result_code::ERR_PAYLOAD_CRC => "payload crc",
        result_code::ERR_PRODUCT_CHECK => "product check",
        result_code::ERR_VERSION_CHECK => "version check",
        result_code::ERR_DECOMPRESS => "decompress",
        result_code::ERR_DOWNLOAD => "download",
        result_code::ERR_UPGRADE => "upgrade",
        _ => "unknown error",
    }
}

/// Mailbox control request written to [`MAILBOX_CTRL`] (16 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxCtrl {
    /// Always 1 in the observed flow.
    pub kind: u32,
    /// One of the [`MAILBOX_CMD_*`] commands.
    pub cmd: u32,
    /// 1 = request issued; device sets 2 when the reply is ready.
    pub state: u32,
}

impl MailboxCtrl {
    /// Encode as the 16-byte wire record.
    #[must_use]
    pub fn to_bytes(self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&self.kind.to_le_bytes());
        b[4..8].copy_from_slice(&self.cmd.to_le_bytes());
        b[8..12].copy_from_slice(&self.state.to_le_bytes());
        b
    }
}

/// Mailbox data-channel record (first 28 bytes of the 0x100 window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxData {
    /// 2 = a request is pending; host writes 2 back on completion.
    pub state: u32,
    /// Requested chunk granularity (observed: 0x1000).
    pub chunk_size: u32,
    /// 1 = "send me firmware data".
    pub cmd: u32,
    /// Offset of the requested chunk within the FOTA image.
    pub offset: u32,
    /// Device DDR destination for the chunk.
    pub dst: u32,
    /// Number of bytes requested.
    pub nbytes: u32,
    /// Host fills in the CRC over `(28-byte record ‖ chunk)` on completion.
    pub crc: u32,
}

impl MailboxData {
    /// Record size on the wire (the CRC-bearing window HCProgrammer writes back).
    pub const WIRE_LEN: usize = 28;

    /// Parse from a 0x100-byte mailbox read. Later words are ignored.
    #[must_use]
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < Self::WIRE_LEN {
            return None;
        }
        let w = |i: usize| {
            let s = &b[i * 4..i * 4 + 4];
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        };
        Some(Self {
            state: w(0),
            chunk_size: w(1),
            cmd: w(2),
            offset: w(3),
            dst: w(4),
            nbytes: w(5),
            crc: w(6),
        })
    }

    /// Encode the 28-byte record the host writes back after serving a chunk.
    #[must_use]
    pub fn to_bytes(self) -> [u8; Self::WIRE_LEN] {
        let mut b = [0u8; Self::WIRE_LEN];
        b[0..4].copy_from_slice(&self.state.to_le_bytes());
        b[4..8].copy_from_slice(&self.chunk_size.to_le_bytes());
        b[8..12].copy_from_slice(&self.cmd.to_le_bytes());
        b[12..16].copy_from_slice(&self.offset.to_le_bytes());
        b[16..20].copy_from_slice(&self.dst.to_le_bytes());
        b[20..24].copy_from_slice(&self.nbytes.to_le_bytes());
        b[24..28].copy_from_slice(&self.crc.to_le_bytes());
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_roundtrip() {
        let c = MailboxCtrl { kind: 1, cmd: MAILBOX_CMD_PROGRESS, state: 1 };
        let b = c.to_bytes();
        assert_eq!(&b[0..4], &1u32.to_le_bytes());
        assert_eq!(&b[4..8], &0x1001u32.to_le_bytes());
        assert_eq!(&b[8..12], &1u32.to_le_bytes());
        // bytes 12..16 stay zero, matching the original 16-byte write.
        assert!(b[12..].iter().all(|&x| x == 0));
    }

    #[test]
    fn data_roundtrip() {
        let d = MailboxData {
            state: 2,
            chunk_size: 0x1000,
            cmd: 1,
            offset: 0x1234,
            dst: 0xA040_0000,
            nbytes: 0x1000,
            crc: 0xDEAD_BEEF,
        };
        let b = d.to_bytes();
        let back = MailboxData::from_bytes(&b).expect("28 bytes parse");
        assert_eq!(back, d);
    }

    #[test]
    fn data_parse_short_buffer() {
        assert!(MailboxData::from_bytes(&[0u8; 27]).is_none());
    }
}
