/* M1 link layout. The 0x40000000 base matches QEMU virt RAM and is
 * provisional until the loader contract is exercised in M2. */
OUTPUT_FORMAT("elf32-littlearm")
OUTPUT_ARCH(arm)
ENTRY(kstart)

KERNEL_OFFSET = 0x40000000;

SECTIONS
{
    . = KERNEL_OFFSET + SIZEOF_HEADERS;

    .text : ALIGN(4096) {
        __text_start = .;
        KEEP(*(.text.kstart))
        *(.text*)
        . = ALIGN(4096);
        __text_end = .;
    }

    .rodata : ALIGN(4096) {
        __rodata_start = .;
        *(.rodata*)
        . = ALIGN(4096);
        __rodata_end = .;
    }

    /* ARM EHABI tables have dedicated ELF section types. In particular,
     * .ARM.exidx is SHT_ARM_EXIDX and cannot be merged into .rodata. */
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
        . = ALIGN(4096);
        __bss_end = .;
    }

    __end = .;

    /DISCARD/ : {
        *(.comment*)
        *(.eh_frame*)
        *(.gcc_except_table*)
        *(.note*)
    }
}
