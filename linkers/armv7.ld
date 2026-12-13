/* ARMv7-A LPAE virtual layout:
 *
 * - userspace occupies VA < 0x80000000;
 * - the direct physical map starts at VA 0x80000000;
 * - 512 MiB of RAM at PA 0x40000000..0x60000000 maps to
 *   VA 0xC0000000..0xDFFFFFFF through PHYS_OFFSET=0x80000000;
 * - the kernel heap starts at VA 0xE0000000;
 * - the kernel high-half window begins at 0xF0000000; the ELF header page
 *   is not a PT_LOAD, so the first PT_LOAD currently begins at 0xF0001000.
 *
 * The bootloader/shim must load the contiguous PT_LOAD span at a physical
 * address and map its first physical page at the first page-rounded PT_LOAD
 * virtual address (__text_start), not at KERNEL_OFFSET. Keep the board RAM
 * limit and this high-half layout in sync.
 */
OUTPUT_FORMAT("elf32-littlearm")
OUTPUT_ARCH(arm)
ENTRY(kstart)

KERNEL_OFFSET = 0xF0000000;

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
