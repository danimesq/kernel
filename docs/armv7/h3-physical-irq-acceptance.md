# 🌈 Allwinner H3 physical interrupt acceptance procedure

## 🌈 Status and purpose

This document defines the evidence required before claiming that the Redox
H3 interrupt path works on a physical board. It is a test procedure and
evidence template, not a report of a test already performed.

The current end-to-end acceptance evidence is from QEMU TCG. The QEMU
`orangepi-pc` machine is an H3-family model; it is not a physical Orange Pi
One and does not prove a board-header signal mapping or electrical behavior.

## 🌈 Mandatory board identification

Record these fields before connecting any stimulus:

| Field | Required evidence |
|---|---|
| Board | Exact model and PCB revision, read from the board marking |
| SoC | Exact Allwinner part marking and any documented revision |
| Board documentation | Official schematic/revision and source URL or local document ID |
| DTB | Exact deployed DTB filename, origin, and SHA-256 |
| Boot chain | U-Boot commit/config and Redox bootloader commit |
| Kernel | Exact kernel commit and build features |
| Console | UART adapter, baud/configuration, and complete raw boot log |
| Test equipment | Stimulus source, measurement equipment, calibration status |

Do not infer Orange Pi One connector wiring from the Orange Pi PC QEMU model,
a different board revision, a pinout image for another Orange Pi, or a generic
H3 pinmux table.

## 🌈 Electrical and pin-mapping prerequisites

Before attaching a wire or test fixture:

1. Trace the intended SoC pad through the schematic for the exact PCB revision
   to an accessible test point or connector contact.
2. Confirm the pad's function, voltage domain, input limits, reset state,
   external pull network, and any on-board device that also drives the net.
3. Confirm from the SoC and board documentation that the pad is an input for
   the planned test and that the selected mux function is available.
4. Verify a common ground and use an electrically appropriate, current-limited
   stimulus/level interface.
5. Verify the board is powered and the test fixture cannot back-power an
   unpowered board.

Do not apply 5 V to an H3 GPIO/NMI signal. Do not assume that an input is
5-V tolerant. Do not connect a push-pull source to a net that may be driven by
another device. Do not proceed when the pad mapping, voltage limits, or
external circuitry are unknown.

The physical NMI pad must be identified independently from the ordinary PA,
PG, and PL PIO EINT paths. No connector pin number is asserted by this
document.

## 🌈 Test sequence

### 1. Baseline and boot

- Capture the complete cold-boot UART log.
- Confirm the production H3 loader reaches the real ARMv7 kernel.
- Record the DTB hash and verify that the deployed DTB describes the same
  board revision and interrupt-controller topology.
- Confirm the kernel's normal console and timer operation before injecting
  any interrupt.

### 2. Main PIO and RTC PIO

For each chosen PA/PG/PL test net, record the schematic-derived pad mapping
and the selected pinmux/trigger configuration.

- Confirm idle level before enabling the source.
- Apply one controlled edge or level transition.
- Capture the physical line at the connector/test point with a logic analyzer
  or oscilloscope.
- Capture the corresponding kernel-side VIRQ/counter evidence.
- Verify local pending/W1C behavior and the parent GIC EOI.
- Repeat with a second independent source while the first source is being
  acknowledged, if the fixture can create a safely bounded event.

Do not use PA0, PA5, PG13, or PL11 as assumed physical connector pins. They
are SoC bank/pin identifiers and must be traced through the selected board
schematic before any physical connection is made.

### 3. Local R_INTC NMI

Only perform this stage after the exact NMI pad and its electrical
characteristics have been verified.

For each trigger mode supported by the kernel:
- establish the documented inactive input level before configuring the mode;
- record the measured inactive voltage;
- apply one controlled edge or active level;
- record the physical waveform and kernel VIRQ/ACK/EOI counters;
- return the input to the inactive level;
- confirm the pending latch clears and the parent interrupt path returns to
  its normal state.

The four trigger modes are level-low, falling-edge, level-high, and
rising-edge. Edge modes must show a local ACK before the root EOI and must
not require the level-parent mask/unmask cycle. Level modes must show parent
masking while the child is outstanding and a fresh ACK/EOI after the input
returns inactive.

Do not test an NMI mode by leaving the line asserted indefinitely. Bound every
stimulus interval and provide an independent way to restore the inactive
level.

## 🌈 Evidence capture format

Keep one immutable evidence bundle per board and kernel revision:

- board/revision photographs showing markings and the connector/test point;
- exact schematic page/fragment with the net traced to the SoC pad;
- DTB file and SHA-256;
- kernel and bootloader commit IDs, build configuration, and artifact hashes;
- complete UART log;
- logic-analyzer/oscilloscope captures with timebase and voltage scale;
- stimulus equipment/model and measured levels;
- before/after kernel counters for root SPI, local VIRQ, W1C ACK, parent mask,
  parent unmask, and GIC EOI;
- explicit pass/fail per signal and per trigger mode;
- any deviation, reset, timeout, or repeated/coalesced event.

The QEMU RAM mailbox is not automatically available on a physical board.
A physical run must provide a verified way to read equivalent kernel-side
counters (for example, an explicit diagnostic interface or a debugger capture)
and document that mechanism. Do not report a physical VIRQ pass from a
waveform alone.

## 🌈 Acceptance levels

Keep these claims separate:

1. **QEMU model:** register and GPIO model behavior passes QTests.
2. **QEMU kernel runtime:** production kernel receives events through the
   emulated H3 hierarchy under TCG.
3. **Physical pad:** measured board signal produces the corresponding real
   kernel VIRQ and ACK/EOI evidence.
4. **Physical wakeup:** a real platform suspend/resume transition wakes from
   the selected R_INTC source and restores normal operation.

Passing a lower level does not imply passing a higher one. Physical wakeup
requires the separate PM work described in
[`h3-r-intc-wakeup-contract.md`](h3-r-intc-wakeup-contract.md).

## 🌈 Current evidence status

- The PIO and level-high NMI kernel runtime gates have passed under QEMU TCG.
- The four-mode NMI kernel matrix is tracked in PR #26 and is not claimed
  complete until all four jobs pass.
- Physical Orange Pi One pad/runtime testing has **not** been performed by
  this PR.
- Physical suspend/resume wakeup testing is out of scope until the generic PM
  and R_INTC wake support is implemented.

## 🌈 Stack

`#19 → #20 → #21 → #22 → #23 → #24 → #26 → #27 → #28`

This PR is documentation-only and remains Draft until a physical board test
is performed and its immutable evidence bundle is attached. Do not rebase,
squash, force-push, or merge dependencies as part of this procedure.
