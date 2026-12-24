#!/usr/bin/env bash
# Boot the real Orange Pi PC Redox image, then drive H3 GPIO inputs over QTest.
set -Eeuo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
QEMU_BIN="${1:-}"
SD_IMAGE="${2:-}"
KERNEL_ELF="${3:-}"

if [[ -z "$QEMU_BIN" || -z "$SD_IMAGE" || -z "$KERNEL_ELF" ]]; then
    echo "Usage: $0 QEMU_SYSTEM_ARM SD_IMAGE KERNEL_ELF" >&2
    exit 2
fi

python3 "$ROOT_DIR/scripts/h3-eint-runtime-qemu.py" \
    "$QEMU_BIN" "$SD_IMAGE" "$KERNEL_ELF"
