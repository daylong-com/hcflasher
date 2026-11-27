//! Vendor updater binaries embedded at build time.
//!
//! HCProgrammer.exe stores both images in its `.data` section and selects
//! one per chip type in `download_updater` (`FUN_0041b2a0`):
//!
//! - `hc15xx_jtag_updater.bin` — pointer `0x4B4648`, size `0x78D88`
//! - `hc16xx_jtag_updater.bin` — pointer `0x4340A0`, size `0x805A8`
//!
//! The host writes the chosen image verbatim to
//! [`crate::protocol::DDR_UPDATER_ADDR`] and jumps there; there is no
//! host-side parsing, so byte-exact copies are what a compatible host
//! must ship.

use crate::chip::ChipType;

/// HC15xx updater image (extracted from HCProgrammer.exe, SHA-verified copy).
pub static HC15XX_JTAG_UPDATER: &[u8] = include_bytes!("../firmware/hc15xx_jtag_updater.bin");
/// HC16xx updater image (extracted from HCProgrammer.exe, SHA-verified copy).
pub static HC16XX_JTAG_UPDATER: &[u8] = include_bytes!("../firmware/hc16xx_jtag_updater.bin");

/// The updater binary HCProgrammer would download for `chip`.
#[must_use]
pub fn builtin_updater(chip: ChipType) -> &'static [u8] {
    match chip {
        // HC17xx parts reuse the HC16xx updater (the original falls into the
        // HC16xx branch for chip-type 3).
        ChipType::Hc15xx => HC15XX_JTAG_UPDATER,
        ChipType::Hc16xx | ChipType::Hc17xx => HC16XX_JTAG_UPDATER,
    }
}

#[cfg(test)]
mod tests {
    use super::{builtin_updater, HC15XX_JTAG_UPDATER, HC16XX_JTAG_UPDATER};
    use crate::chip::ChipType;

    /// The sizes HCProgrammer hard-codes into its state struct
    /// (`+0x2BF4` / `+0x2BFC`), extracted alongside the blobs.
    const HC15XX_SIZE: usize = 0x78_D88;
    const HC16XX_SIZE: usize = 0x80_5A8;

    #[test]
    fn blob_sizes_match_original_state() {
        assert_eq!(HC15XX_JTAG_UPDATER.len(), HC15XX_SIZE);
        assert_eq!(HC16XX_JTAG_UPDATER.len(), HC16XX_SIZE);
    }

    #[test]
    fn selection_by_chip_type() {
        assert_eq!(builtin_updater(ChipType::Hc15xx).len(), HC15XX_SIZE);
        assert_eq!(builtin_updater(ChipType::Hc16xx).len(), HC16XX_SIZE);
        assert_eq!(builtin_updater(ChipType::Hc17xx).len(), HC16XX_SIZE);
    }
}
