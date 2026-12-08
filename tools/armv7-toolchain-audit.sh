#!/usr/bin/env bash
# Verify the pinned Rust toolchain's built-in ARMv7-A target and build-std path.
# This is a toolchain probe only; it does not build or boot the Redox kernel.

set -Eeuo pipefail

readonly SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
readonly TARGET="armv7a-none-eabi"
readonly TEMP_DIR="$(mktemp -d)"

cleanup() {
    rm -rf -- "${TEMP_DIR}"
}
trap cleanup EXIT

log() {
    printf '[armv7-audit] %s\n' "$*"
}

fail() {
    printf '[armv7-audit] ERROR: %s\n' "$*" >&2
    exit 1
}

cd -- "${REPO_ROOT}"

command -v rustup >/dev/null 2>&1 || fail "rustup is required"
command -v python3 >/dev/null 2>&1 || fail "python3 is required"

# Read the pinned channel rather than silently testing a different compiler.
TOOLCHAIN="$(awk -F'"' '/^[[:space:]]*channel[[:space:]]*=/ { print $2; exit }' rust-toolchain.toml)"
[[ -n "${TOOLCHAIN}" ]] || fail "could not read channel from rust-toolchain.toml"
[[ "${TOOLCHAIN}" == nightly-* ]] || fail "expected a pinned nightly, got: ${TOOLCHAIN}"

log "Installing ${TOOLCHAIN} with rust-src"
rustup toolchain install "${TOOLCHAIN}" --profile minimal --component rust-src

log "Compiler version"
rustc "+${TOOLCHAIN}" --version --verbose

# Verify that this exact compiler knows the selected built-in target.
TARGET_LIST="$(rustc "+${TOOLCHAIN}" --print target-list)"
if ! grep -Fxq "${TARGET}" <<< "${TARGET_LIST}"; then
    fail "${TARGET} is not present in ${TOOLCHAIN}'s target list"
fi
log "Target listed: ${TARGET}"

# Check the cfg values that the kernel will use for architecture selection.
TARGET_CFG="$(rustc "+${TOOLCHAIN}" --print cfg --target "${TARGET}")"
for EXPECTED in \
    'target_arch="arm"' \
    'target_pointer_width="32"' \
    'target_endian="little"' \
    'target_os="none"'
do
    if ! grep -Fxq "${EXPECTED}" <<< "${TARGET_CFG}"; then
        fail "missing expected target cfg: ${EXPECTED}"
    fi
done

log "Target cfg:"
printf '%s\n' "${TARGET_CFG}"

# Save and validate the compiler's own target specification. This avoids
# assuming that a hand-written JSON target is needed before comparing it.
TARGET_SPEC="${TEMP_DIR}/armv7a-none-eabi-target.json"
rustc "+${TOOLCHAIN}" -Z unstable-options \
    --print target-spec-json --target "${TARGET}" > "${TARGET_SPEC}"

python3 - "${TARGET_SPEC}" <<'PY'
import json
import sys

path = sys.argv[1]
with open(path, encoding="utf-8") as spec_file:
    spec = json.load(spec_file)

expected = {
    "arch": "arm",
    "target-pointer-width": 32,
    "os": "none",
}
for key, value in expected.items():
    actual = spec.get(key)
    if actual != value:
        raise SystemExit(
            f"[armv7-audit] ERROR: target spec {key!r}: "
            f"expected {value!r}, got {actual!r}"
        )

# rustc's target-spec JSON may omit target-endian as a separate field.
# The cfg check above is authoritative; the LLVM data layout must also
# begin with "e-" to encode little-endian layout.
data_layout = spec.get("data-layout")
if not isinstance(data_layout, str) or not data_layout.startswith("e-"):
    raise SystemExit(
        f"[armv7-audit] ERROR: expected little-endian data layout, got {data_layout!r}"
    )

print("[armv7-audit] Target specification fields:")
for key in ("llvm-target", "arch", "target-pointer-width", "data-layout", "os", "env"):
    if key in spec:
        print(f"  {key}: {spec[key]}")
PY

# Build a tiny external no_std crate. It intentionally uses alloc so this
# checks the same core+alloc build-std capability needed by the kernel.
mkdir -p "${TEMP_DIR}/probe/src"

cat > "${TEMP_DIR}/probe/Cargo.toml" <<'TOML'
[package]
name = "armv7_toolchain_probe"
version = "0.0.0"
edition = "2024"

[lib]
path = "src/lib.rs"
TOML

cat > "${TEMP_DIR}/probe/src/lib.rs" <<'RUST'
#![no_std]

extern crate alloc;

#[cfg(not(all(
    target_arch = "arm",
    target_pointer_width = "32",
    target_endian = "little",
    target_os = "none"
)))]
compile_error!("the probe must compile for little-endian 32-bit bare-metal ARM");

/// Type-check use of both core and alloc without requiring a userspace runtime.
pub fn allocate_probe_buffer() -> alloc::vec::Vec<u8> {
    alloc::vec![0; core::mem::size_of::<usize>()]
}
RUST

log "Checking no_std core+alloc probe for ${TARGET} with ${TOOLCHAIN}"
CARGO_TARGET_DIR="${TEMP_DIR}/cargo-target" \
    cargo "+${TOOLCHAIN}" check \
        --manifest-path "${TEMP_DIR}/probe/Cargo.toml" \
        --target "${TARGET}" \
        -Z build-std=core,alloc \
        -Z build-std-features=compiler-builtins-mem

log "PASS: pinned toolchain accepts ${TARGET} and builds core+alloc for the probe"
log "This does not yet compile, link, or boot the Redox kernel."
