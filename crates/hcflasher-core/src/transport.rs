//! Device memory access transports.
//!
//! The flashing flow only needs three primitives — [`Transport::read_mem`],
//! [`Transport::write_mem`] and [`Transport::exec`] — mirroring the vtable
//! slots (+0x30 read, +0x34 write, +0x64 start) HCProgrammer's flow calls
//! on its transport object. [`UsbTransport`] implements them over the
//! HCProgrammer USB bulk protocol (VID 0x6871 / PID 0x1700); [`MockTransport`]
//! is an in-memory fake used across the test suite.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rusb::UsbContext;

use crate::protocol::{
    CMD_EXEC_MAGIC, CMD_READ_MAGIC, CMD_WRITE_MAGIC, USB_CMD_HEADER_LEN, USB_READ_CHUNK,
    USB_WRITE_CHUNK,
};

/// USB identities HCProgrammer accepts (both verified against the original):
///
/// - `VID_6871&PID_1700` — matched in the original's device enumeration
///   (`FUN_0041fbf0`, HiChip's own VID, newer dongles).
/// - `VID_1CBE&PID_0005` — the identity the HiChip16xxUSB.inf binds
///   (TI Stellaris-based dongles); confirmed present in the field.
pub const USB_IDS: &[(u16, u16)] = &[(0x6871, 0x1700), (0x1CBE, 0x0005)];

/// Returns `true` when `(vid, pid)` is a dongle identity.
#[must_use]
pub fn is_dongle(vid: u16, pid: u16) -> bool {
    USB_IDS.contains(&(vid, pid))
}

/// Errors from transports and device operations.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// No matching USB device was found or it disappeared mid-transfer.
    #[error("usb device error: {0}")]
    Usb(String),
    /// A memory operation was refused or malformed.
    #[error("protocol error: {0}")]
    Protocol(String),
}

/// Device memory access primitives.
///
/// Transport implementations are `Send` so a flashed device can be opened
/// on one thread (device watcher) and used on another (flash job).
pub trait Transport: Send {
    /// Read `buf.len()` bytes of device memory at `addr`.
    ///
    /// # Errors
    /// Returns [`TransportError`] when the device is absent or the transfer
    /// fails partway.
    fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError>;

    /// Write `data` to device memory at `addr`.
    ///
    /// # Errors
    /// Returns [`TransportError`] when the device is absent or the transfer
    /// fails partway.
    fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError>;

    /// Start CPU execution at `entry` (releases the core out of reset).
    ///
    /// # Errors
    /// Returns [`TransportError`] when the device is absent or the command
    /// fails.
    fn exec(&mut self, entry: u32) -> Result<(), TransportError>;
}

/// Encode the 16-byte USB command header.
pub(crate) fn header(magic: u32, addr: u32, len: u32) -> [u8; USB_CMD_HEADER_LEN] {
    let mut b = [0u8; USB_CMD_HEADER_LEN];
    b[0..4].copy_from_slice(&magic.to_le_bytes());
    b[4..8].copy_from_slice(&addr.to_le_bytes());
    b[8..12].copy_from_slice(&len.to_le_bytes());
    // bytes 12..16 stay zero, matching the original header.
    b
}

/// EXEC 命令的 16 字节帧(两条传输路径共用,字节布局只有这一处定义)。
///
/// 布局与读/写命令不同:入口地址在 +4(addr 槽),+8(len 槽)为 0
/// (原版 `FUN_00421150` 的栈帧 `{0x1993C0C1, entry, 0, 0}`,USBPcap
/// 帧 94557:`c1c09319 001000a0 00000000 00000000`)。之前 Windows 路径
/// 曾把 entry 放进 len 槽 → 目标读到跳转地址 0,EXEC 被静默忽略,
/// v0.2.16-v0.2.30 所有真机失败均由此而来。
pub(crate) fn exec_frame(entry: u32) -> [u8; USB_CMD_HEADER_LEN] {
    header(CMD_EXEC_MAGIC, entry, 0)
}

/// One attachable HCProgrammer dongle.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceInfo {
    /// USB bus number (libusb path only; 0 for driver-path devices).
    pub bus: u8,
    /// Device address on the bus (libusb path only; 0 for driver-path).
    pub address: u8,
    /// USB serial-number string, when the device exposes one.
    pub serial: Option<String>,
    /// How the device is reached. `libusb` = bound to WinUSB (or unbound);
    /// `driver` = bound to the vendor KMDF driver (`HiChip16xxUSB.sys`),
    /// reached through its file interface.
    pub source: DeviceSource,
    /// Registry symlink for driver-path devices (reopen identity).
    pub path: Option<String>,
}

/// Which transport a discovered device uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DeviceSource {
    /// libusb/WinUSB path (bus+address identify the instance).
    LibUsb,
    /// Vendor KMDF driver file interface (registry symlink identifies it).
    Driver,
}

/// Identity used to reopen a discovered device.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DeviceId {
    /// libusb bus/address pair.
    Usb { bus: u8, address: u8 },
    /// Registry device-interface symlink (driver path).
    DriverPath { symlink: String },
}

/// Enumerate every attached dongle across both transports.
///
/// Windows first walks the registry device classes for instances bound to
/// the vendor KMDF driver (the identity the HiChip16xxUSB.inf installs for
/// VID_1CBE&PID_0005), then adds libusb-visible dongles that are not
/// already covered. Other platforms only enumerate via libusb.
///
/// # Errors
/// Only fails when libusb itself cannot enumerate (missing permissions,
/// no backend); individual unusable devices are skipped silently.
pub fn list_flash_devices() -> Result<Vec<DeviceInfo>, TransportError> {
    let mut out = Vec::new();
    #[cfg(windows)]
    out.extend(crate::win_driver::list_driver_devices());
    let ctx = rusb::Context::new().map_err(|e| TransportError::Usb(e.to_string()))?;
    for device in ctx.devices().map_err(|e| TransportError::Usb(e.to_string()))?.iter() {
        let Ok(desc) = device.device_descriptor() else {
            continue;
        };
        if !is_dongle(desc.vendor_id(), desc.product_id()) {
            continue;
        }
        // Skip dongles without the bulk pair the protocol needs.
        let Ok(config) = device.active_config_descriptor() else {
            continue;
        };
        let has_bulk = config.interfaces().any(|iface| {
            iface
                .descriptors()
                .next()
                .is_some_and(|s| {
                    s.endpoint_descriptors().any(|ep| {
                        ep.direction() == rusb::Direction::Out
                            && ep.transfer_type() == rusb::TransferType::Bulk
                    }) && s.endpoint_descriptors().any(|ep| {
                        ep.direction() == rusb::Direction::In
                            && ep.transfer_type() == rusb::TransferType::Bulk
                    })
                })
        });
        if !has_bulk {
            continue;
        }
        let serial = device
            .open()
            .ok()
            .and_then(|h| {
                desc.serial_number_string_index()
                    .and_then(|i| h.read_string_descriptor_ascii(i).ok())
            })
            .filter(|s| !s.is_empty());
        out.push(DeviceInfo {
            bus: device.bus_number(),
            address: device.address(),
            serial,
            source: DeviceSource::LibUsb,
            path: None,
        });
    }
    Ok(out)
}

/// Reopen a discovered device and return the transport that reaches it.
///
/// Driver-path devices are preferred (the vendor KMDF driver is what the
/// original installs); libusb only reaches dongles bound to WinUSB.
///
/// # Errors
/// [`TransportError::Usb`] when neither transport can open the instance.
pub fn open_device(id: &DeviceId) -> Result<Box<dyn Transport>, TransportError> {
    match id {
        #[cfg(windows)]
        DeviceId::DriverPath { symlink } => {
            Ok(Box::new(crate::win_driver::DriverTransport::open(symlink)?))
        }
        #[cfg(not(windows))]
        DeviceId::DriverPath { .. } => Err(TransportError::Usb(
            "vendor-driver devices are only supported on Windows".into(),
        )),
        DeviceId::Usb { bus, address } => Ok(Box::new(UsbTransport::open_by_location(*bus, *address)?)),
    }
}

/// In-memory fake device: a flat little-endian u32 word map.
///
/// Reads of unwritten words return 0, mirroring the test expectations for
/// polling opcodes.
#[derive(Debug, Clone, Default)]
pub struct MockTransport {
    mem: Arc<Mutex<HashMap<u32, u32>>>,
    fail_next_ops: Arc<Mutex<usize>>,
}

impl MockTransport {
    /// Create an empty fake device.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed one little-endian u32 word.
    pub fn seed_word(&self, addr: u32, value: u32) {
        self.mem.lock().map(|mut m| m.insert(addr, value)).ok();
    }

    /// Make the next `n` operations fail (error-injection tests).
    pub fn fail_next(&self, n: usize) {
        self.fail_next_ops.lock().map(|mut f| *f = n).ok();
    }

    fn maybe_fail(&self) -> Result<(), TransportError> {
        let mut f = self.fail_next_ops.lock().map_err(|_| {
            TransportError::Protocol("mock lock poisoned".into())
        })?;
        if *f > 0 {
            *f -= 1;
            return Err(TransportError::Usb("mock failure injected".into()));
        }
        Ok(())
    }
}

impl Transport for MockTransport {
    fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError> {
        self.maybe_fail()?;
        let m = self
            .mem
            .lock()
            .map_err(|_| TransportError::Protocol("mock lock poisoned".into()))?;
        for (i, b) in buf.iter_mut().enumerate() {
            // 字寻址按有效字节地址对齐到字边界,支持非对齐起始的读
            let effective = addr + i as u32;
            let word_addr = effective & !3;
            let word = m.get(&word_addr).copied().unwrap_or(0);
            *b = (word >> ((effective & 3) * 8)) as u8;
        }
        Ok(())
    }

    fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError> {
        self.maybe_fail()?;
        let mut m = self
            .mem
            .lock()
            .map_err(|_| TransportError::Protocol("mock lock poisoned".into()))?;
        for (i, b) in data.iter().enumerate() {
            // 写同样按有效字节地址对齐,与读对称
            let effective = addr + i as u32;
            let word_addr = effective & !3;
            let shift = (effective & 3) * 8;
            let mask = 0xFFu32 << shift;
            let entry = m.entry(word_addr).or_insert(0);
            *entry = (*entry & !mask) | ((*b as u32) << shift);
        }
        Ok(())
    }

    fn exec(&mut self, _entry: u32) -> Result<(), TransportError> {
        self.maybe_fail()
    }
}

/// USB bulk transport speaking the HCProgrammer device protocol.
///
/// Wire shape (recovered from `FUN_00420e00` / `FUN_00420f80` /
/// `FUN_00421150`):
///
/// - read:  OUT `[0x1992B0B1, addr, n, 0]`, IN `n` bytes (max 0x200/trx)
/// - write: OUT `[0x1991A0A1, addr, n, 0]`, OUT data (max 0x400/trx),
///   IN 4-byte status (value not validated by the original)
/// - exec:  OUT `[0x1993C0C1, 0, entry, 0]`
pub struct UsbTransport {
    device: rusb::DeviceHandle<rusb::Context>,
    out_ep: u8,
    in_ep: u8,
    timeout: std::time::Duration,
}

impl std::fmt::Debug for UsbTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsbTransport").finish_non_exhaustive()
    }
}

impl UsbTransport {
    /// Open the first matching device and claim its first interface,
    /// picking the first bulk OUT/IN endpoint pair.
    ///
    /// On Windows this requires the vendor WinUSB driver
    /// (`HiChip16xxUSB.inf`, VID_1CBE&PID_0005 co-installer payload) to be
    /// bound to the dongle; libusb reaches the device through WinUSB.
    ///
    /// # Errors
    /// - [`TransportError::Usb`] when enumeration fails, the device is
    ///   absent, the interface cannot be claimed, or no bulk endpoint pair
    ///   exists.
    pub fn open() -> Result<Self, TransportError> {
        let ctx = rusb::Context::new().map_err(|e| TransportError::Usb(e.to_string()))?;
        Self::open_with_filter(&ctx, None)
    }

    /// Open the matching device at a specific bus/address. Pair with
    /// [`list_flash_devices`] so the UI can target one dongle among many.
    ///
    /// # Errors
    /// Same as [`UsbTransport::open`], plus "device vanished" if the
    /// location no longer holds a matching device.
    pub fn open_by_location(bus: u8, address: u8) -> Result<Self, TransportError> {
        let ctx = rusb::Context::new().map_err(|e| TransportError::Usb(e.to_string()))?;
        Self::open_with_filter(&ctx, Some((bus, address)))
    }

    /// Adjust transfer timeout (default 5 s).
    pub fn set_timeout(&mut self, timeout: std::time::Duration) {
        self.timeout = timeout;
    }

    fn open_with_filter(
        ctx: &rusb::Context,
        location: Option<(u8, u8)>,
    ) -> Result<Self, TransportError> {
        let mut found: Option<(rusb::Device<rusb::Context>, u8, u8)> = None;
        for device in ctx.devices().map_err(|e| TransportError::Usb(e.to_string()))?.iter() {
            if let Some((bus, addr)) = location
                && (device.bus_number() != bus || device.address() != addr)
            {
                continue;
            }
            let desc = device
                .device_descriptor()
                .map_err(|e| TransportError::Usb(e.to_string()))?;
            if !is_dongle(desc.vendor_id(), desc.product_id()) {
                continue;
            }
            let config = device
                .active_config_descriptor()
                .map_err(|e| TransportError::Usb(e.to_string()))?;
            for iface in config.interfaces() {
                // Only the first alternate setting of each interface.
                let Some(setting) = iface.descriptors().next() else {
                    continue;
                };
                let out_ep = setting.endpoint_descriptors().find(|ep| {
                    ep.direction() == rusb::Direction::Out
                        && ep.transfer_type() == rusb::TransferType::Bulk
                });
                let in_ep = setting.endpoint_descriptors().find(|ep| {
                    ep.direction() == rusb::Direction::In
                        && ep.transfer_type() == rusb::TransferType::Bulk
                });
                if let (Some(o), Some(i)) = (out_ep, in_ep) {
                    found = Some((device, o.address(), i.address()));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let Some((device, out_ep, in_ep)) = found else {
            return Err(TransportError::Usb(match location {
                Some((bus, addr)) => format!(
                    "no HC dongle at bus {bus} addr {addr} (want any of {USB_IDS:?})"
                ),
                None => format!("no HC dongle found (want any of {USB_IDS:?})"),
            }));
        };
        Self::from_device(device, out_ep, in_ep)
    }

    fn from_device(
        device: rusb::Device<rusb::Context>,
        out_ep: u8,
        in_ep: u8,
    ) -> Result<Self, TransportError> {
        let handle = device
            .open()
            .map_err(|e| TransportError::Usb(e.to_string()))?;
        // Detach kernel drivers when possible so the interface can be claimed.
        let _ = handle.set_auto_detach_kernel_driver(true);
        handle
            .claim_interface(0)
            .map_err(|e| TransportError::Usb(format!("claim interface 0: {e}")))?;
        Ok(Self {
            device: handle,
            out_ep,
            in_ep,
            timeout: std::time::Duration::from_secs(5),
        })
    }

    /// One raw bulk OUT transfer.
    fn write_raw(&self, data: &[u8]) -> Result<(), TransportError> {
        self.device
            .write_bulk(self.out_ep, data, self.timeout)
            .map(|_| ())
            .map_err(|e| TransportError::Usb(e.to_string()))
    }

    /// One raw bulk IN transfer; returns bytes actually received.
    fn read_raw(&self, buf: &mut [u8]) -> Result<usize, TransportError> {
        self.device
            .read_bulk(self.in_ep, buf, self.timeout)
            .map_err(|e| TransportError::Usb(e.to_string()))
    }
}

impl Transport for UsbTransport {
    fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), TransportError> {
        let mut off = 0usize;
        while off < buf.len() {
            let n = (buf.len() - off).min(USB_READ_CHUNK);
            self.write_raw(&header(CMD_READ_MAGIC, addr + off as u32, n as u32))?;
            let got = self.read_raw(&mut buf[off..off + n])?;
            if got != n {
                return Err(TransportError::Protocol(format!(
                    "short read at {addr:#010x}+{off:#x}: {got} of {n} bytes"
                )));
            }
            off += n;
        }
        Ok(())
    }

    fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), TransportError> {
        let mut off = 0usize;
        while off < data.len() {
            let n = (data.len() - off).min(USB_WRITE_CHUNK);
            self.write_raw(&header(
                CMD_WRITE_MAGIC,
                addr + off as u32,
                n as u32,
            ))?;
            self.write_raw(&data[off..off + n])?;
            let mut status = [0u8; 4];
            let got = self.read_raw(&mut status)?;
            if got != 4 {
                return Err(TransportError::Protocol(format!(
                    "short write-status at {addr:#010x}+{off:#x}: {got} of 4 bytes"
                )));
            }
            off += n;
        }
        Ok(())
    }

    // NOTE: EXEC 布局经 exec_frame() 统一(入口在 +4),布局论证与教训
    // 见 exec_frame 文档。UsbTransport(libusb)与 win_driver 的
    // DriverTransport 共用同一构造器,杜绝两条路径布局漂移。
    fn exec(&mut self, entry: u32) -> Result<(), TransportError> {
        self.write_raw(&exec_frame(entry))
    }
}

#[cfg(test)]
mod tests {
    use super::{exec_frame, header, is_dongle, MockTransport, Transport, TransportError, USB_CMD_HEADER_LEN};
    use crate::protocol::{CMD_EXEC_MAGIC, CMD_READ_MAGIC, CMD_WRITE_MAGIC};

    #[test]
    fn dongle_identity_matching() {
        // HiChip VID (newer dongles) and the TI-Stellaris identity the INF
        // binds — the one observed in the field.
        assert!(is_dongle(0x6871, 0x1700));
        assert!(is_dongle(0x1CBE, 0x0005));
        // Near-misses must not match.
        assert!(!is_dongle(0x1CBE, 0x0006));
        assert!(!is_dongle(0x6870, 0x1700));
    }

    #[test]
    fn header_layout() {
        for (magic, addr, len) in [
            (CMD_READ_MAGIC, 0xA000_1000u32, 0x1234u32),
            (CMD_WRITE_MAGIC, 0x8000_0100, 0x1C),
            // EXEC: 入口地址在 addr 字段(+4),len 槽为 0(原版 FUN_00421150)
            (CMD_EXEC_MAGIC, 0xA000_1000, 0),
        ] {
            let h = header(magic, addr, len);
            assert_eq!(h.len(), USB_CMD_HEADER_LEN);
            assert_eq!(&h[0..4], &magic.to_le_bytes());
            assert_eq!(&h[4..8], &addr.to_le_bytes());
            assert_eq!(&h[8..12], &len.to_le_bytes());
            assert!(h[12..].iter().all(|&x| x == 0));
        }
    }

    #[test]
    fn exec_frame_matches_original_capture() {
        // USBPcap 原版成功会话帧 94557 的逐字节对照:
        // c1c09319 001000a0 00000000 00000000
        let f = exec_frame(0xA000_1000);
        assert_eq!(
            f,
            [
                0xC1, 0xC0, 0x93, 0x19, // CMD_EXEC_MAGIC (LE)
                0x00, 0x10, 0x00, 0xA0, // entry @ +4
                0x00, 0x00, 0x00, 0x00, // len 槽 = 0
                0x00, 0x00, 0x00, 0x00,
            ]
        );
    }

    #[test]
    fn mock_word_roundtrip() {
        let mut t = MockTransport::new();
        t.write_mem(0xA000_01F0, &0x3210_ABCDu32.to_le_bytes())
            .expect("write");
        let mut b = [0u8; 4];
        t.read_mem(0xA000_01F0, &mut b).expect("read");
        assert_eq!(u32::from_le_bytes(b), 0x3210_ABCD);
    }

    #[test]
    fn mock_byte_granularity() {
        let mut t = MockTransport::new();
        t.write_mem(0xB880_0010, &[0x5A]).expect("byte write");
        let mut b = [0u8; 4];
        t.read_mem(0xB880_0010, &mut b).expect("read");
        assert_eq!(u32::from_le_bytes(b), 0x5A);
    }

    #[test]
    fn mock_failure_injection() {
        let mut t = MockTransport::new();
        t.fail_next(1);
        assert!(matches!(
            t.write_mem(0, &[1, 2, 3]),
            Err(TransportError::Usb(_))
        ));
        // Recovered after the injected failure.
        t.write_mem(0, &[1, 2, 3]).expect("subsequent op ok");
    }
}
