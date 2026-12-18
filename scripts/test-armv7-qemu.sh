#!/usr/bin/env bash
# Build and boot the isolated ARMv7-A entry probe on QEMU's Cortex-A7 virt board.
# This validates the reset-to-serial path, not the full Redox kernel/LPAE hand-off.

set -Eeuo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

TARGET="armv7a-none-eabi"
BUILD_DIR="$ROOT_DIR/build/armv7"
ELF="$BUILD_DIR/qemu-smoke.elf"
BUILD_LOG="$BUILD_DIR/qemu-smoke-build.log"
BOOT_LOG="${ARMV7_QEMU_LOG:-$BUILD_DIR/qemu-smoke.log}"

CARGO_BIN="${CARGO_BIN:-cargo}"
QEMU_BIN="${QEMU_BIN:-qemu-system-arm}"
QEMU_CPU="${QEMU_CPU:-cortex-a7}"
QEMU_MACHINE="${QEMU_MACHINE:-virt,gic-version=2,secure=off,virtualization=off,highmem=off}"
QEMU_MEMORY="${QEMU_MEMORY:-128M}"
BOOT_TIMEOUT="${BOOT_TIMEOUT:-10}"

EXPECTED_MARKER="ARMv7 QEMU smoke: FDT + PL011 OK"

log() {
    printf '[armv7-qemu] %s\n' "$*"
}

die() {
    log "ERROR: $*"
    exit 1
}

command -v "$CARGO_BIN" >/dev/null 2>&1 || die "cargo was not found"
command -v "$QEMU_BIN" >/dev/null 2>&1 || die "$QEMU_BIN was not found (install qemu-system-arm)"
command -v timeout >/dev/null 2>&1 || die "timeout was not found"
command -v tee >/dev/null 2>&1 || die "tee was not found"

mkdir -p "$BUILD_DIR"

log "Building the AArch32 QEMU smoke ELF for $TARGET"
set +e
"$CARGO_BIN" rustc \
    --bin armv7-qemu-smoke \
    --manifest-path Cargo.toml \
    --target "$TARGET" \
    --release \
    --no-default-features \
    -Z build-std=core,alloc -Zbuild-std-features=compiler-builtins-mem \
    -- \
    -C link-arg=-T \
    -C link-arg=linkers/armv7-qemu-smoke.ld \
    -C link-arg=-z \
    -C link-arg=max-page-size=0x1000 \
    --emit link="$ELF" 2>&1 | tee "$BUILD_LOG"
build_status=${PIPESTATUS[0]}
set -e

[[ "$build_status" -eq 0 ]] || die "AArch32 smoke image build failed (exit $build_status)"
[[ -s "$ELF" ]] || die "the linker did not produce $ELF"

log "QEMU version:"
"$QEMU_BIN" --version | head -n 1

log "Booting $ELF on $QEMU_MACHINE / $QEMU_CPU"
log "The guest should print the FDT + PL011 marker and then halt in WFI."

set +e
timeout --signal=TERM --kill-after=2s "${BOOT_TIMEOUT}s" \
    "$QEMU_BIN" \
    -machine "$QEMU_MACHINE" \
    -cpu "$QEMU_CPU" \
    -smp 1 \
    -m "$QEMU_MEMORY" \
    -display none \
    -monitor none \
    -serial stdio \
    -no-reboot \
    -kernel "$ELF" 2>&1 | tee "$BOOT_LOG"
qemu_status=${PIPESTATUS[0]}
set -e

# The guest deliberately remains in WFI after success. GNU timeout first
# sends TERM and then KILL after --kill-after, which may surface as 137 rather
# than 124 when QEMU does not exit on TERM. Validate both guest markers before
# accepting either timeout status so an early boot failure cannot be masked.
grep -Fq "$EXPECTED_MARKER" "$BOOT_LOG" || die "the expected serial marker was not observed; inspect $BOOT_LOG"
grep -Fq "ARMv7 QEMU smoke: BSS + .data OK" "$BOOT_LOG" || die "BSS/.data validation marker was not observed"

case "$qemu_status" in
    0|124|137)
        ;;
    *)
        die "QEMU exited unexpectedly (exit $qemu_status); inspect $BOOT_LOG"
        ;;
esac

log "PASS: AArch32 entry, BSS/.data, QEMU FDT, and PL011 serial are working."
log "Build log: $BUILD_LOG"
log "Boot log:  $BOOT_LOG"
