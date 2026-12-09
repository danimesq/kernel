//! Minimal AArch32 frame-pointer walker.

use core::arch::asm;

pub struct StackTrace {
    pub fp: usize,
    pub pc_ptr: *const usize,
}

impl StackTrace {
    #[inline(always)]
    pub unsafe fn start() -> Option<Self> {
        let fp: usize;
        unsafe {
            asm!("mov {value}, r11", value = out(reg) fp, options(nomem, nostack));
        }
        let pc_ptr = fp.checked_add(4)?;
        Some(Self {
            fp,
            pc_ptr: pc_ptr as *const usize,
        })
    }

    pub unsafe fn next(self) -> Option<Self> {
        let fp = unsafe { *(self.fp as *const usize) };
        let pc_ptr = fp.checked_add(4)?;
        Some(Self {
            fp,
            pc_ptr: pc_ptr as *const usize,
        })
    }
}
