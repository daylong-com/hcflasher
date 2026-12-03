//! HCFlasher core: HiChip HC15xx/HC16xx FOTA flashing protocol.
//!
//! Everything here was recovered by static analysis of HCProgrammer.exe
//! (MFC, x86). The layering:
//!
//! - [`crc32`] — zlib-compatible CRC-32 used for firmware files and
//!   mailbox data chunks.
//! - [`firmware`] — the on-disk firmware image: CRC fix-up and locating the
//!   embedded `ddrinfo` register script.
//! - [`ddr`] — the register-script interpreter executed over the transport
//!   before the updater runs.
//! - [`transport`] — device memory access (`read_mem` / `write_mem` / `exec`)
//!   over the HCProgrammer USB bulk protocol (16-byte command headers);
//!   [`transport::MockTransport`] is an in-memory fake for tests. Real
//!   dongles are only reachable through the vendor KMDF driver
//!   ([`win_driver::DriverTransport`], Windows only) — libusb/WinUSB
//!   paths were removed in v0.3.0.
//! - [`protocol`] — address map, mailbox record layouts and constants.
//! - [`fota`] — the per-device flashing flow: chip identification, DDR init,
//!   updater download and run, mailbox streaming, completion handshake.
//! - [`updater`] — the vendor updater binaries embedded at build time.
//!
//! Transport differences are isolated in [`transport`]; the flow in [`fota`]
//! only talks through the [`transport::Transport`] trait, mirroring how
//! HCProgrammer.exe shares one vtable-based flow across TransUSB/TransUART.
//! On Windows, dongles bound to the vendor KMDF driver are reached through
//! [`win_driver`] (the `+0x34 == 0` branch of the original's TransUSB).

pub mod chip;
pub mod crc32;
pub mod ddr;
pub mod firmware;
pub mod fota;
pub mod protocol;
pub mod transport;
pub mod updater;

#[cfg(windows)]
pub mod win_driver;
