//! ARMv7-A VBAR vector table and AArch32 exception entry stubs.

core::arch::global_asm!(
    r#"
    .syntax unified
    .arm
    .section .text.armv7_vectors, "ax"
    .balign 32
    .global __armv7_vector_table
__armv7_vector_table:
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    .word __armv7_reset_vector
    .word __armv7_undefined_vector
    .word __armv7_svc_vector
    .word __armv7_prefetch_abort_vector
    .word __armv7_data_abort_vector
    .word __armv7_reserved_vector
    .word __armv7_irq_vector
    .word __armv7_fiq_vector

    .global __armv7_reset_vector
__armv7_reset_vector:
    b __armv7_exception_halt
    .global __armv7_undefined_vector
__armv7_undefined_vector:
    b __armv7_exception_halt
    .global __armv7_reserved_vector
__armv7_reserved_vector:
    b __armv7_exception_halt
    .global __armv7_fiq_vector
__armv7_fiq_vector:
    b __armv7_exception_halt

    // All entries below are converted to SVC mode and use the active
    // context's SVC stack. The saved frame is exactly 72 bytes, matching
    // InterruptStack and Context::regs().

    .global __armv7_svc_vector
__armv7_svc_vector:
    sub sp, sp, #4
    srsdb sp!, #0x13
    sub sp, sp, #60
    stmia sp, {{r0-r12}}
    add r0, sp, #52
    stmia r0, {{sp, lr}}^
    mov r0, sp
    bl __armv7_svc_dispatch
    b __armv7_exception_return

    .global __armv7_irq_vector
__armv7_irq_vector:
    // Reserve the alignment word on the SVC stack, while preserving the
    // interrupted IRQ-mode LR/SPSR until SRS copies them there.
    cps #0x13
    sub sp, sp, #4
    cps #0x12
    srsdb sp!, #0x13
    cps #0x13
    sub sp, sp, #60
    stmia sp, {{r0-r12}}
    ldr r1, [sp, #60]
    sub r1, r1, #4
    str r1, [sp, #60]
    ldr r1, [sp, #64]
    and r2, r1, #0x1f
    cmp r2, #0x13
    beq 1f
    add r0, sp, #52
    stmia r0, {{sp, lr}}^
    b 2f
1:
    add r0, sp, #72
    str r0, [sp, #52]
    str lr, [sp, #56]
2:
    mov r0, sp
    bl __armv7_irq_dispatch
    b __armv7_exception_return

    .global __armv7_data_abort_vector
__armv7_data_abort_vector:
    cps #0x13
    sub sp, sp, #4
    cps #0x17
    srsdb sp!, #0x13
    cps #0x13
    sub sp, sp, #60
    stmia sp, {{r0-r12}}
    ldr r1, [sp, #60]
    sub r1, r1, #8
    str r1, [sp, #60]
    // Kernel-mode aborts must preserve the active SVC stack/LR. For
    // user-mode aborts, capture the banked user SP/LR instead.
    ldr r1, [sp, #64]
    and r2, r1, #0x1f
    cmp r2, #0x13
    beq 6f
    add r0, sp, #52
    stmia r0, {{sp, lr}}^
    b 7f
6:
    add r0, sp, #72
    str r0, [sp, #52]
    str lr, [sp, #56]
7:
    mov r0, sp
    bl __armv7_data_abort_dispatch
    b __armv7_exception_return

    .global __armv7_prefetch_abort_vector
__armv7_prefetch_abort_vector:
    cps #0x13
    sub sp, sp, #4
    cps #0x17
    srsdb sp!, #0x13
    cps #0x13
    sub sp, sp, #60
    stmia sp, {{r0-r12}}
    ldr r1, [sp, #60]
    sub r1, r1, #4
    str r1, [sp, #60]
    // Preserve SVC SP/LR for kernel usercopy faults; otherwise save
    // the banked user SP/LR used by the exception return path.
    ldr r1, [sp, #64]
    and r2, r1, #0x1f
    cmp r2, #0x13
    beq 8f
    add r0, sp, #52
    stmia r0, {{sp, lr}}^
    b 9f
8:
    add r0, sp, #72
    str r0, [sp, #52]
    str lr, [sp, #56]
9:
    mov r0, sp
    bl __armv7_prefetch_abort_dispatch
    b __armv7_exception_return

    .global __armv7_exception_return
__armv7_exception_return:
    mov r12, sp
    ldr lr, [r12, #60]
    ldr r1, [r12, #64]
    msr spsr_cxsf, r1
    and r2, r1, #0x1f
    cmp r2, #0x13
    beq 3f
    add r0, r12, #52
    ldmia r0, {{sp, lr}}^
    add sp, sp, #72
    b 4f
3:
    // Returning to SVC mode is a same-privilege exception return. The
    // exception PC and the interrupted SVC LR are both live values, so use
    // a tiny SVC-mode trampoline to restore LR and branch without clobbering
    // any general-purpose register.
    ldr r3, [r12, #52]
    mov sp, r3
    ldr lr, =__armv7_svc_return_trampoline
4:
    // User-mode returns keep the saved user PC in SVC LR. The privileged
    // trampoline above is only needed for same-privilege SVC returns.
    ldmia r12, {{r0-r11}}
    ldr r12, [r12, #48]
    movs pc, lr

    // After SPSR_svc has been restored and SVC SP points to the interrupted
    // stack top, the frame is still at SP-72. Its LR/PC slots are SP-16/-12.
    // Loading PC directly preserves r0-r12 and honors the saved instruction
    // state while restoring the interrupted kernel LR first.
    .global __armv7_svc_return_trampoline
__armv7_svc_return_trampoline:
    ldr lr, [sp, #-16]
    ldr pc, [sp, #-12]

__armv7_exception_halt:
    cpsid if
5:
    wfi
    b 5b
    .previous
"#
);
