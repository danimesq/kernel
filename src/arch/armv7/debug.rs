//! Serial-backed writer for early and low-level diagnostics.

use spin::MutexGuard;

use crate::{arch::device::serial::COM1, devices::serial::SerialKind};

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
