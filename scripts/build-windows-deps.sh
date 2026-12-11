#!/usr/bin/env bash
# Build static Windows dependencies (zlib, lua 5.2, freetype, fribidi, harfbuzz, libass, ffmpeg)
# in MSYS2 (UCRT64 or CLANGARM64) so mpv.exe and libmpv-2.dll ship as clean single-file binaries
# with zero loose MSYS2 DLLs (matching official mpv Windows releases).
set -euo pipefail

ARCH="${1:?Usage: $0 <x86_64|arm64> <prefix_dir>}"
PREFIX="$(mkdir -p "$2" && cd "$2" && pwd)"

if [ -f "$PREFIX/.deps-complete-v1" ]; then
  echo "[CACHE HIT] Windows static deps already built in $PREFIX"
  exit 0
fi

case "$ARCH" in
  x86_64)
    CC="gcc"
    CXX="g++"
    AR="ar"
    RANLIB="ranlib"
    STRIP="strip"
    FF_ARCH="x86_64"
    FF_EXTRA=""
    AUTOTOOLS_HOST="x86_64-w64-mingw32"
    ;;
  arm64)
    CC="clang"
    CXX="clang++"
    AR="llvm-ar"
    RANLIB="llvm-ranlib"
    STRIP="llvm-strip"
    FF_ARCH="aarch64"
    FF_EXTRA="--enable-neon"
    AUTOTOOLS_HOST="aarch64-w64-mingw32"
    ;;
  *)
    echo "Unsupported Windows arch: $ARCH" >&2
    exit 1
    ;;
esac

NPROC="$(nproc 2>/dev/null || echo 4)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$PREFIX/include" "$PREFIX/lib/pkgconfig"

export CC CXX AR RANLIB STRIP
export PKG_CONFIG_LIBDIR="${PREFIX}/lib/pkgconfig"
export PKG_CONFIG_PATH="${PREFIX}/lib/pkgconfig"

download_extract() {
  local url="$1" dir="$2"
  echo "=== Downloading $(basename "$url") ==="
  curl -fsSL --retry 3 "$url" -o "$WORK/archive.tar"
  mkdir -p "$WORK/$dir"
  tar -xf "$WORK/archive.tar" -C "$WORK/$dir" --strip-components=1
  rm -f "$WORK/archive.tar"
}

# 1. Static zlib 1.3.1 (direct compile: fast, identical on GCC & Clang)
download_extract "https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.xz" zlib
(
  cd "$WORK/zlib"
  ZSRCS=(adler32.c compress.c crc32.c deflate.c gzclose.c gzlib.c gzread.c gzwrite.c infback.c inffast.c inflate.c inftrees.c trees.c uncompr.c zutil.c)
  for s in "${ZSRCS[@]}"; do
    "$CC" -O2 -c "$s" -o "${s%.c}.o"
  done
  "$AR" rcs "$PREFIX/lib/libz.a" "${ZSRCS[@]/%.c/.o}"
  "$RANLIB" "$PREFIX/lib/libz.a"
  cp zlib.h zconf.h "$PREFIX/include/"
  cat > "$PREFIX/lib/pkgconfig/zlib.pc" <<EOF
prefix=${PREFIX}
exec_prefix=\${prefix}
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: zlib
Description: zlib compression library
Version: 1.3.1
Libs: -L\${libdir} -lz
Cflags: -I\${includedir}
EOF
)

# 2. Static Lua 5.2.4 (enables built-in mpv OSC, stats.lua, console.lua with zero DLLs)
download_extract "https://www.lua.org/ftp/lua-5.2.4.tar.gz" lua
(
  cd "$WORK/lua/src"
  LOBJS=()
  for s in *.c; do
    case "$s" in
      lua.c|luac.c) continue ;;
    esac
    "$CC" -O2 -c "$s" -o "${s%.c}.o"
    LOBJS+=("${s%.c}.o")
  done
  "$AR" rcs "$PREFIX/lib/liblua52.a" "${LOBJS[@]}"
  "$RANLIB" "$PREFIX/lib/liblua52.a"
  mkdir -p "$PREFIX/include/lua5.2"
  cp lua.h luaconf.h lualib.h lauxlib.h lua.hpp "$PREFIX/include/lua5.2/"
  cat > "$PREFIX/lib/pkgconfig/lua52.pc" <<EOF
prefix=${PREFIX}
exec_prefix=\${prefix}
libdir=\${prefix}/lib
includedir=\${prefix}/include/lua5.2

Name: Lua
Description: Lua 5.2 language engine
Version: 5.2.4
Libs: -L\${libdir} -llua52 -lm
Cflags: -I\${includedir}
EOF
)

# 3. Static FreeType 2.13.3
download_extract "https://download.savannah.gnu.org/releases/freetype/freetype-2.13.3.tar.xz" freetype
meson setup "$WORK/freetype/build" "$WORK/freetype" \
  --prefix="$PREFIX" \
  --default-library=static \
  --buildtype=release \
  -Dzlib=system -Dbzip2=disabled -Dpng=disabled -Dharfbuzz=disabled -Dbrotli=disabled -Dtests=disabled
ninja -C "$WORK/freetype/build" -j "$NPROC" install

# 4. Static FriBidi 1.0.16
download_extract "https://github.com/fribidi/fribidi/releases/download/v1.0.16/fribidi-1.0.16.tar.xz" fribidi
meson setup "$WORK/fribidi/build" "$WORK/fribidi" \
  --prefix="$PREFIX" \
  --default-library=static \
  --buildtype=release \
  -Ddocs=false -Dtests=false -Dbin=false
ninja -C "$WORK/fribidi/build" -j "$NPROC" install

# 5. Static HarfBuzz 10.2.0
download_extract "https://github.com/harfbuzz/harfbuzz/releases/download/10.2.0/harfbuzz-10.2.0.tar.xz" harfbuzz
meson setup "$WORK/harfbuzz/build" "$WORK/harfbuzz" \
  --prefix="$PREFIX" \
  --default-library=static \
  --buildtype=release \
  -Dtests=disabled -Ddocs=disabled -Dbenchmark=disabled \
  -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dicu=disabled \
  -Dgraphite2=disabled -Dutilities=disabled -Dfreetype=enabled
ninja -C "$WORK/harfbuzz/build" -j "$NPROC" install

# 6. Static libass 0.17.4 (DirectWrite native Windows font provider, zero fontconfig DLLs)
download_extract "https://github.com/libass/libass/releases/download/0.17.4/libass-0.17.4.tar.xz" libass
(
  cd "$WORK/libass"
  CFLAGS="-O2 -I${PREFIX}/include" \
  LDFLAGS="-L${PREFIX}/lib" \
  ./configure \
    --host="$AUTOTOOLS_HOST" \
    --prefix="$PREFIX" \
    --enable-static --disable-shared \
    --disable-fontconfig --enable-directwrite --disable-require-system-font-provider \
    --disable-libunibreak --disable-asm
  make -j "$NPROC"
  make install
)

# 7. Static FFmpeg 7.1.1 (player-focused: all decoders/demuxers + D3D11VA/DXVA2, zero bloated software encoders)
download_extract "https://ffmpeg.org/releases/ffmpeg-7.1.1.tar.xz" ffmpeg
(
  cd "$WORK/ffmpeg"
  ./configure \
    --prefix="$PREFIX" \
    --target-os=mingw32 \
    --arch="$FF_ARCH" \
    --cc="$CC" \
    --cxx="$CXX" \
    --ar="$AR" \
    --ranlib="$RANLIB" \
    --strip="$STRIP" \
    --extra-cflags="-O2 -I${PREFIX}/include" \
    --extra-ldflags="-L${PREFIX}/lib" \
    --enable-static \
    --disable-shared \
    --disable-programs \
    --disable-doc \
    --disable-debug \
    --disable-avdevice \
    --disable-vulkan \
    --enable-zlib \
    --enable-d3d11va \
    --enable-dxva2 \
    $FF_EXTRA
  make -j "$NPROC"
  make install
)

touch "$PREFIX/.deps-complete-v1"
echo "[OK] Windows static deps installed to $PREFIX"
ls -lh "$PREFIX/lib/"*.a
