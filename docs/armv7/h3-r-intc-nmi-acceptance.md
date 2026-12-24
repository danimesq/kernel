# 🌈 Allwinner H3 R_INTC local NMI acceptance scope

## 🌈 Purpose

Extend the H3 interrupt acceptance chain beyond the Main PIO and RTC PIO
external GPIO paths. This increment validates the R_INTC legacy two-cell
specifier as a locally latched NMI child VIRQ, with its GIC parent on SPI 32.

## 🌈 Hardware and binding contract

- R_INTC MMIO base: `0x01F00C00`.
- Local NMI pending latch: `IRQ_PENDING(0)`, offset `0x10`, bit 0, W1C.
- Local NMI input configuration: `NMI_CTRL`, offset `0x0C`.
- Local NMI enable: `IRQ_ENABLE(0)`, offset `0x40`, bit 0.
- GIC parent: SPI 32, level-high regardless of the pad's selected trigger.
- Local child binding: two cells `<0 trigger-flags>`, with cell 0 equal to zero.
- Forwarded GIC children remain three-cell `GIC_SPI` specifiers and are not
  changed by this acceptance increment.

Trigger encoding follows the H3 R_INTC register:
- 0: level-low
- 1: falling-edge
- 2: level-high
- 3: rising-edge

## 🌈 Kernel behavior under test

The existing ARMv7 R_INTC driver owns the NMI latch and creates a local child
VIRQ. For edge modes, it queues the child and clears the latch before the root
GIC EOI. For level modes, it masks the SPI 32 parent while the child is
outstanding. The leaf handler requests an ACK through the IRQ core; the core
performs the controller EOI after the handler borrow ends, allowing R_INTC to
clear the latch and re-enable the parent without recursively borrowing the
global IRQ chip.

The runtime probe configures level-high and records:
- GIC SPI 32 root delivery and EOI;
- local NMI VIRQ handler delivery;
- local latch W1C acknowledgement;
- parent mask and subsequent unmask.

## 🌈 QEMU model boundary

The test-only QEMU model implements the local NMI latch, four input trigger
modes, enable bit, W1C behavior, and level reassertion. A named `NMI` GPIO
input is exposed for QTest injection. Its output is wired to the orangepi-pc
GIC SPI 32 input.

This is a minimum model for the local NMI acceptance path. It does not claim
to implement the R_INTC's other direct IRQ banks, muxed wakeup IRQ banks,
suspend/resume wake routing, or every electrical detail of the physical pad.

## 🌈 Acceptance gates

1. QTests cover rising edge, falling edge, high-level reassertion, and
   low-level reassertion, including W1C and GIC SPI 32 output behavior.
2. The real ARMv7 Redox kernel boots through the production H3 loader under
   QEMU TCG.
3. QTest asserts the NMI input while the guest is running.
4. The kernel observes SPI 32, dispatches the two-cell child VIRQ, masks the
   parent for level delivery, ACKs the local latch, and re-enables the parent.
5. After deassertion, the local pending latch is clear and the parent GIC EOI
   is observed.

## 🌈 Evidence boundaries

- QTests validate the emulated R_INTC model and its GIC wiring.
- The runtime workflow validates the production kernel and boot chain under
  QEMU TCG with QTest used only as an external control interface.
- Neither result is a physical Orange Pi test. Hardware validation requires a
  board, safe 3.3 V stimulus, exact DTB and revision records, and independent
  UART/runtime evidence.

## 🌈 Stack

This increment is stacked directly on kernel PR #24. Preserve the existing
chain `#19 → #20 → #21 → #22 → #23 → #24 → #25`. The paired bootloader PR #1
remains a separate H3 handoff prerequisite. Do not rebase, squash, force-push,
or merge any dependency as part of this work.
