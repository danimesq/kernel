#!/usr/bin/env bash
#
# Build upstream QEMU with the tracked Allwinner H3 PIO model and run its
# board-level QTests. The test drives GPIO inputs, not MMIO status registers.
#
set -Eeuo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
QEMU_SRC="${1:-}"

if [[ -z "$QEMU_SRC" || ! -f "$QEMU_SRC/configure" ]]; then
    printf 'Usage: %s /path/to/qemu-source\n' "$0" >&2
    exit 2
fi

QEMU_SRC="$(cd -- "$QEMU_SRC" && pwd)"

bash "$ROOT_DIR/scripts/apply-qemu-h3-pio-model.sh" "$QEMU_SRC"

cd "$QEMU_SRC"

./configure \
    --target-list=arm-softmmu \
    --disable-docs \
    --disable-tools \
    --disable-guest-agent \
    --disable-werror

ninja -C build qemu-system-arm tests/qtest/allwinner-h3-pio-test

QTEST_QEMU_BINARY="$QEMU_SRC/build/qemu-system-arm" \
    "$QEMU_SRC/build/tests/qtest/allwinner-h3-pio-test"
