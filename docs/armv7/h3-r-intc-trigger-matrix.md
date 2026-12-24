# 🌈 Allwinner H3 R_INTC NMI trigger-matrix acceptance

## 🌈 Purpose

Extend the live-kernel acceptance beyond the level-high configuration used by
PR #25. The same production H3 boot chain and real ARMv7 Redox kernel must
exercise all four pad trigger encodings supported by the local R_INTC NMI.

This PR is stacked on the H3 PIO/NMI runtime branch from PR #24 and retains
separate evidence for each NMI mode.

## 🌈 Trigger matrix

| Linux trigger flags | R_INTC NMI_CTRL | Mode | Expected driver behavior |
| ---: | ---: | --- | --- |
| 8 | 0 | Level-low | Mask parent; defer W1C until leaf ACK; re-enable parent |
| 2 | 1 | Falling-edge | Queue child VIRQ; W1C locally before root GIC EOI |
| 4 | 2 | Level-high | Mask parent; defer W1C until leaf ACK; re-enable parent |
| 1 | 3 | Rising-edge | Queue child VIRQ; W1C locally before root GIC EOI |

The local NMI pad mode does not change the GIC parent configuration. The
latched output to GIC SPI 32 remains level-high in all four cases.

## 🌈 Runtime setup and assertions

The workflow builds four feature-selected kernels and boots each through the
same emulated production chain:

`BootROM → U-Boot → H3 production loader → RedoxFS → ARMv7 Redox kernel`

Before the guest kernel configures the local NMI, the harness places the
external input at the inactive level for the selected mode. It then checks
the programmed `NMI_CTRL` value and injects one transition/active level.

All modes must reach:
- root GIC SPI 32;
- the R_INTC two-cell child VIRQ;
- local W1C acknowledgement;
- root GIC EOI;
- a cleared local pending latch after the input returns to idle.

Additional mode-specific assertions:
- **Edge modes:** exactly one child delivery and one local ACK; no parent
  mask/unmask operation. The local latch is cleared before the root GIC EOI.
- **Level modes:** the parent is masked while the child is outstanding; after
  input deassertion the harness requires a fresh ACK and a fresh root EOI
  before accepting the cleared pending latch.

The exported mailbox records the selected two-cell trigger flags so the
harness can verify that the kernel configured the mode selected by the
workflow matrix.

## 🌈 Evidence boundaries

- QEMU QTests continue to validate the emulated register model's four pad
  modes and W1C/reassertion semantics.
- The runtime matrix validates the production kernel's local R_INTC child
  dispatch and mode-specific acknowledgement behavior under QEMU TCG.
- This is not a physical Orange Pi pad/electrical test and does not validate
  direct IRQ banks, muxed wakeup routing, or suspend/resume behavior.

## 🌈 Stack

`#19 → #20 → #21 → #22 → #23 → #24 → #26`

PR #25 is integrated into the PR #24 branch. Keep this PR based on the
PR #24 branch until that stack is integrated. Do not rewrite history,
squash, force-push, or merge dependencies as part of this increment.
