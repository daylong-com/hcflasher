//! zlib-compatible CRC-32 (IEEE 802.3, reflected, poly `0xEDB88320`).
//!
//! HCProgrammer.exe recomputes the firmware file CRC with this exact
//! chaining shape (`crc32(0, file)` then optionally continuing over more
//! data), so the seeds here must match zlib's `crc32()` semantics:
//! the running value is passed *pre-inverted* and the result is inverted
//! on return.

const POLY: u32 = 0xEDB8_8320;

fn table() -> [u32; 256] {
    let mut t = [0u32; 256];
    for (i, slot) in t.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ POLY } else { c >> 1 };
        }
        *slot = c;
    }
    t
}

/// Continue a zlib-style CRC over `data`. `crc` is the value returned by a
/// previous [`crc32`] call (or `0` to start).
///
/// ```
/// use hcflasher_core::crc32::crc32;
/// assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
/// ```
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    let t = table();
    let mut c = !crc;
    for &b in data {
        c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::crc32;

    #[test]
    fn standard_check_value() {
        // Canonical CRC-32 check value.
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn chaining_matches_single_shot() {
        let all = b"hello HC16xx updater world";
        let (a, b) = all.split_at(7);
        assert_eq!(crc32(crc32(0, a), b), crc32(0, all));
    }

    #[test]
    fn empty_input_is_zero_seed_roundtrip() {
        assert_eq!(crc32(0, b""), 0);
    }
}
