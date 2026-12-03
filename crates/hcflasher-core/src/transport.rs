//! Device memory access transports.
//!
//! The flashing flow only needs three primitives — [`Transport::read_mem`],
//! [`Transport::write_mem`] and [`Transport::exec`] — mirroring the vtable
//! slots (+0x30 read, +0x34 write, +0x64 start) HCProgrammer's flow calls
//! on its transport object. Real dongles speak the HCProgrammer USB bulk
//! protocol and are only reachable through the vendor KMDF driver
//! ([`crate::win_driver::DriverTransport`], Windows only — the device
//! enumerates under `HiChip16xxUSB.sys`, not WinUSB, so libusb cannot
//! claim it); [`MockTransport`] is an in-memory fake used across the test
//! suite.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::protocol::{CMD_EXEC_MAGIC, USB_CMD_HEADER_LEN};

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
// 仅 Windows 厂商驱动路径(win_driver)在非测试构建使用本构造器;Linux
// 非测试构建只剩单测引用,避免 dead_code 告警。
#[cfg_attr(not(windows), allow(dead_code))]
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
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn exec_frame(entry: u32) -> [u8; USB_CMD_HEADER_LEN] {
    header(CMD_EXEC_MAGIC, entry, 0)
}

/// One attachable HCProgrammer dongle (vendor-driver path only).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceInfo {
    /// Registry device-interface symlink (the open/reopen identity).
    pub symlink: String,
    /// USB serial-number string, when the device exposes one.
    pub serial: Option<String>,
}

/// Identity used to (re)open a discovered device: the vendor-driver
/// registry symlink. 厂商驱动(HiChip16xxUSB KMDF)是唯一的真机传输路径,
/// symlink 即 `SetupDiGetDeviceInterfaceDetailW` 返回的接口路径。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceId {
    /// Registry device-interface symlink.
    pub symlink: String,
}

/// Enumerate every attached dongle through the vendor driver.
///
/// **厂商驱动仅 Windows**:`HiChip16xxUSB.sys` 是 Windows KMDF 驱动,
/// 其它平台没有对应的设备实例可枚举,返回空列表。
///
/// # Errors
/// 仅当枚举本身失败时返回错误;当前实现里单个不可用设备被静默跳过,
/// 故实际不会失败(保留 `Result` 以稳定前端契约)。
pub fn list_flash_devices() -> Result<Vec<DeviceInfo>, TransportError> {
    #[cfg(windows)]
    let devs: Vec<DeviceInfo> = crate::win_driver::list_driver_devices()
        .into_iter()
        .map(|d| DeviceInfo {
            symlink: d.symlink,
            serial: d.serial,
        })
        .collect();
    #[cfg(not(windows))]
    let devs: Vec<DeviceInfo> = Vec::new();
    Ok(devs)
}

/// Reopen a discovered device and return the transport that reaches it.
///
/// # Errors
/// [`TransportError::Usb`] when the driver interface cannot be opened —
/// or always on non-Windows (厂商驱动不存在于其它平台)。
pub fn open_device(id: &DeviceId) -> Result<Box<dyn Transport>, TransportError> {
    #[cfg(windows)]
    let opened = crate::win_driver::DriverTransport::open(&id.symlink)
        .map(|t| Box::new(t) as Box<dyn Transport>);
    #[cfg(not(windows))]
    let opened = {
        let _ = &id.symlink;
        Err(TransportError::Usb(
            "vendor-driver devices are only supported on Windows".into(),
        ))
    };
    opened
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
