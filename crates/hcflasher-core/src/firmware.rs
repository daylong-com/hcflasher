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

/// payload 区起始文件偏移(64B hcfota_header + 1024B hcfota_payload_header
/// 条目表)。条目表的 `offset_in_payload` 相对此处 —— 文件偏移 =
/// [`PAYLOAD_BASE`] + offset_in_payload(docs/HC_FOTA_FORMAT_HANDOFF.md §4)。
pub const PAYLOAD_BASE: usize = 0x440;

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

    /// 可变访问整个镜像(host 侧镜像补丁用,如分区跳过补丁)。
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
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

    /// Whether the image is a partitioned FOTA container.
    ///
    /// 两种口径都认:
    /// - 权威 HCFOTA 结构(hcfota_header @0x00 + hcfota_payload_header
    ///   @0x40 且 `entry_number ∈ 1..=31`,docs/HC_FOTA_FORMAT_HANDOFF.md
    ///   §4)—— 真实产物 HCFOTA.bin 的 word4 是机型名(如 "trea…"),
    ///   不是魔数,只有这一口径能命中真实固件;
    /// - word4 == `0x5A5AA5A5`(MVP 时代的分区容器标记,保留兼容)。
    #[must_use]
    pub fn is_container(&self) -> bool {
        // 权威口径:payload_header 完整在文件内且条目数合法
        if self.data.len() >= 0x440 {
            let n = u32::from_le_bytes(self.data[0x44..0x48].try_into().expect("len checked"));
            if (1..=31).contains(&n) {
                return true;
            }
        }
        if self.data.len() < 5 * 4 {
            return false;
        }
        let b: [u8; 4] = self.data[16..20].try_into().expect("len checked");
        u32::from_le_bytes(b) == crate::protocol::FOTA_CONTAINER_MAGIC
    }

    /// 容器烧写分区清单:`(名字, 条目 length 字节)`。
    ///
    /// partinfo 名字表与条目按索引一一对应(names[i] ↔ entry[i]),只取
    /// `entry_type == 0`(normal,真实烧写分区);条目表为空或缺 partinfo
    /// 名字表时返回 `vec![]`。前端分区勾选列表的数据源。
    #[must_use]
    pub fn partitions(&self) -> Vec<(String, u32)> {
        let entries = self.payload_entries();
        if entries.is_empty() {
            return vec![];
        }
        let Some(names) = self.partinfo_names() else {
            return vec![];
        };
        entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.entry_type == 0)
            .filter_map(|(i, e)| {
                names
                    .get(i)
                    .filter(|n| !n.is_empty())
                    .map(|n| (n.clone(), e.length))
            })
            .collect()
    }

    /// 权威条目表解析(hcfota_payload_header @0x40,1024B):
    /// +0 crc +4 entry_number +0x20 起 31×32B 条目。
    /// 条目(upgrade 变体,packed 32B):{index, dev_index, dev_type,
    /// upgrade_enable, offset_in_payload, length, erase_length, entry_type,
    /// reserved1[3], offset_in_dev, offset_in_blkdev, reserved2[4]}
    #[must_use]
    pub fn payload_entries(&self) -> Vec<PayloadEntry> {
        let mut out = Vec::new();
        if self.data.len() < 0x440 {
            return out;
        }
        let ph = &self.data[0x40..0x440];
        let n = u32::from_le_bytes(ph[4..8].try_into().expect("1024B")) as usize;
        for i in 0..n.min(31) {
            let base = 0x20 + i * 32;
            let idx = ph[base];
            let dev_type = ph[base + 2];
            let enable = ph[base + 3];
            let off_pay = u32::from_le_bytes(ph[base + 4..base + 8].try_into().expect("1024B"));
            let len = u32::from_le_bytes(ph[base + 8..base + 12].try_into().expect("1024B"));
            let erase = u32::from_le_bytes(ph[base + 12..base + 16].try_into().expect("1024B"));
            let entry_type = ph[base + 16];
            let off_dev = u32::from_le_bytes(ph[base + 20..base + 24].try_into().expect("1024B"));
            out.push(PayloadEntry {
                index: idx,
                dev_type,
                upgrade_enable: enable,
                offset_in_payload: off_pay,
                length: len,
                erase_length: erase,
                entry_type,
                offset_in_dev: off_dev,
            });
        }
        out
    }

    /// Extract the firmware-embedded updater partition (entry_type 3).
    ///
    /// `offset_in_payload` 是相对 payload 区的偏移(payload 起始于文件
    /// 0x440,权威格式见 docs/HC_FOTA_FORMAT_HANDOFF.md §4/§5.3:文件偏移
    /// = 0x440 + offset_in_payload)。此前漏加 0x440,读出的是 ddrinfo
    /// 内容区(v0.2.28-29 内嵌镜像头 "80 03 02 92" 的来源)。
    #[must_use]
    pub fn embedded_updater(&self) -> Option<Vec<u8>> {
        for e in self.payload_entries() {
            if e.entry_type == 3
                && e.offset_in_payload != 0
                && e.length != 0
            {
                let start = PAYLOAD_BASE + e.offset_in_payload as usize;
                let end = start + e.length as usize;
                if end <= self.data.len() {
                    return Some(self.data[start..end].to_vec());
                }
            }
        }
        None
    }

    /// Extract the partinfo names blob (entry_type 4, 496 bytes of 16-byte
    /// name slots) — device-side it is unused; it exists for tooling UI.
    /// 文件偏移换算同 [`Self::embedded_updater`](+[`PAYLOAD_BASE`])。
    #[must_use]
    pub fn partinfo_names(&self) -> Option<Vec<String>> {
        for e in self.payload_entries() {
            if e.entry_type == 4 && e.length == 496 {
                let start = PAYLOAD_BASE + e.offset_in_payload as usize;
                let end = start + 496;
                if end <= self.data.len() {
                    let blob = &self.data[start..end];
                    return Some(
                        (0..31)
                            .map(|i| {
                                let slot = &blob[i * 16..(i + 1) * 16];
                                let end = slot.iter().position(|&c| c == 0).unwrap_or(16);
                                String::from_utf8_lossy(&slot[..end]).to_string()
                            })
                            .collect(),
                    );
                }
            }
        }
        None
    }
}

/// One entry of the payload_header table (packed 32-byte upgrade variant).
#[derive(Debug, Clone, Copy)]
pub struct PayloadEntry {
    pub index: u8,
    pub dev_type: u8,
    pub upgrade_enable: u8,
    pub offset_in_payload: u32,
    pub length: u32,
    pub erase_length: u32,
    pub entry_type: u8,
    pub offset_in_dev: u32,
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
    fn tool_container_entries_and_embedded_updater() {
        // 构造一个 3 条目的权威格式样本:ddrinfo / updater / partinfo
        let mut v = vec![0u8; 0x440];
        v[0x44..0x48].copy_from_slice(&3u32.to_le_bytes());
        let mut mk = |base: usize, idx: u8, et: u8, off: u32, ln: u32| {
            v[base] = idx;
            v[base + 2] = 6; // dev none
            v[base + 4..base + 8].copy_from_slice(&off.to_le_bytes());
            v[base + 8..base + 12].copy_from_slice(&ln.to_le_bytes());
            v[base + 16] = et;
        };
        mk(0x60, 0, 2, 0x0, 0x3000);          // ddrinfo
        mk(0x80, 1, 3, 0x3000, 0x805a8);      // updater
        mk(0xa0, 2, 4, 0x3000 + 0x805a8, 0x1f0); // partinfo
        v.resize(0x440 + 0x3000 + 0x805a8 + 0x1f0, 0);
        // partinfo 名字表内容(名字快照,16B 槽位,NUL 终止)——
        // 文件偏移 = 0x440 + offset_in_payload
        let pi = 0x440 + 0x3000 + 0x805a8;
        v[pi..pi + 8].copy_from_slice(b"ddrinfo\0");
        v[pi + 16..pi + 24].copy_from_slice(b"updater\0");
        // updater 条目内容首字节做个可辨识标记,验证 +0x440 换算
        v[0x440 + 0x3000..0x440 + 0x3000 + 4].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);

        let fw = FirmwareImage::new(v);
        let entries = fw.payload_entries();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].entry_type, 3);
        let updater = fw.embedded_updater().expect("updater extracted");
        assert_eq!(updater.len(), 0x805a8);
        // 必须从 0x440+0x3000 起读(此前漏加 0x440 读到 ddrinfo 内容区)
        assert_eq!(&updater[..4], &[0xAA, 0xBB, 0xCC, 0xDD]);
        let names = fw.partinfo_names().expect("names");
        assert_eq!(names[0], "ddrinfo");
        assert_eq!(names[1], "updater");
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
