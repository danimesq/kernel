# 🌈 ARMv7 H3 / Orange Pi PC hardware inventory

> **Status:** source-level hardware inventory for QEMU `orangepi-pc` and the U-Boot v2026.10 board tree. This document is not evidence that the Redox kernel or its userspace drivers already operate these devices.
> **Last reviewed:** 2026-12-13.

## 🌈 1. Scope and source of truth

The initial H3 laboratory is QEMU's `orangepi-pc` machine. It is an Allwinner H3 / quad-core Cortex-A7 model with fixed 1 GiB RAM. The QEMU v8.2.2 implementation places SDRAM at `0x40000000` and rejects a RAM size other than 1 GiB.

QEMU `orangepi-pc` does **not synthesize the guest FDT used by the future Redox kernel handoff**. The CI captures the control FDT compiled into the exact U-Boot build selected by `orangepi_pc_defconfig`; this comes from the Orange Pi PC board DTS and its H3 include files. It is a reliable source for the board's declared bindings, but it is not the final post-fixup DTB that U-Boot will eventually pass to Redox.

Pinned references used for this inventory:

- U-Boot [orangepi_pc_defconfig](https://github.com/u-boot/u-boot/blob/5508406582f6f7120dce0c4b3059819a41788db2/configs/orangepi_pc_defconfig), selecting `sun8i-h3-orangepi-pc`.
- U-Boot [Orange Pi PC board DTS](https://github.com/u-boot/u-boot/blob/5508406582f6f7120dce0c4b3059819a41788db2/dts/upstream/src/arm/allwinner/sun8i-h3-orangepi-pc.dts).
- U-Boot [H3 SoC DTSI](https://github.com/u-boot/u-boot/blob/5508406582f6f7120dce0c4b3059819a41788db2/dts/upstream/src/arm/allwinner/sun8i-h3.dtsi) and [shared H3/H5 DTSI](https://github.com/u-boot/u-boot/blob/5508406582f6f7120dce0c4b3059819a41788db2/dts/upstream/src/arm/allwinner/sunxi-h3-h5.dtsi).
- QEMU v8.2.2 [Orange Pi machine](https://github.com/qemu/qemu/blob/v8.2.2/hw/arm/orangepi.c), [H3 device map](https://github.com/qemu/qemu/blob/v8.2.2/hw/arm/allwinner-h3.c) and [H3 device declarations](https://github.com/qemu/qemu/blob/v8.2.2/include/hw/arm/allwinner-h3.h).

The U-Boot control FDT artifact is captured by the paired bootloader workflow. When the real H3 kernel handoff is implemented, add a second artifact containing the **runtime FDT after U-Boot fixups**, and compare it against this control tree.

## 🌈 2. Platform-level facts

| Item | QEMU `orangepi-pc` contract |
| --- | --- |
| SoC / CPU | Allwinner H3, four ARM Cortex-A7 CPUs |
| RAM | Fixed 1 GiB at physical `0x40000000` |
| Main oscillator | 24 MHz |
| Low-frequency oscillator | 32.768 kHz |
| Boot storage | SD/MMC controller 0, attached to QEMU SD block backend |
| Ethernet | H3 EMAC with emulated PHY address 1 |
| USB | Four EHCI and four OHCI host-controller instances are mapped by QEMU |
| Display/audio | QEMU model does not provide functional HDMI/display/GPU output or audio |

**Memory rule:** the 1 GiB base/size above describes this QEMU machine model. The kernel must still build its usable memory map from the actual boot handoff and reserved ranges (`KernelArgs`/runtime FDT). Do not replace that contract with a hard-coded `0x40000000..0x80000000` range.

## 🌈 3. Device and register inventory

Addresses below are physical H3 addresses from the pinned board/SoC tree and QEMU v8.2.2 device map. Compatible strings and status are taken from the U-Boot DTS. IRQ numbers shown as `SPI n` or `PPI n` are Device Tree interrupt specifier numbers, not raw GIC interrupt IDs; a GIC SPI's hardware interrupt ID is offset by 32.

| Block | FDT compatible / binding | Register window | Interrupts | Dependencies / board details |
| --- | --- | --- | --- | --- |
| UART0 | `snps,dw-apb-uart` | `0x01c28000`, `0x400` | GIC SPI 0 | `reg-shift = 2`, `reg-io-width = 4`; CCU `CLK_BUS_UART0` and `RST_BUS_UART0`; enabled by board DTS; `stdout-path = serial0:115200n8`; PA4/PA5 via `uart0_pa_pins`. QEMU directly instantiates a serial MMIO endpoint at this address; its console does not validate the physical PIO pinmux. |
| CCU | `allwinner,sun8i-h3-ccu` | `0x01c20000`, `0x400` | None listed on the CCU node | Clock/reset provider; parent clocks are 24 MHz HOSC and 32.768 kHz LOSC. Provider arguments must be decoded using the H3 clock/reset binding, not treated as frequencies. |
| PIO / pinctrl | `allwinner,sun8i-h3-pinctrl` | `0x01c20800`, `0x400` | R_INTC SPI 11 and 17 | GPIO and pinctrl provider. MMC0 pins PF0-PF5; card detect PF6. UART0 pins PA4/PA5. **Not implemented by QEMU v8.2.2**: the FDT node exists, but the QEMU H3 device map has no PIO device. The board's MII EMAC pin routing still requires explicit verification. |
| GIC | `arm,gic-400` | Distributor `0x01c81000/0x1000`; CPU interface `0x01c82000/0x2000`; hypervisor `0x01c84000/0x2000`; virtual CPU `0x01c86000/0x2000` | GIC maintenance PPI 9 | The existing Redox GICv2 parser uses the first two `reg` entries (distributor and CPU interface). H3-specific GIC runtime/IRQ delivery remains unvalidated. |
| ARM architected timer | `arm,armv7-timer` | Architectural system registers, no MMIO `reg` | PPI 13, 14, 11, 10 | The current Redox ARMv7 generic-timer code selects interrupt index 1, the non-secure physical timer (PPI 14). This path should be validated before adding another timer driver. |
| Allwinner PIT | `allwinner,sun8i-a23-timer` | `0x01c20c00`, `0xa0` | GIC SPI 18 and 19 | Driven from the 24 MHz oscillator. This is an additional SoC timer, not a reason to ignore the ARM architected timer. |
| MMC0 / SD | `allwinner,sun7i-a20-mmc` | `0x01c0f000`, `0x1000` | GIC SPI 60 | Four-bit bus; CCU bus/module/output/sample clocks and reset; PF0-PF5 pinmux; card detect PF6 active-low; board power supply `vmmc`. QEMU/U-Boot SD reads are already tested, but Redox has no native H3 MMC driver yet. |
| EMAC | `allwinner,sun8i-h3-emac` | `0x01c30000`, `0x10000` | GIC SPI 82 | CCU bus clock and reset; board DTS enables it with `phy-mode = mii` and internal MII PHY address 1. Do not substitute RGMII pin assumptions. |
| USB PHY | `allwinner,sun8i-h3-usb-phy` | `0x01c19400/0x2c`, plus PMU windows `0x01c1a800`, `0x01c1b800`, `0x01c1c800`, `0x01c1d800` (`0x4` each) | No direct IRQ listed | Four PHY clocks/resets are supplied by the CCU. The board DTS enables this PHY. **The PHY MMIO registers are not emulated by QEMU v8.2.2**, although the EHCI/OHCI host-controller devices are emulated. |
| USB OTG | `allwinner,sun8i-h3-musb` | `0x01c19000`, `0x400` | GIC SPI 71 | CCU OTG bus clock/reset; board DTS enables OTG mode. |
| USB EHCI 0-3 | `allwinner,sun8i-h3-ehci`, `generic-ehci` | `0x01c1a000`, `0x01c1b000`, `0x01c1c000`, `0x01c1d000` (`0x100` each) | GIC SPI 72, 74, 76, 78 | Each controller depends on its CCU bus clocks/resets and corresponding USB PHY. Board DTS enables all four EHCI controllers. |
| USB OHCI 0-3 | `allwinner,sun8i-h3-ohci`, `generic-ohci` | `0x01c1a400`, `0x01c1b400`, `0x01c1c400`, `0x01c1d400` (`0x100` each) | GIC SPI 73, 75, 77, 79 | Each controller depends on EHCI/OHCI bus clocks/resets, OHCI functional clock and corresponding USB PHY. Board DTS enables all four OHCI controllers. |
| TWI0 / I²C0 | `allwinner,sun6i-a31-i2c` | `0x01c2ac00`, `0x400` | GIC SPI 6 | Disabled in the shared SoC DTSI and not enabled by the Orange Pi PC board DTS. |
| TWI1 / I²C1 | `allwinner,sun6i-a31-i2c` | `0x01c2b000`, `0x400` | GIC SPI 7 | Disabled in the shared SoC DTSI and not enabled by the Orange Pi PC board DTS. |
| TWI2 / I²C2 | `allwinner,sun6i-a31-i2c` | `0x01c2b400`, `0x400` | GIC SPI 8 | Disabled in the shared SoC DTSI and not enabled by the Orange Pi PC board DTS. |
| R_INTC | `allwinner,sun8i-h3-r-intc`, `allwinner,sun6i-a31-r-intc` | `0x01f00c00`, `0x400` | GIC SPI 32 | Secondary interrupt controller used by PIO/R_PIO GPIO interrupts. Not mapped by QEMU v8.2.2; GPIO interrupt validation must be deferred to hardware or another model. |
| R_PIO / pinctrl | `allwinner,sun8i-h3-r-pinctrl` | `0x01f02c00`, `0x400` | R_INTC SPI 45 | Always-on GPIO/pinctrl block, including PL pins. Not mapped by QEMU v8.2.2. |
| R_TWI / I²C | `allwinner,sun6i-a31-i2c` | `0x01f02400`, `0x400` | GIC SPI 44 | Enabled by the Orange Pi PC DTS and used for the SY8106A CPU regulator. Depends on R_PIO/R_CCU. |

Some SoC DTSI nodes are disabled by default and only become active when the board DTS changes `status` to `okay`. HWD must report the final runtime FDT status, not infer that every H3 block listed in a common SoC include is wired or active on every board. Also keep two questions separate: whether the board DTS declares a device, and whether the QEMU version implements its MMIO registers. For example, the main PIO and R_PIO nodes are present in the DTB but absent from QEMU v8.2.2's H3 device map.

## 🌈 4. Current Redox implementation boundary

| Area | Current state | Next proof needed |
| --- | --- | --- |
| FDT | Kernel already parses FDT and maps declared MMIO ranges. `base` HWD now logs node compatibles and raw resource/dependency properties at the default info log level. | Boot Redox with the final runtime H3 FDT and compare its memory/reserved ranges and device inventory with the U-Boot control FDT. |
| Memory | The QEMU model has 1 GiB at `0x40000000`; the kernel consumes bootloader memory areas and FDT reservations. | Produce and validate non-overlapping H3 `KernelArgs`, FDT and initfs handoff ranges before H3 kernel entry. |
| UART | Kernel recognizes `snps,dw-apb-uart`. Its H3 path now preserves the U-Boot-configured UART instead of writing the generic 16550 divisor of 1. | Implement/validate H3 CCU clock decode, UART divisor computation and PA4/PA5 pinmux before removing this temporary preservation behavior. |
| Clocks / reset / pinmux | No complete H3 CCU or PIO implementation is claimed. HWD only inventories phandles, cells, pin names and functions. QEMU emulates CCU but not PIO/R_PIO. | Decode H3 clock/reset IDs. Validate clock/reset logic in QEMU where its model is faithful; test PIO mux/pull/drive fields on real H3 hardware because QEMU does not emulate those registers. |
| GIC | Redox has a GICv2/GIC-400 implementation that parses the first two register windows. | Validate H3 distributor/interface reads, CPU target mask, SPI delivery, PPI configuration and EOI on the actual QEMU H3 handoff. |
| Timer | Redox has an ARM architected timer implementation selecting interrupt index 1. | Verify counter frequency and periodic PPI 14 delivery on H3. The Allwinner PIT can follow only if an independent requirement exists. |
| SD/MMC | U-Boot reads the FAT32 and raw RedoxFS partition in QEMU. This is firmware I/O, not Redox driver I/O. | Implement `danimesq/base/drivers/storage/sunxi-mmc/` as a PIO userspace driver using the existing `driver-block` abstraction; prove read-only sector integrity before filesystem use. |
| Ethernet | QEMU maps H3 EMAC and the board tree declares the MII PHY. No Redox H3 EMAC driver is claimed. | Check whether a compatible DesignWare MAC driver abstraction can be reused; otherwise implement the H3/EMAC integration in `base` with clock/reset/PHY discovery. |
| USB | QEMU maps EHCI/OHCI hosts but does not emulate the H3 USB PHY MMIO block. No H3 USB host/PHY integration is claimed. | Use QEMU for generic EHCI/OHCI host-controller paths where the model supports them; validate H3 PHY/clock/reset bring-up on physical hardware, then reuse or extend `base` host/hub/device drivers. |
| TWI / I²C | QEMU maps the H3 TWI controllers; Orange Pi PC DTS enables R_TWI for the CPU regulator but leaves TWI0-2 disabled. | Start with R_TWI if needed by platform power/voltage management; do not mark all I²C controllers enabled based on the shared SoC DTSI alone. |

## 🌈 5. Ordered bring-up gates

1. **Capture and inspect the control FDT.** The paired bootloader CI stores the DTB and DTS compiled by the pinned U-Boot build. Keep this distinct from the runtime FDT.
2. **Define the real H3 handoff.** Make the loader pass the final runtime FDT, memory areas and initfs without overlaps. Log exact addresses and validate them before the branch to `kstart`.
3. **Run HWD inventory.** Confirm that the runtime FDT reports the expected model, root compatibles, RAM, UART, CCU, PIO, GIC, timer, MMC0, EMAC, USB and R_TWI nodes. Investigate differences before writing controller registers.
4. **Preserve and prove serial.** Use the U-Boot-configured UART as the first console. Verify UART0/PA4-PA5 and retain the no-reprogramming policy until CCU rate and divisor logic are correct.
5. **Validate GIC and architected timer.** GICv2 comes before IRQ-driven controller testing. Validate the non-secure physical timer PPI 14 and generic scheduler tick before considering the optional Allwinner PIT.
6. **Implement H3 clock/reset/pinctrl support.** Decode only the providers required by the first devices (UART and MMC0 first); do not initialize every peripheral at once.
7. **Implement native MMC in `base`.** PIO first, bounded polling/timeouts and diagnostics, single-block then multi-block reads, capacity and read-integrity checks. Keep RedoxFS read-only at first.
8. **Add EMAC, USB and TWI incrementally.** Each gets a separate driver bring-up and QEMU test; do not couple their failures to the kernel's core boot milestone.
9. **Only then adapt to Orange Pi One.** Compare its runtime DTB, board revision, power, PHY and pinmux. QEMU Orange Pi PC success does not certify Orange Pi One wiring.

## 🌈 6. Explicit non-claims

- U-Boot reading MMC sectors does not mean Redox has a `sunxi-mmc` driver.
- A control FDT compiled into U-Boot is not the final runtime FDT after U-Boot fixups.
- QEMU's 1 GiB RAM setting does not replace the kernel's validated memory handoff.
- The existence of H3 clocks, pinctrl, GIC, timer, MMC, EMAC and USB nodes does not mean Redox has initialized them.
- QEMU `orangepi-pc` has no H3 HDMI/GPU display or audio emulation; graphics validation remains a separate ARMv7 QEMU track.
- Orange Pi PC and Orange Pi One are both H3-family boards but are not interchangeable DTB/pinmux/PHY targets.



## 🌈 7. QEMU H3 model fidelity: clocks and console

The existence of an MMIO mapping in QEMU is not sufficient evidence that the corresponding H3 hardware behavior is modeled. The pinned QEMU v8.2.2 source was inspected directly:

- `hw/misc/allwinner-h3-ccu.c` implements the CCU as a register-backed model. Reads return stored register values. Most writes are stored without implementing the resulting clock tree, bus-gate propagation, or reset side effects. The DRAM configuration update bit is handled specially, and PLL writes synthesize the lock bit when enable is set. This is useful for testing safe register access and selected register-level logic, but it does **not** prove the effective clock frequency delivered to a peripheral or physical reset behavior.
- `hw/arm/allwinner-h3.c` creates UART0 with QEMU's generic `serial_mm_init`, register shift 2, and a fixed 115200 baud base. The source explicitly notes that all UARTs are connected to APB2 for a future clock-tree API. Consequently, a successful serial log does **not** prove that Redox decoded the H3 APB2 rate, calculated the DesignWare UART divisor correctly, or configured PA4/PA5 pinmux. The H3 PIO block is separately listed as unimplemented.
- QEMU does instantiate the H3 GICv2 and architected Cortex-A7 timer path. Those can be exercised after the kernel receives a valid H3 handoff, but a passing generic QEMU-virt IRQ test is not a substitute for this H3 run.

Pinned implementation references:

- QEMU v8.2.2 [H3 CCU model](https://github.com/qemu/qemu/blob/v8.2.2/hw/misc/allwinner-h3-ccu.c).
- QEMU v8.2.2 [H3 SoC realization and UART wiring](https://github.com/qemu/qemu/blob/v8.2.2/hw/arm/allwinner-h3.c).
- QEMU v8.2.2 [Orange Pi PC machine setup](https://github.com/qemu/qemu/blob/v8.2.2/hw/arm/orangepi.c).
- Pinned U-Boot [Orange Pi PC board DTS](https://github.com/u-boot/u-boot/blob/5508406582f6f7120dce0c4b3059819a41788db2/dts/upstream/src/arm/allwinner/sun8i-h3-orangepi-pc.dts) and [H3 SoC DTSI](https://github.com/u-boot/u-boot/blob/5508406582f6f7120dce0c4b3059819a41788db2/dts/upstream/src/arm/allwinner/sun8i-h3.dtsi).

### Console acceptance sequence

1. Preserve the U-Boot-configured UART0 and emit a kernel-entry marker before any H3 clock or pinctrl writes.
2. Capture the exact runtime FDT pointer and bytes after U-Boot fixups. Do not substitute the compiled U-Boot control DTB artifact.
3. Record the CCU register values relevant to APB2 and UART0 without modifying them. Resolve the UART node's clock/reset phandles and provider cells from the runtime FDT; reject unknown IDs or malformed tuples.
4. Compare the decoded APB2 rate against the known U-Boot configuration and an independent source-level calculation from the H3 CCU binding. A QEMU pass here validates the decoder against the model's register state only, not physical clock delivery.
5. Keep UART divisor programming disabled until the clock calculation has deterministic unit tests and the QEMU serial backend can provide a meaningful divisor/baud assertion. Preserve the firmware-configured divisor in the interim.
6. Only after the real H3 `KernelArgs` handoff is accepted, validate GIC distributor/CPU-interface discovery, timer counter frequency, PPI 14 delivery, and scheduler ticks on `orangepi-pc`.
7. Treat PA4/PA5 pinmux and electrical UART behavior as an explicit hardware-only validation gate because QEMU v8.2.2 does not model H3 PIO.

### H3 handoff acceptance gate

The next implementation milestone is a production handoff from the tested U-Boot SD boot path into the actual Redox ARMv7 `kstart`, not another SD-read test. It must provide and validate:

- the final post-fixup runtime FDT and its exact physical range;
- the 96-byte shared `KernelArgs` object at the reserved boot-stack base, with the kernel direct-map alias in `r0`;
- non-overlapping RAM, loader, stack, kernel image, FDT, memory-area array, environment and initfs/bootstrap reservations;
- the ARMv7 LPAE translation regime and all transition mappings required by `kstart`;
- the already-configured UART0 MMIO mapping, without assuming QEMU's fixed 115200 backend proves the H3 clock tree;
- serial evidence through `START ENTERED`, `FDT PARSED`, `EARLY UART READY`, `GIC READY`, `TIMER READY` and `KMAIN ENTERED` (markers should be added only at the actual corresponding success points).

The H3 handoff must remain a separate platform adapter from the current QEMU-virt PL011/VirtIO production adapter. Do not start `sunxi-mmc`, change RedoxFS, or modify the pinned `base` revision as part of this gate. QEMU's SD card remains firmware-owned until the kernel reaches the accepted H3 runtime milestone.

