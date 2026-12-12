#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MPV_DIR="${ROOT_DIR}/mpv"
BUILD_DIR="${MPVX_BUILD_DIR:-${MPV_DIR}/build}"
RUST_TARGET_DIR="${MPVX_RUST_TARGET_DIR:-${ROOT_DIR}/target}"

cd "${ROOT_DIR}"
cmp include/mpvx.h mpv/include/mpvx.h
cargo build --locked --release -p mpvx-core --target-dir "${RUST_TARGET_DIR}"

setup_args=()
if [[ -f "${BUILD_DIR}/meson-private/coredata.dat" ]]; then
    setup_args+=(--reconfigure)
fi
meson setup "${BUILD_DIR}" "${MPV_DIR}" "${setup_args[@]}" \
    --buildtype=release -Dlibmpv=true -Dmpvx_libdir="${RUST_TARGET_DIR}/release"
meson compile -C "${BUILD_DIR}"
