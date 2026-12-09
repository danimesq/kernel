use crate::{panic, syscall::IntRegisters};

/// Register frame produced by the AArch32 SVC/IRQ entry stubs.
///
/// The first 17 words intentionally match syscall::IntRegisters. The final
/// word is padding so the frame remains 8-byte aligned on the kernel stack.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C, align(8))]
pub struct InterruptStack {
    pub registers: IntRegisters,
    _padding: u32,
}

impl InterruptStack {
    pub fn init(&mut self) {
        self._padding = 0;
    }

    pub fn frame_pointer(&self) -> usize {
        self.registers.r11
    }

    pub fn stack_pointer(&self) -> usize {
        self.registers.sp
    }

    pub fn set_stack_pointer(&mut self, sp: usize) {
        self.registers.sp = sp;
    }

    pub fn sig_archdep_reg(&self) -> usize {
        self.registers.r0
    }

    pub fn set_instr_pointer(&mut self, pc: usize) {
        self.registers.pc = pc;
    }

    pub fn instr_pointer(&self) -> usize {
        self.registers.pc
    }

    pub fn set_arg1(&mut self, value: Option<usize>) {
        if let Some(value) = value {
            self.registers.r1 = value;
        }
    }

    pub fn dump(&self) {
        let r = &self.registers;
        println!(
            "r0={:08x} r1={:08x} r2={:08x} r3={:08x}",
            r.r0, r.r1, r.r2, r.r3
        );
        println!(
            "r4={:08x} r5={:08x} r6={:08x} r7={:08x}",
            r.r4, r.r5, r.r6, r.r7
        );
        println!(
            "r8={:08x} r9={:08x} r10={:08x} r11={:08x}",
            r.r8, r.r9, r.r10, r.r11
        );
        println!(
            "r12={:08x} sp={:08x} lr={:08x} pc={:08x} cpsr={:08x}",
            r.r12, r.sp, r.lr, r.pc, r.cpsr
        );
    }

    pub fn trace(&self) {
        self.dump();
        unsafe {
            panic::user_stack_trace(self);
            panic::stack_trace();
        }
    }

    pub fn save(&self, registers: &mut IntRegisters) {
        *registers = self.registers;
    }

    pub fn load(&mut self, registers: &IntRegisters) {
        self.registers = *registers;
    }

    pub fn store_reg(&mut self, index: usize, value: usize) {
        let r = &mut self.registers;
        match index {
            0 => r.r0 = value,
            1 => r.r1 = value,
            2 => r.r2 = value,
            3 => r.r3 = value,
            4 => r.r4 = value,
            5 => r.r5 = value,
            6 => r.r6 = value,
            7 => r.r7 = value,
            8 => r.r8 = value,
            9 => r.r9 = value,
            10 => r.r10 = value,
            11 => r.r11 = value,
            12 => r.r12 = value,
            13 => r.sp = value,
            14 => r.lr = value,
            15 => r.pc = value,
            16 => r.cpsr = value,
            _ => {}
        }
    }

    /// Hardware single-step controls are not exposed in this first ARMv7
    /// bring-up slice. Keep the common debugger interface available.
    pub fn set_singlestep(&mut self, _enabled: bool) {}
}

const _: () = {
    assert!(core::mem::size_of::<InterruptStack>() == 72);
    assert!(core::mem::align_of::<InterruptStack>() == 8);
};
