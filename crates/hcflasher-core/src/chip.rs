//! Chip identification from the register-space device ID.

/// Chip families the protocol distinguishes (per-chip record field +0x74).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipType {
    /// HC15xx family (`hc15xx_jtag_updater.bin`).
    Hc15xx,
    /// HC16xx family (`hc16xx_jtag_updater.bin`).
    Hc16xx,
    /// Newer `0x1700Axxx` parts; HCProgrammer keeps using the HC16xx updater
    /// for these but marks them as a third type.
    Hc17xx,
}

impl ChipType {
    /// Human-readable name used in logs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ChipType::Hc15xx => "HC15xx",
            ChipType::Hc16xx => "HC16xx",
            ChipType::Hc17xx => "HC17xx",
        }
    }
}

/// Classify a 4-byte device ID read from [`crate::protocol::REG_CHIP_ID`].
///
/// Mirrors `TransUSB::download_updater` / `FUN_0041b2a0`, rules in order:
///
/// - `(id & 0xFFFF0000) == 0x15120000` → HC15xx
/// - `(id & 0xFFFF0000) == 0x16000000` → HC16xx
/// - `(id & 0xFFFFC000) == 0x17000000` (i.e. `0x1700_0000..=0x1700_3FFF`) → HC16xx
/// - `(id & 0xFFFFF000) == 0x1700A000` (i.e. `0x1700_Axxx`) → HC17xx
///
/// The masks are disjoint, so order does not matter; any other ID has no
/// family and the device is rejected.
#[must_use]
pub fn classify(id: u32) -> Option<ChipType> {
    const HC15XX: u32 = 0x1512_0000;
    const HC16XX_A: u32 = 0x1600_0000;
    const HC16XX_B: u32 = 0x1700_0000;
    const HC17XX: u32 = 0x1700_A000;

    if id & 0xFFFF_0000 == HC15XX {
        Some(ChipType::Hc15xx)
    } else if id & 0xFFFF_0000 == HC16XX_A || id & 0xFFFF_C000 == HC16XX_B {
        Some(ChipType::Hc16xx)
    } else if id & 0xFFFF_F000 == HC17XX {
        Some(ChipType::Hc17xx)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{classify, ChipType};

    #[test]
    fn known_families() {
        assert_eq!(classify(0x1512_0001), Some(ChipType::Hc15xx));
        assert_eq!(classify(0x1600_1234), Some(ChipType::Hc16xx));
        assert_eq!(classify(0x1700_0123), Some(ChipType::Hc16xx));
        assert_eq!(classify(0x1700_A321), Some(ChipType::Hc17xx));
    }

    #[test]
    fn masks_are_disjoint() {
        // HC16xx coarse rule covers 0x1700_0000..=0x1700_3FFF only.
        assert_eq!(classify(0x1700_3FFF), Some(ChipType::Hc16xx));
        // 0x1700_C000 matches neither rule.
        assert_eq!(classify(0x1700_C000), None);
        assert_eq!(classify(0x1700_8000), None);
    }

    #[test]
    fn unknown_id() {
        assert_eq!(classify(0x0000_0000), None);
        assert_eq!(classify(0xDEAD_BEEF), None);
    }
}
