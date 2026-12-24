//! AArch32 kernel entry and primary-CPU bootstrap.

use core::{cell::SyncUnsafeCell, mem::size_of, slice};

use crate::{
    allocator,
    arch::{device, paging},
    context::context::Kstack,
    devices::graphical_debug,
    startup::KernelArgs,
};

#[repr(C, align(16))]
struct StackAlign<T>(T);

static STACK: SyncUnsafeCell<StackAlign<[u8; 128 * 1024]>> =
    SyncUnsafeCell::new(StackAlign([0; 128 * 1024]));

unsafe extern "C" {
    static __armv7_vector_table: u32;
}

/// AArch32 entry point. The boot protocol passes a mapped KernelArgs* in r0.
///
/// The production bootloader stores the 96-byte structure at physical
/// KernelArgs.stack_base and passes its kernel direct-map alias
/// (stack_base + PHYS_OFFSET, where PHYS_OFFSET is 0x80000000). The pointer
/// must not refer to the bootloader's local stack: the kernel replaces TTBR
/// during early startup and does not retain a mapping for the loader image.
/// The address/size fields inside KernelArgs remain physical addresses.
///
/// Firmware/bootloader must enter AArch32 Supervisor mode, enable the MMU
/// with the kernel image and bootstrap data mapped, and configure the ARMv7
/// LPAE translation regime required by RMM.
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kstart() {
    core::arch::naked_asm!(
        ".arm",
        ".fpu neon",
        "cpsid if",
        // Establish an aligned SVC stack without disturbing the boot pointer in r0.
        "ldr r1, ={stack}",
        "ldr r2, ={stack_size}",
        "add sp, r1, r2",
        "bic sp, sp, #7",

        // Install the 32-byte-aligned ARMv7 exception vector table.
        "ldr r1, ={vectors}",
        "mcr p15, 0, r1, c12, c0, 0",
        "dsb sy",
        "isb",

        // Enable VFPv3/NEON access before architecture code saves FX state.
        "mrc p15, 0, r1, c1, c0, 2",
        "orr r1, r1, #0x00f00000",
        "mcr p15, 0, r1, c1, c0, 2",
        "isb",
        "mov r1, #0x40000000",
        "vmsr fpexc, r1",

        "mov lr, #0",
        "b {start}",
        stack = sym STACK,
        stack_size = const size_of::<StackAlign<[u8; 128 * 1024]>>(),
        vectors = sym __armv7_vector_table,
        start = sym start,
    );
}

/// The Rust entry point, called after the AArch32 stack and VBAR are ready.
unsafe extern "C" fn start(args_ptr: *const KernelArgs) -> ! {
    unsafe {
        let bootstrap = {
            let args = args_ptr.read();

            // Initialize early debug output while bootloader mappings still
            // provide access to the hand-off data.
            graphical_debug::init(args.env());

            let hwdesc_data = if args.hwdesc_base != 0 {
                Some(slice::from_raw_parts(
                    (crate::PHYS_OFFSET + args.hwdesc_base as usize) as *const u8,
                    args.hwdesc_size as usize,
                ))
            } else {
                None
            };

            let dtb_res = args.dtb();
            if let Ok((fdt, _)) = &dtb_res {
                crate::dtb::serial::init_early(fdt);
                if crate::arch::armv7::debug::early_marker(b"START ENTERED") {
                    crate::arch::armv7::debug::early_marker(b"FDT PARSED");
                    crate::arch::armv7::debug::early_marker(b"EARLY UART READY");
                }
            }

            info!("Redox OS starting on AArch32...");
            args.print();

            // Validate the bootloader's LPAE regime and install MAIR
            // before RMM creates or changes any page-table mappings.
            crate::arch::armv7::debug::early_marker(b"LPAE INIT");
            paging::init();
            crate::arch::armv7::debug::early_marker(b"LPAE READY");

            crate::arch::armv7::debug::early_marker(b"MEMORY INIT");
            let bump_allocator = crate::startup::memory::init(&args, None, None);
            crate::arch::armv7::debug::early_marker(b"MEMORY READY");

            let mut mapper: rmm::PageMapper<crate::arch::CurrentRmmArch, _> =
                rmm::PageMapper::current(rmm::TableKind::Kernel, bump_allocator);
            crate::memory::init_mm(mapper.allocator_mut());

            // TPIDRPRW and VFP access controls must exist before IRQ, timer,
            // or scheduler initialization.
            crate::arch::armv7::debug::early_marker(b"PERCPU INIT");
            crate::arch::misc::init(crate::cpu_set::LogicalCpuId::new(0));
            crate::arch::armv7::debug::early_marker(b"PERCPU READY");

            crate::arch::armv7::debug::early_marker(b"ALLOCATOR INIT");
            allocator::init();
            crate::arch::armv7::debug::early_marker(b"ALLOCATOR READY");

            crate::arch::armv7::debug::early_marker(b"LOGGER INIT");
            crate::log::init();
            crate::arch::armv7::debug::early_marker(b"LOGGER READY");

            match dtb_res {
                Ok((fdt, _)) => {
                    crate::dtb::init(
                        hwdesc_data.map(|data| (data.as_ptr() as usize, data.len())),
                    );
                    crate::arch::armv7::debug::early_marker(b"DEVICES INIT");
                    device::init_devicetree(&fdt);
                    #[cfg(feature = "h3-eint-runtime-probe")]
                    crate::arch::armv7::h3_eint_probe::init(&fdt);
                    crate::arch::armv7::debug::early_marker(b"DEVICES READY");
                }
                Err(error) => {
                    crate::dtb::init(None);
                    warn!("failed to parse ARMv7 device tree: {}", error);
                }
            }

            let bootstrap = args.bootstrap();
            crate::arch::armv7::debug::early_marker(b"BOOTSTRAP READY");
            bootstrap
        };

        let kmain_kstack =
            Kstack::new(None).expect("failed to allocate ARMv7 bootstrap stack");
        crate::arch::armv7::debug::early_marker(b"KMAIN HANDOFF");
        crate::startup::kmain(bootstrap, kmain_kstack);
    }
}
