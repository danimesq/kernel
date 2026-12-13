//! Serial-backed writer for early and low-level diagnostics.

use spin::MutexGuard;

use crate::{arch::device::serial::COM1, devices::serial::SerialKind};

/// Emit a fixed early-boot marker directly through the FDT-selected UART.
///
/// This deliberately bypasses the global logger and graphical display locks,
/// which are not part of the early serial bring-up path. Call only on the BSP
/// after `dtb::serial::init_early` has selected COM1.
pub fn early_marker(marker: &'static [u8]) -> bool {
    let mut serial = COM1.lock();
    if matches!(&*serial, &SerialKind::NotPresent) {
        return false;
    }

    serial.write(b"ARMV7: ");
    serial.write(marker);
    serial.write(b"\n");
    true
}

pub struct Writer<'a> {
    serial: MutexGuard<'a, SerialKind>,
}

impl<'a> Writer<'a> {
    pub fn new() -> Self {
        Self {
            serial: COM1.lock(),
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        self.serial.write(bytes);
    }
}
