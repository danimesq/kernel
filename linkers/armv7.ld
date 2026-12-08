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
        *(.ARM.extab*)
        *(.ARM.exidx*)
        . = ALIGN(4096);
        __rodata_end = .;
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
