/* Standalone QEMU virt reset-to-serial probe.
 * QEMU places the bare-metal DTB at 0x40000000, so keep the image at 0x40200000.
 */
OUTPUT_FORMAT("elf32-littlearm")
OUTPUT_ARCH(arm)
ENTRY(_start)

SECTIONS
{
    . = 0x40200000;

    .text : ALIGN(4096) {
        KEEP(*(.text._start))
        *(.text*)
        . = ALIGN(4096);
    }

    .rodata : ALIGN(4096) {
        *(.rodata*)
        . = ALIGN(4096);
    }

    .ARM.extab : ALIGN(4) {
        *(.ARM.extab* .gnu.linkonce.armextab.*)
    }

    .ARM.exidx : ALIGN(4) {
        __exidx_start = .;
        *(.ARM.exidx* .gnu.linkonce.armexidx.*)
        __exidx_end = .;
    }

    .data : ALIGN(4096) {
        *(.data*)
        . = ALIGN(4096);
    }

    .bss (NOLOAD) : ALIGN(4096) {
        __bss_start = .;
        *(.bss*)
        *(COMMON)
        . = ALIGN(16);
        __stack_bottom = .;
        . += 16384;
        __stack_top = .;
        __bss_end = .;
    }

    /DISCARD/ : {
        *(.comment*)
        *(.eh_frame*)
        *(.gcc_except_table*)
        *(.note*)
    }
}
