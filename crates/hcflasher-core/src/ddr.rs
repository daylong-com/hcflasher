//! `ddrinfo` register-script interpreter (device DDR bring-up).
//!
//! Recovered from `FUN_0041a200` (`TransUSB`/`TransUART` shared vtable
//! slot +0x08). The script is a flat little-endian u32 stream:
//!
//! ```text
//! [0xCC10B0DE, 0, 0, 0]                    header
//! [cmd, addr, val, val2]                   entry, 16 bytes, repeated
//! ...
//! [0xADDECC10]                             terminator (success)
//! ```
//!
//! Addresses whose high 16 bits are `0..4` are relative to the four
//! register banks (0xb8800000, 0xb8801000, 0xb883e000, 0xb8801800).
//! Writing a 32-bit value to the DDR-size register (0xb8801000) via
//! [`Opcode::Write32`] yields the device DDR size:
//! `size = (0x10 << (value & 7)) << 0x14`.

use crate::protocol::{REG_BANK2, REG_BANK3, REG_CHIP_ID, REG_DDR_CTRL, DDRINFO_END};
use crate::transport::Transport;

/// Errors raised while executing a DDR script.
#[derive(Debug, thiserror::Error)]
pub enum DdrError {
    /// Transport-level failure.
    #[error("transport error: {0}")]
    Transport(#[from] crate::transport::TransportError),
    /// The script ran past its end without a terminator word.
    #[error("ddrinfo script missing terminator")]
    MissingTerminator,
    /// The script block did not start with the magic header.
    #[error("ddrinfo script header not found")]
    NoHeader,
    /// 寄存器轮询在时限内未达到期望值(原版无超时;这里必须有界,否则
    /// USB 读一直成功时 flash_fota 永不返回 —— active 永久占用、UI 永久
    /// busy,唯一出路是重启应用,审查发现 M5)。
    #[error("register poll timeout at {0:#010x}")]
    PollTimeout(u32),
}

/// 单个轮询条目的时限(真实 DDR 训练在毫秒级;60s 已含裕量)。
const POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// One decoded script entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opcode {
    /// `0x00000001` — reserved placeholder, no I/O.
    Nop,
    /// `0x00000008` — write one byte (`val` low byte).
    Write8(u32, u8),
    /// `0x00000016` — write one 16-bit word.
    Write16(u32, u16),
    /// `0x00000032` — write one 32-bit word.
    Write32(u32, u32),
    /// `0x00000132` — read-modify-write with mask.
    WriteMasked(u32, u32, u32),
    /// `0x00000232` — write, then poll until the read-back equals the value.
    WritePoll(u32, u32),
    /// `0x00320000` — read and discard.
    ReadDiscard(u32),
    /// `0x01320000` — poll until `(read & mask) == want`.
    PollBitsSet(u32, u32, u32),
    /// `0x02320000` — poll until `(read & mask) != want`.
    PollBitsClear(u32, u32, u32),
    /// `0x00000432` — `read += val << shift`, write back.
    AddShifted(u32, u32, u32),
    /// `0x00000332` — `read -= val << shift`, write back.
    SubShifted(u32, u32, u32),
    /// `0xAABBCCDD` — padding entry, skipped by the original interpreter.
    Skip,
    /// `0xADDECC10` — script terminator.
    End,
}

/// Register bank bases used when an address is marked "relative".
const BANKS: [u32; 4] = [REG_CHIP_ID, REG_DDR_CTRL, REG_BANK2, REG_BANK3];

/// Decode one 4-word entry. `words` is `[cmd, addr, val, val2]`.
#[must_use]
pub fn decode_entry(words: [u32; 4]) -> Opcode {
    let [cmd, addr, val, val2] = words;
    match cmd {
        1 => Opcode::Nop,
        8 => Opcode::Write8(addr, val as u8),
        0x16 => Opcode::Write16(addr, val as u16),
        0x32 => Opcode::Write32(addr, val),
        0x132 => Opcode::WriteMasked(addr, val, val2),
        0x232 => Opcode::WritePoll(addr, val),
        0x320_000 => Opcode::ReadDiscard(addr),
        0x1_320_000 => Opcode::PollBitsSet(addr, val, val2),
        0x2_320_000 => Opcode::PollBitsClear(addr, val, val2),
        0x432 => Opcode::AddShifted(addr, val, val2),
        0x332 => Opcode::SubShifted(addr, val, val2),
        crate::protocol::DDRINFO_SKIP => Opcode::Skip,
        DDRINFO_END => Opcode::End,
        _ => Opcode::Skip,
    }
}

/// Resolve a bank-relative address: entries with high 16 bits `< 4` select
/// one of the four register banks for their low 16 bits.
#[must_use]
fn resolve_addr(addr: u32) -> u32 {
    let bank = (addr >> 16) as usize;
    if bank < BANKS.len() {
        (addr & 0xFFFF) | BANKS[bank]
    } else {
        addr
    }
}

/// Execute a whole script over `transport`, returning the device DDR size
/// derived from any 32-bit write to the DDR-size register (0 when the
/// script never wrote it).
///
/// Polling opcodes spin on the transport until satisfied; the original has
/// no timeout, so callers wanting bounded runs should wrap the transport.
///
/// # Errors
/// - [`DdrError::NoHeader`] if the first four words are not the magic header.
/// - [`DdrError::MissingTerminator`] if the words end without [`Opcode::End`].
/// - [`DdrError::Transport`] on any transport failure.
pub fn run_script(transport: &mut dyn Transport, script: &[u32]) -> Result<u32, DdrError> {
    if script.len() < 4
        || script[0] != crate::protocol::DDRINFO_MAGIC
        || script[1] != 0
        || script[2] != 0
        || script[3] != 0
    {
        return Err(DdrError::NoHeader);
    }
    let mut ddr_size: u32 = 0;
    let mut i = 4;
    loop {
        if i >= script.len() {
            return Err(DdrError::MissingTerminator);
        }
        // The terminator word appears in the cmd position; a trailing lone
        // terminator (without entry padding) is still a complete script.
        if script[i] == crate::protocol::DDRINFO_END {
            return Ok(ddr_size);
        }
        if i + 4 > script.len() {
            return Err(DdrError::MissingTerminator);
        }
        let mut words = [script[i], script[i + 1], script[i + 2], script[i + 3]];
        words[1] = resolve_addr(words[1]);
        i += 4;
        match decode_entry(words) {
            Opcode::End => return Ok(ddr_size),
            Opcode::Nop | Opcode::Skip => {}
            Opcode::Write8(addr, v) => transport.write_mem(addr, &[v])?,
            Opcode::Write16(addr, v) => transport.write_mem(addr, &v.to_le_bytes())?,
            Opcode::Write32(addr, v) => {
                transport.write_mem(addr, &v.to_le_bytes())?;
                if addr == REG_DDR_CTRL {
                    ddr_size = (0x10u32 << (v & 7)) << 0x14;
                }
            }
            Opcode::WriteMasked(addr, val, mask) => {
                let mut cur = [0u8; 4];
                transport.read_mem(addr, &mut cur)?;
                let cur = u32::from_le_bytes(cur);
                let next = (cur & !mask) | (val & mask);
                transport.write_mem(addr, &next.to_le_bytes())?;
            }
            Opcode::WritePoll(addr, val) => {
                transport.write_mem(addr, &val.to_le_bytes())?;
                let mut cur = [0u8; 4];
                let deadline = std::time::Instant::now() + POLL_TIMEOUT;
                loop {
                    transport.read_mem(addr, &mut cur)?;
                    if u32::from_le_bytes(cur) == val {
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(DdrError::PollTimeout(addr));
                    }
                }
            }
            Opcode::ReadDiscard(addr) => {
                let mut buf = [0u8; 4];
                transport.read_mem(addr, &mut buf)?;
            }
            Opcode::PollBitsSet(addr, want, mask) => {
                let mut cur = [0u8; 4];
                let deadline = std::time::Instant::now() + POLL_TIMEOUT;
                loop {
                    transport.read_mem(addr, &mut cur)?;
                    if u32::from_le_bytes(cur) & mask == want {
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(DdrError::PollTimeout(addr));
                    }
                }
            }
            Opcode::PollBitsClear(addr, want, mask) => {
                let mut cur = [0u8; 4];
                let deadline = std::time::Instant::now() + POLL_TIMEOUT;
                loop {
                    transport.read_mem(addr, &mut cur)?;
                    if u32::from_le_bytes(cur) & mask != want {
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(DdrError::PollTimeout(addr));
                    }
                }
            }
            Opcode::AddShifted(addr, val, shift) => {
                let mut cur = [0u8; 4];
                transport.read_mem(addr, &mut cur)?;
                let cur = u32::from_le_bytes(cur);
                let next = cur.wrapping_add(val << (shift & 0x1F));
                transport.write_mem(addr, &next.to_le_bytes())?;
            }
            Opcode::SubShifted(addr, val, shift) => {
                let mut cur = [0u8; 4];
                transport.read_mem(addr, &mut cur)?;
                let cur = u32::from_le_bytes(cur);
                let next = cur.wrapping_sub(val << (shift & 0x1F));
                transport.write_mem(addr, &next.to_le_bytes())?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_entry, resolve_addr, run_script, DdrError, Opcode};
    use crate::protocol::{DDRINFO_END, DDRINFO_MAGIC};
    use crate::transport::{MockTransport, Transport, TransportError};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    fn script(entries: &[[u32; 4]]) -> Vec<u32> {
        let mut v = vec![DDRINFO_MAGIC, 0, 0, 0];
        for e in entries {
            v.extend_from_slice(e);
        }
        v.push(DDRINFO_END);
        v
    }

    /// Test transport whose reads come from a caller-maintained map, so
    /// polling opcodes can observe writes. (`Arc<Mutex>` keeps the type
    /// `Send`, matching the `Transport: Send` supertrait.)
    struct MapTransport {
        mem: Arc<Mutex<HashMap<u32, u32>>>,
        fail_reads: bool,
    }

    impl Transport for MapTransport {
        fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError> {
            if self.fail_reads {
                return Err(TransportError::Usb("forced".into()));
            }
            let val = self.mem.lock().expect("lock").get(&addr).copied().unwrap_or(0);
            for (i, b) in buf.iter_mut().enumerate().take(4) {
                *b = (val >> (i * 8)) as u8;
            }
            // Extra bytes read as zero.
            for b in buf.iter_mut().skip(4) {
                *b = 0;
            }
            Ok(())
        }

        fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError> {
            assert!(data.len() <= 4, "test transport is word-granular");
            let mut val = [0u8; 4];
            val[..data.len()].copy_from_slice(data);
            let v = u32::from_le_bytes(val);
            self.mem.lock().expect("lock").insert(addr, v);
            Ok(())
        }

        fn exec(&mut self, _entry: u32) -> Result<(), TransportError> {
            Ok(())
        }
    }

    #[test]
    fn decodes_all_opcodes() {
        assert_eq!(decode_entry([1, 0, 0, 0]), Opcode::Nop);
        assert_eq!(decode_entry([8, 0x1234, 0xAB, 0]), Opcode::Write8(0x1234, 0xAB));
        assert_eq!(decode_entry([0x16, 0x1234, 0xABCD, 0]), Opcode::Write16(0x1234, 0xABCD));
        assert_eq!(decode_entry([0x32, 0x1234, 5, 0]), Opcode::Write32(0x1234, 5));
        assert_eq!(
            decode_entry([0x132, 0x1234, 0xF0F0, 0x0FF0]),
            Opcode::WriteMasked(0x1234, 0xF0F0, 0x0FF0)
        );
        assert_eq!(decode_entry([0x232, 0x1234, 7, 0]), Opcode::WritePoll(0x1234, 7));
        assert_eq!(decode_entry([0x320_000, 0x1234, 0, 0]), Opcode::ReadDiscard(0x1234));
        assert_eq!(
            decode_entry([0x1_320_000, 0x1234, 3, 4]),
            Opcode::PollBitsSet(0x1234, 3, 4)
        );
        assert_eq!(
            decode_entry([0x2_320_000, 0x1234, 3, 4]),
            Opcode::PollBitsClear(0x1234, 3, 4)
        );
        assert_eq!(decode_entry([0x432, 0x1234, 2, 4]), Opcode::AddShifted(0x1234, 2, 4));
        assert_eq!(decode_entry([0x332, 0x1234, 2, 4]), Opcode::SubShifted(0x1234, 2, 4));
        assert_eq!(decode_entry([0xAABB_CCDD, 0, 0, 0]), Opcode::Skip);
        assert_eq!(decode_entry([DDRINFO_END, 0, 0, 0]), Opcode::End);
        assert_eq!(decode_entry([0x9999, 0, 0, 0]), Opcode::Skip);
    }

    #[test]
    fn bank_resolution() {
        assert_eq!(resolve_addr(0x0001_1234), 0xB880_1234);
        assert_eq!(resolve_addr(0x0002_00F0), 0xB883_E0F0);
        assert_eq!(resolve_addr(0xA000_1000), 0xA000_1000);
    }

    #[test]
    fn writes_apply_and_ddr_size_derived() {
        let mem = Arc::new(Mutex::new(HashMap::new()));
        let mut t = MapTransport { mem: Arc::clone(&mem), fail_reads: false };
        let s = script(&[
            [0x32, 0x0001_0000, 0x02, 0], // write ddr-size reg: (0x10<<2)<<0x14 = 64 MiB
            [8, 0x0000_0010, 0x5A, 0],    // byte write to bank0+0x10
            [1, 0, 0, 0],                 // nop
        ]);
        let size = run_script(&mut t, &s).expect("script runs");
        assert_eq!(size, 0x0400_0000);
        assert_eq!(mem.lock().expect("lock")[&0xB880_0010], 0x5A);
    }

    #[test]
    fn masked_write_merges() {
        let mem = Arc::new(Mutex::new(HashMap::new()));
        mem.lock().expect("lock").insert(0xB880_0200, 0xFFFF_00FF);
        let mut t = MapTransport { mem: Arc::clone(&mem), fail_reads: false };
        let s = script(&[[0x132, 0x0000_0200, 0x0000_5A00, 0x0000_FF00]]);
        run_script(&mut t, &s).expect("script runs");
        // (cur & !mask) | (val & mask) = 0xFFFF00FF & !0xFF00 | 0x5A00
        assert_eq!(mem.lock().expect("lock")[&0xB880_0200], 0xFFFF_5AFF);
    }

    #[test]
    fn write_poll_waits_for_readback() {
        let mem = Arc::new(Mutex::new(HashMap::new()));
        let mut t = MapTransport { mem: Arc::clone(&mem), fail_reads: false };
        let s = script(&[[0x232, 0x0000_0300, 7, 0]]);
        run_script(&mut t, &s).expect("poll completes once written");
        assert_eq!(mem.lock().expect("lock")[&0xB880_0300], 7);
    }

    #[test]
    fn poll_bits_set_blocks_until_condition() {
        let mem = Arc::new(Mutex::new(HashMap::new()));
        mem.lock().expect("lock").insert(0xB880_0400, 0);
        let mut t = MapTransport { mem: Arc::clone(&mem), fail_reads: false };
        // Write 0b1010 then poll until (read & 0b1110) == 0b1010 — satisfied
        // immediately by the just-written value.
        let s = script(&[
            [0x32, 0x0000_0400, 0b1010, 0],
            [0x1_320_000, 0x0000_0400, 0b1010, 0b1110],
        ]);
        run_script(&mut t, &s).expect("poll satisfied");
    }

    #[test]
    fn missing_terminator_rejected() {
        let mut t = MockTransport::new();
        let mut v = vec![DDRINFO_MAGIC, 0, 0, 0, 0x32, 0, 0, 0];
        v.pop();
        v.pop(); // truncate mid-entry
        assert!(matches!(
            run_script(&mut t, &v),
            Err(DdrError::MissingTerminator)
        ));
    }

    #[test]
    fn no_header_rejected() {
        let mut t = MockTransport::new();
        assert!(matches!(run_script(&mut t, &[0, 0, 0, 0, DDRINFO_END]), Err(DdrError::NoHeader)));
    }
}
