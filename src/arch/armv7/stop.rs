//! PSCI-backed reset and power-off with a safe WFI fallback.

use crate::sync::CleanLockToken;

fn halt_forever() -> ! {
    unsafe {
        crate::arch::interrupt::disable();
        loop {
            crate::arch::interrupt::halt();
        }
    }
}

pub unsafe fn kreset() -> ! {
    match crate::arch::device::psci::system_reset() {
        Ok(()) => unreachable!(),
        Err(error) => {
            error!("ARMv7 PSCI SYSTEM_RESET failed: {:?}", error);
            halt_forever()
        }
    }
}

pub unsafe fn emergency_reset() -> ! {
    match crate::arch::device::psci::system_reset() {
        Ok(()) => unreachable!(),
        Err(error) => {
            error!("ARMv7 emergency PSCI reset failed: {:?}", error);
            halt_forever()
        }
    }
}

pub unsafe fn kstop(_token: &mut CleanLockToken) -> ! {
    match crate::arch::device::psci::system_off() {
        Ok(()) => unreachable!(),
        Err(error) => {
            error!("ARMv7 PSCI SYSTEM_OFF failed: {:?}", error);
            halt_forever()
        }
    }
}
