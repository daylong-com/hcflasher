//! On-disk firmware (FOTA) image handling.
//!
//! HCProgrammer treats the firmware as an opaque blob: before download it
//! recomputes the file CRC into word 0 (`HCFOTA CRC Updated: old->new` in
//! the logs), and the device-side updater locates its own structures. The
//! only host-side parse needed is finding the `ddrinfo` register script
//! used for [`crate::ddr`] init, which HCProgrammer locates by scanning for
//! [`crate::protocol::DDRINFO_MAGIC`].

use crate::crc32::crc32;
use crate::protocol::{DDRINFO_END, DDRINFO_MAGIC};

/// A firmware image loaded into host memory.
#[derive(Debug, Clone)]
pub struct FirmwareImage {
    data: Vec<u8>,
}

/// Parsed `hcfota_header` fields (diagnostics).
#[derive(Debug, Clone)]
pub struct HeaderInfo {
    /// Word 0 as stored (the CRC fix-up recomputes it).
    pub crc: u32,
    pub compress_type: u8,
    pub ignore_version_check: u8,
    pub ignore_version_update: u8,
    /// Raw version word; display as `(v>>16&ff).(v>>8&ff).(v&ff)` —
    /// 0x00010000 → v1.0.0, matching the original's log.
    pub version: u32,
    /// Product/board name (16 bytes at +0x10, NUL-trimmed).
    pub board: String,
    pub payload_size: u32,
}

/// Format a raw version word the way the device-side updater prints it.
#[must_use]
pub fn format_version(v: u32) -> String {
    format!("v{}.{}.{}", (v >> 16) & 0xff, (v >> 8) & 0xff, v & 0xff)
}

/// Errors produced when preparing a firmware image.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FirmwareError {
    /// The file is too small to even hold the 0x40-byte header.
    #[error("firmware too small: {0} bytes, need at least {1}")]
    TooSmall(usize, usize),
}

/// Size of the fixed firmware header whose word 0 carries the CRC.
pub const HEADER_LEN: usize = crate::protocol::FOTA_HEADER_LEN;

impl FirmwareImage {
    /// Wrap raw file bytes without validating.
    #[must_use]
    pub fn new(data: Vec<u8>) -> Self {
        Self { data }
    }

    /// Number of bytes in the image.
    #[must_use]
    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// The whole image, header included.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Recompute word 0 as the CRC-32 of the entire file with word 0
    /// **zeroed first**.
    ///
    /// HCProgrammer zeroes the CRC field, computes over the whole buffer,
    /// then stores the result (`FUN_00417600`: save old, `*puVar4 = 0`,
    /// crc32, store). The device-side `hcfota_check` mirrors this by
    /// zeroing `header->crc` before computing — a stale value inside the
    /// input would make the check fail on the device.
    pub fn fix_crc(&mut self) -> u32 {
        if self.data.len() < 4 {
            return 0;
        }
        self.data[0..4].copy_from_slice(&0u32.to_le_bytes());
        let crc = crc32(0, &self.data);
        self.data[0..4].copy_from_slice(&crc.to_le_bytes());
        crc
    }

    /// The current word-0 value without recomputing.
    #[must_use]
    pub fn stored_crc(&self) -> Option<u32> {
        if self.data.len() < 4 {
            return None;
        }
        let b: [u8; 4] = self.data[0..4].try_into().expect("len checked");
        Some(u32::from_le_bytes(b))
    }

    /// The 0x40-byte header, pre-loaded into DDR in the small-DDR path.
    pub fn header(&self) -> Result<&[u8], FirmwareError> {
        if self.data.len() < HEADER_LEN {
            return Err(FirmwareError::TooSmall(self.data.len(), HEADER_LEN));
        }
        Ok(&self.data[..HEADER_LEN])
    }

    /// Byte offset of the first `ddrinfo` script inside the image, if any.
    ///
    /// The script block starts with the four words
    /// `[DDRINFO_MAGIC, 0, 0, 0]`. HCProgrammer receives a start offset
    /// from its (much larger) container parser but then re-scans for the
    /// magic anyway, so scanning the whole image is behaviour-equivalent
    /// and tolerant of container variants.
    #[must_use]
    pub fn ddrinfo_offset(&self) -> Option<usize> {
        find_ddrinfo(&self.data)
    }

    /// Borrow the `ddrinfo` script words (from the magic to the terminator,
    /// inclusive), or `None`.
    #[must_use]
    pub fn ddrinfo_script(&self) -> Option<Vec<u32>> {
        let off = self.ddrinfo_offset()?;
        let mut words = bytes_to_u32s(&self.data[off..]);
        // End at the terminator word if present.
        for (i, &x) in words.iter().enumerate() {
            if x == DDRINFO_END {
                words.truncate(i + 1);
                break;
            }
        }
        Some(words)
    }

    /// `hcfota_header` 字段(设备端 DWARF 权威布局,packed,64 字节):
    /// +0 crc / +4 reserved1 / +5 compress_type / +6 ignore_version_check /
    /// +7 ignore_version_update / +8 version / +12 uncompressed_length /
    /// +16 board[16] / +32 payload_size
    #[must_use]
    pub fn header_fields(&self) -> Option<HeaderInfo> {
        if self.data.len() < 0x40 {
            return None;
        }
        let w = |off: usize| u32::from_le_bytes(self.data[off..off + 4].try_into().expect("len checked"));
        let b = |off: usize| self.data[off];
        Some(HeaderInfo {
            crc: w(0),
            compress_type: b(5),
            ignore_version_check: b(6),
            ignore_version_update: b(7),
            version: w(8),
            board: String::from_utf8_lossy(&self.data[16..32])
                .trim_end_matches('\0')
                .trim_end()
                .to_string(),
            payload_size: w(32),
        })
    }

    /// 下载前修正设备侧约定:`uncompressed_length`(+12)在原始文件里等于
    /// 整个文件大小(含 0x40 头),而设备端 `hcfota_check` 以它为 payload
    /// 长度从 0x40 处读取 —— 不修正会多读 0x40 字节导致设备 CRC 校验
    /// 必然失败。修正后再按"清零 word0 → crc32(全文件) → 回写"的
    /// 原版口径计算 CRC。
    pub fn prepare_for_device(&mut self) -> u32 {
        if self.data.len() >= 0x40 {
            let payload_len = (self.data.len() - 0x40) as u32;
            self.data[12..16].copy_from_slice(&payload_len.to_le_bytes());
        }
        self.fix_crc()
    }

    /// Whether word 4 marks a sectioned container (`0x5A5AA5A5`).
    #[must_use]
    pub fn is_container(&self) -> bool {
        if self.data.len() < 5 * 4 {
            return false;
        }
        let b: [u8; 4] = self.data[16..20].try_into().expect("len checked");
        u32::from_le_bytes(b) == crate::protocol::FOTA_CONTAINER_MAGIC
    }

    /// Parse the tool-side partition table (real `HCFOTA.bin` layout):
    /// partition count at 0x14 (byte offset 0x44?), records from 0x18
    /// (byte 0x60), 32 bytes each `{flags|index, offset, size, addr, type,
    /// ...}`. Returns `(offset, size, type)` per record.
    #[must_use]
    pub fn partition_table(&self) -> Vec<(u32, u32, u32)> {
        let mut out = Vec::new();
        if self.data.len() < 0x60 + 32 {
            return out;
        }
        let count = u32::from_le_bytes(
            self.data[0x44..0x48].try_into().expect("len checked"),
        ) as usize;
        for i in 0..count.min(64) {
            let base = 0x60 + i * 32;
            if base + 32 > self.data.len() {
                break;
            }
            let rec = &self.data[base..base + 32];
            let offset = u32::from_le_bytes(rec[4..8].try_into().expect("32 bytes"));
            let size = u32::from_le_bytes(rec[8..12].try_into().expect("32 bytes"));
            let ty = u32::from_le_bytes(rec[16..20].try_into().expect("32 bytes"));
            out.push((offset, size, ty));
        }
        out
    }

    /// Extract the firmware-embedded updater partition (type marker 3,
    /// observed as partition [1] of the real HCFOTA.bin). The original
    /// prefers this over the built-in images ("No updater found in
    /// firmware!" is the error when it is absent).
    #[must_use]
    pub fn embedded_updater(&self) -> Option<Vec<u8>> {
        for (offset, size, ty) in self.partition_table() {
            if ty == 3
                && offset != 0
                && size != 0
                && (offset as usize) + (size as usize) <= self.data.len()
            {
                return Some(
                    self.data[offset as usize..(offset + size) as usize].to_vec(),
                );
            }
        }
        None
    }
}

/// Locate `[DDRINFO_MAGIC, 0, 0, 0]` as a word-aligned sequence.
fn find_ddrinfo(data: &[u8]) -> Option<usize> {
    if data.len() < 16 {
        return None;
    }
    let n = data.len() / 4;
    let words = bytes_to_u32s(&data[..n * 4]);
    for (i, w) in words.windows(4).enumerate() {
        if w[0] == DDRINFO_MAGIC && w[1] == 0 && w[2] == 0 && w[3] == 0 {
            return Some(i * 4);
        }
    }
    None
}

/// Decode a little-endian u32 word sequence, dropping any trailing
/// incomplete word.
fn bytes_to_u32s(b: &[u8]) -> Vec<u32> {
    b.chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().expect("chunks_exact(4)")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{FirmwareError, FirmwareImage};
    use crate::crc32::crc32;
    use crate::protocol::DDRINFO_MAGIC;

    fn sample() -> Vec<u8> {
        let mut v = vec![0u8; 0x100];
        // word 0 = bogus crc, word 4 = container magic
        v[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        v[16..20].copy_from_slice(&crate::protocol::FOTA_CONTAINER_MAGIC.to_le_bytes());
        // ddrinfo block at word 0x20
        let off = 0x80;
        v[off..off + 4].copy_from_slice(&DDRINFO_MAGIC.to_le_bytes());
        v
    }

    #[test]
    fn fix_crc_matches_full_file_crc() {
        let mut fw = FirmwareImage::new(sample());
        // Mirrors the original: zero word 0, CRC over the whole buffer,
        // store. The device zeroes header->crc the same way before checking.
        let mut normalized = fw.as_bytes().to_vec();
        normalized[0..4].copy_from_slice(&0u32.to_le_bytes());
        let expected = crc32(0, &normalized);
        let crc = fw.fix_crc();
        assert_eq!(crc, expected);
        assert_eq!(fw.stored_crc(), Some(crc));
    }

    #[test]
    fn container_magic_detected() {
        assert!(FirmwareImage::new(sample()).is_container());
    }

    #[test]
    fn ddrinfo_located_word_aligned() {
        let fw = FirmwareImage::new(sample());
        assert_eq!(fw.ddrinfo_offset(), Some(0x80));
        let script = fw.ddrinfo_script().expect("script present");
        assert_eq!(script[0], DDRINFO_MAGIC);
    }

    #[test]
    fn header_too_small() {
        let fw = FirmwareImage::new(vec![0u8; 8]);
        assert_eq!(fw.header(), Err(FirmwareError::TooSmall(8, 0x40)));
    }

    #[test]
    fn tool_container_partition_table_and_embedded_updater() {
        // Mirrors the real HCFOTA.bin layout: count at 0x44, 32-byte
        // records from 0x60, type 3 marks the embedded updater.
        let mut v = vec![0u8; 0x100];
        v[0x44..0x48].copy_from_slice(&2u32.to_le_bytes()); // 2 partitions
        let mut rec0 = [0u8; 32];
        rec0[4..8].copy_from_slice(&0u32.to_le_bytes()); // offset
        rec0[8..12].copy_from_slice(&0x60u32.to_le_bytes()); // size
        rec0[16..20].copy_from_slice(&2u32.to_le_bytes()); // type meta
        let mut rec1 = [0u8; 32];
        rec1[4..8].copy_from_slice(&0x60u32.to_le_bytes()); // offset
        rec1[8..12].copy_from_slice(&0x805a8u32.to_le_bytes()); // size
        rec1[16..20].copy_from_slice(&3u32.to_le_bytes()); // type updater
        v[0x60..0x80].copy_from_slice(&rec0);
        v[0x80..0xa0].copy_from_slice(&rec1);
        v.resize(0x60 + 0x805a8, 0); // updater bytes end at file end

        let fw = FirmwareImage::new(v);
        let table = fw.partition_table();
        assert_eq!(table.len(), 2);
        assert_eq!(table[1], (0x60, 0x805a8, 3));
        let updater = fw.embedded_updater().expect("updater extracted");
        assert_eq!(updater.len(), 0x805a8);
    }

    #[test]
    fn embedded_updater_absent_without_type3() {
        let mut v = vec![0u8; 0x100];
        v[0x44..0x48].copy_from_slice(&1u32.to_le_bytes());
        let mut rec0 = [0u8; 32];
        rec0[4..8].copy_from_slice(&0u32.to_le_bytes());
        rec0[8..12].copy_from_slice(&0x60u32.to_le_bytes());
        rec0[16..20].copy_from_slice(&2u32.to_le_bytes());
        v[0x60..0x80].copy_from_slice(&rec0);
        assert!(FirmwareImage::new(v).embedded_updater().is_none());
    }
}
