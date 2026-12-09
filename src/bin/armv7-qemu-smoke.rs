#![no_std]
#![no_main]

// Minimal reset-to-serial probe for the QEMU virt / Cortex-A7 platform.
// This is deliberately separate from the full kernel entry point: it proves
// AArch32 execution, BSS/data setup, FDT discovery, and PL011 output before
// the bootloader's LPAE + KernelArgs hand-off is implemented.

use core::{
    panic::PanicInfo,
    ptr::{read_volatile, write_volatile},
    slice,
    sync::atomic::{AtomicU32, AtomicUsize, Ordering},
};

use fdt::{properties::Compatible, Fdt};

const DTB_BASE: usize = 0x4000_0000;
const DTB_MAGIC: u32 = 0xD00D_FEED;
const MAX_DTB_SIZE: usize = 1024 * 1024;

// QEMU virt's first PL011 is the fallback console used before parsing the DTB.
// Once stdout-path is resolved, all output uses the discovered address.
const FALLBACK_UART_BASE: usize = 0x0900_0000;
static UART_BASE: AtomicUsize = AtomicUsize::new(FALLBACK_UART_BASE);

// These values verify that the entry stub clears BSS and preserves .data.
static BSS_PROBE: AtomicU32 = AtomicU32::new(0);
static DATA_PROBE: AtomicU32 = AtomicU32::new(0xDADA_1234);

unsafe extern "C" {
    static __bss_start: u8;
    static __bss_end: u8;
    static __stack_top: u8;
}

struct Pl011 {
    base: usize,
}

impl Pl011 {
    const fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn write_register(&self, offset: usize, value: u32) {
        unsafe {
            write_volatile((self.base + offset) as *mut u32, value);
        }
    }

    #[inline]
    fn read_register(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    // QEMU virt exposes the PL011 with a 24 MHz reference clock.
    // The divisors below select 115200 baud (IBRD=13, FBRD=1).
    fn initialize(&self) {
        self.write_register(0x30, 0); // UARTCR: disable while configuring.
        self.write_register(0x24, 13); // UARTIBRD.
        self.write_register(0x28, 1); // UARTFBRD.
        self.write_register(0x2C, 0x70); // UARTLCR_H: 8-N-1, FIFO enabled.
        self.write_register(0x30, 0x301); // UARTCR: UART, TX, and RX enabled.
    }

    fn write_byte(&self, byte: u8) {
        // UARTFR.TXFF is bit 5. Wait until the transmit FIFO has room.
        while self.read_register(0x18) & (1 << 5) != 0 {
            core::hint::spin_loop();
        }
        self.write_register(0x00, u32::from(byte));
    }

    fn write_str(&self, message: &str) {
        for byte in message.bytes() {
            self.write_byte(byte);
        }
    }
}

fn current_uart() -> Pl011 {
    Pl011::new(UART_BASE.load(Ordering::Acquire))
}

fn halt() -> ! {
    loop {
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
        }
    }
}

fn fail(message: &str) -> ! {
    let uart = current_uart();
    uart.write_str("ARMv7 QEMU smoke: FAIL: ");
    uart.write_str(message);
    uart.write_str("\r\n");
    halt()
}

extern "C" fn rust_main() -> ! {
    let early_uart = Pl011::new(FALLBACK_UART_BASE);
    early_uart.initialize();
    early_uart.write_str("ARMv7 QEMU smoke: AArch32 entry reached\r\n");

    if BSS_PROBE.load(Ordering::Relaxed) != 0 {
        fail("BSS was not zeroed by the entry stub");
    }
    if DATA_PROBE.load(Ordering::Relaxed) != 0xDADA_1234 {
        fail("initialized .data contents were not preserved");
    }

    // QEMU virt places the DTB at the start of RAM for bare-metal ELF boots.
    let magic = unsafe { read_volatile(DTB_BASE as *const u32) };
    if u32::from_be(magic) != DTB_MAGIC {
        fail("no valid FDT header at 0x40000000");
    }

    let total_size = unsafe {
        u32::from_be(read_volatile((DTB_BASE + 4) as *const u32)) as usize
    };
    if !(40..=MAX_DTB_SIZE).contains(&total_size) {
        fail("FDT total size is outside the accepted range");
    }

    let words = unsafe {
        slice::from_raw_parts(
            DTB_BASE as *const u32,
            total_size.div_ceil(core::mem::size_of::<u32>()),
        )
    };
    let dtb = match Fdt::new(words) {
        Ok(dtb) => dtb,
        Err(_) => fail("FDT parser rejected the QEMU device tree"),
    };

    let stdout = match dtb.root().chosen().stdout() {
        Some(stdout) => stdout,
        None => fail("FDT /chosen has no stdout-path"),
    };
    let uart_node = stdout.node;

    let compatible = match uart_node.property::<Compatible>() {
        Some(compatible) if compatible.compatible_with("arm,pl011") => compatible,
        _ => fail("FDT stdout device is not an ARM PL011 UART"),
    };
    let _ = compatible;

    // QEMU virt describes register addresses and sizes with 64-bit FDT cells.
    // Collect them as u64 even though this kernel target has 32-bit usize.
    let register = match uart_node
        .reg()
        .and_then(|registers| registers.iter::<u64, u64>().next())
    {
        Some(Ok(register)) => register,
        _ => fail("FDT stdout device has no valid MMIO register range"),
    };
    let uart_base = match usize::try_from(register.address) {
        Ok(address) => address,
        Err(_) => fail("FDT stdout address does not fit in AArch32"),
    };
    let uart_size = match usize::try_from(register.len) {
        Ok(size) => size,
        Err(_) => fail("FDT stdout register size does not fit in AArch32"),
    };
    if uart_base == 0
        || !uart_base.is_multiple_of(core::mem::size_of::<u32>())
        || uart_size < 0x30
    {
        fail("FDT stdout MMIO range is invalid");
    }

    UART_BASE.store(uart_base, Ordering::Release);
    let uart = current_uart();
    uart.initialize();

    uart.write_str("ARMv7 QEMU smoke: FDT + PL011 OK\r\n");
    uart.write_str("ARMv7 QEMU smoke: BSS + .data OK\r\n");
    halt()
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    let uart = current_uart();
    uart.initialize();
    uart.write_str("ARMv7 QEMU smoke: Rust panic\r\n");
    halt()
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _start() -> ! {
    core::arch::naked_asm!(
        ".arm",
        "cpsid if",

        // Enter a known privileged AArch32 mode before using the stack.
        "mrs r0, cpsr",
        "bic r0, r0, #0x1f",
        "orr r0, r0, #0x13",
        "msr cpsr_c, r0",

        // Clear the complete BSS range, including the reserved boot stack.
        "ldr r0, ={bss_start}",
        "ldr r1, ={bss_end}",
        "mov r2, #0",
        "1:",
        "cmp r0, r1",
        "bhs 2f",
        "str r2, [r0], #4",
        "b 1b",

        // The stack is now zeroed and 8-byte aligned by the linker script.
        "2:",
        "ldr sp, ={stack_top}",
        "bl {rust_main}",

        // rust_main is not expected to return.
        "3:",
        "wfi",
        "b 3b",

        bss_start = sym __bss_start,
        bss_end = sym __bss_end,
        stack_top = sym __stack_top,
        rust_main = sym rust_main,
    );
}
