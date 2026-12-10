#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MPV_DIR="${ROOT_DIR}/mpv-upstream"
BUILD_DIR="${MPV_DIR}/build"

echo "[1/4] Building Rust static library (libmpvx_core.a)..."
cd "${ROOT_DIR}"
RUSTFLAGS="${RUSTFLAGS:---cfg reqwest_unstable}" cargo build --release -p mpvx-core

echo "[2/4] Preparing upstream mpv-player/mpv source..."
if [ ! -d "${MPV_DIR}" ]; then
    git clone --depth 1 https://github.com/mpv-player/mpv.git "${MPV_DIR}"
fi

echo "[3/4] Overlaying C11/Lua mpvx bridge files..."
cp "${ROOT_DIR}/include/mpvx.h" "${MPV_DIR}/include_mpvx.h"
cp "${ROOT_DIR}/mpv/stream/stream_mpvx.c" "${MPV_DIR}/stream/stream_mpvx.c"
cp "${ROOT_DIR}/mpv/audio/filter/af_scaletempo2_rust.c" "${MPV_DIR}/audio/filter/af_scaletempo2_rust.c"
cp "${ROOT_DIR}/mpv/input/ipc_mpvx.c" "${MPV_DIR}/input/ipc_mpvx.c"
cp "${ROOT_DIR}/mpv/player/seek_preview_native.h" "${MPV_DIR}/player/seek_preview_native.h"
cp "${ROOT_DIR}/mpv/player/seek_preview_native.c" "${MPV_DIR}/player/seek_preview_native.c"
cp "${ROOT_DIR}/mpv/meson_mpvx.build" "${MPV_DIR}/meson_mpvx.build"

if ! grep -q "meson_mpvx.build" "${MPV_DIR}/meson.build"; then
    git -C "${MPV_DIR}" apply "${ROOT_DIR}/mpv/mpvx_meson.patch" || {
        echo "Note: Apply mpv/mpvx_meson.patch manually if upstream meson.build has diverged."
    }
fi

echo "[4/4] Configuring and compiling mpv + libmpv with Meson..."
meson setup "${BUILD_DIR}" "${MPV_DIR}" \
    -Dlibmpv=true \
    -Dmpvx=enabled \
    -Dmpvx_libdir="${ROOT_DIR}/target/release" \
    -Dmpvx_incdir="${ROOT_DIR}/include" \
    --wipe || meson setup "${BUILD_DIR}" "${MPV_DIR}" \
    -Dlibmpv=true \
    -Dmpvx=enabled \
    -Dmpvx_libdir="${ROOT_DIR}/target/release" \
    -Dmpvx_incdir="${ROOT_DIR}/include"

ninja -C "${BUILD_DIR}"
echo "Build complete: ${BUILD_DIR}/mpv"
