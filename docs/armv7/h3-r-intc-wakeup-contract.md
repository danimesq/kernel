# 🌈 Allwinner H3 R_INTC wakeup contract

## 🌈 Current kernel boundary

The current Redox H3 R_INTC driver implements:
- the locally latched NMI child VIRQ (legacy two-cell binding);
- forwarding of three-cell GIC SPI children to the parent GIC;
- normal-running NMI enable/disable and edge/level acknowledgement.

The kernel tree currently has no system suspend/resume orchestration or
IRQ-controller wake-lifecycle interface. This document therefore defines the
hardware contract and the prerequisites for a later implementation. It does
not claim that R_INTC wakeup is implemented by this PR.

## 🌈 H3 register and source model

R_INTC is at physical base `0x01F00C00` on the Allwinner H3.

| Register | Offset | Role |
|---|---:|---|
| `NMI_CTRL` | `0x0C` | Local NMI pad trigger selection |
| `IRQ_PENDING(n)` | `0x10 + 4*n` | Pending status; NMI bit is W1C |
| `IRQ_ENABLE(n)` | `0x40 + 4*n` | Top-level wake/IRQ enable banks |
| `MUX_ENABLE(n)` | `0xC0 + 4*n` | Selected wakeup-multiplexer sources |

The R_INTC source namespace is not a flat list of GIC SPIs:
- bit 0 is the local NMI;
- bits 1–15 are direct IRQs;
- bits 16–18 are direct sources for banked peripherals and do not map to
  ordinary GIC SPIs;
- bits 19–31 are muxed top-level IRQ outputs.

The H3/A31 Linux variant describes 13 muxed top-level outputs beginning at
source 19. It also carries an SoC-specific 128-bit valid-source bitmap for
individual mux selectors:

`{ 0xffffffff, 0xfff80000, 0xffffffff, 0x0000000f }`

This bitmap is a capability filter, not permission to treat every numeric
source ID as wake-capable. The H6 variant differs and must not be reused for
H3.

## 🌈 Reference behavior

The Linux implementation is a useful hardware reference:
[`drivers/irqchip/irq-sun6i-r.c`](https://github.com/torvalds/linux/blob/master/drivers/irqchip/irq-sun6i-r.c).

For the H3/A31 variant it:
- tracks wake-enabled top-level IRQs separately from individual mux selectors;
- rejects a mux selector not marked valid by the SoC variant;
- writes the top-level wake bitmap through the `IRQ_ENABLE` banks during
  suspend;
- writes the 128-bit selector bitmap through the `MUX_ENABLE` banks;
- restores the normal-running top-level policy on resume, with the local NMI
  enabled and the other top-level banks disabled.

The implementation must preserve that separation between top-level output
enables and selected mux input enables. Merely setting an `IRQ_ENABLE` bit
does not select an individual mux source.

## 🌈 Required Redox architecture

The implementation should be split into three explicit responsibilities.

### 1. Generic IRQ wake capability

Add a controller-level wake operation distinct from ordinary IRQ
reservation/enablement. It must report unsupported sources instead of silently
accepting them. A descriptor must retain whether a caller requested wake so
that close, reopen, and repeated requests cannot corrupt the wake bitmap.

The IRQ scheme's normal open/close path must not directly program sleep-only
register state.

### 2. Platform suspend/resume owner

A future H3 platform power owner must:
- collect the wake descriptors before entering sleep;
- ask each interrupt controller to prepare its wake state;
- abort cleanly if any requested source is unsupported or cannot be armed;
- enter the platform sleep sequence only after every provider succeeds;
- restore normal-running controller state on resume;
- avoid leaving wake-only IRQs enabled during normal execution.

There is no such generic system-suspend coordinator in the current kernel
tree. The implementation must not invent a local R_INTC-only suspend callback
that can never be called by a real PM path.

### 3. H3-specific R_INTC provider

The R_INTC provider should own the H3-specific source validity and register
bank policy. Its wake state must distinguish:
- direct top-level sources;
- muxed top-level outputs;
- individually selected mux input sources.

The NMI local child VIRQ and forwarded GIC SPI children need explicit policy.
Normal NMI delivery must continue to use the behavior already validated by
the trigger-matrix work; wake configuration must not change its normal trigger
or deferred-ACK semantics.

## 🌈 Implementation acceptance gates

A future implementation should not be considered complete until it has:

1. Pure host tests for H3 source-to-bank mapping, valid mux selectors,
   unsupported IDs, duplicate requests, and bitmap packing.
2. Tests that failed preparation does not partially publish wake state.
3. Register-model tests for all `IRQ_ENABLE` and `MUX_ENABLE` banks,
   including invalid selectors and exact write masks.
4. A suspend/resume integration test that checks wake-only state is installed
   before sleep and normal-running state is restored after resume.
5. A real-kernel QEMU acceptance path proving a selected wake source survives
   the suspend transition and is observed on resume.
6. Physical-board testing before claiming silicon wake behavior.

## 🌈 Evidence boundaries

This PR records the H3 hardware contract and the missing generic PM
prerequisite. It does not add a suspend syscall, enter a hardware sleep state,
or claim wakeup functionality. QEMU model work and physical power-state
validation remain separate later gates.

## 🌈 Stack

`#19 → #20 → #21 → #22 → #23 → #24 → #26 → #27`

PR #27 is stacked on the NMI trigger-matrix branch. Keep it Draft until the
generic wake API and the platform PM integration have a concrete design and
tests. Do not rebase, squash, force-push, or merge dependencies as part of this
documentation increment.
