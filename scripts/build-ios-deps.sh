#!/usr/bin/env bash
# Cross-compile static iOS dependencies (freetype, fribidi, harfbuzz, libass, ffmpeg)
# for building a complete, unified libmpv.a + libmpvx_core.a XCFramework.
set -euo pipefail

SLICE="${1:?Usage: $0 <aarch64-apple-ios|aarch64-apple-ios-sim|x86_64-apple-ios> <prefix_dir>}"
PREFIX="$(mkdir -p "$2" && cd "$2" && pwd)"
IOS_MIN="15.0"

if [ -f "$PREFIX/.deps-complete-v1" ]; then
  echo "[CACHE HIT] iOS deps already built in $PREFIX"
  exit 0
fi

case "$SLICE" in
  aarch64-apple-ios)
    SDK_NAME="iphoneos"
    ARCH="arm64"
    AUTOTOOLS_HOST="aarch64-apple-darwin"
    FF_ARCH="arm64"
    MESON_CPU_FAMILY="aarch64"
    MESON_CPU="arm64"
    MIN_FLAG="-mios-version-min=${IOS_MIN}"
    FF_EXTRA="--enable-neon"
    ;;
  aarch64-apple-ios-sim)
    SDK_NAME="iphonesimulator"
    ARCH="arm64"
    AUTOTOOLS_HOST="aarch64-apple-darwin"
    FF_ARCH="arm64"
    MESON_CPU_FAMILY="aarch64"
    MESON_CPU="arm64"
    MIN_FLAG="-mios-simulator-version-min=${IOS_MIN}"
    FF_EXTRA="--enable-neon"
    ;;
  x86_64-apple-ios)
    SDK_NAME="iphonesimulator"
    ARCH="x86_64"
    AUTOTOOLS_HOST="x86_64-apple-darwin"
    FF_ARCH="x86_64"
    MESON_CPU_FAMILY="x86_64"
    MESON_CPU="x86_64"
    MIN_FLAG="-mios-simulator-version-min=${IOS_MIN}"
    FF_EXTRA="--disable-x86asm"
    ;;
  *)
    echo "Unsupported iOS slice: $SLICE" >&2
    exit 1
    ;;
esac

SDK_PATH="$(xcrun --sdk "$SDK_NAME" --show-sdk-path)"
CLANG="$(xcrun --sdk "$SDK_NAME" --find clang)"
CLANGXX="$(xcrun --sdk "$SDK_NAME" --find clang++)"
AR="$(xcrun --sdk "$SDK_NAME" --find ar)"
RANLIB="$(xcrun --sdk "$SDK_NAME" --find ranlib)"
STRIP="$(xcrun --sdk "$SDK_NAME" --find strip)"
NPROC="$(sysctl -n hw.ncpu 2>/dev/null || echo 4)"

COMMON_FLAGS="-arch ${ARCH} -isysroot ${SDK_PATH} ${MIN_FLAG} -O2 -fPIC"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

CROSS_FILE="$WORK/ios-deps-cross.txt"
cat > "$CROSS_FILE" <<EOF
[binaries]
c = '${CLANG}'
cpp = '${CLANGXX}'
objc = '${CLANG}'
ar = '${AR}'
strip = '${STRIP}'
pkg-config = 'pkg-config'

[built-in options]
c_args = ['-arch', '${ARCH}', '-isysroot', '${SDK_PATH}', '${MIN_FLAG}', '-O2', '-fPIC']
cpp_args = ['-arch', '${ARCH}', '-isysroot', '${SDK_PATH}', '${MIN_FLAG}', '-O2', '-fPIC']
objc_args = ['-arch', '${ARCH}', '-isysroot', '${SDK_PATH}', '${MIN_FLAG}', '-O2', '-fPIC']
c_link_args = ['-arch', '${ARCH}', '-isysroot', '${SDK_PATH}', '${MIN_FLAG}']
cpp_link_args = ['-arch', '${ARCH}', '-isysroot', '${SDK_PATH}', '${MIN_FLAG}']
objc_link_args = ['-arch', '${ARCH}', '-isysroot', '${SDK_PATH}', '${MIN_FLAG}']
default_library = 'static'
buildtype = 'release'

[properties]
pkg_config_libdir = '${PREFIX}/lib/pkgconfig'
sys_root = '${SDK_PATH}'

[host_machine]
system = 'darwin'
cpu_family = '${MESON_CPU_FAMILY}'
cpu = '${MESON_CPU}'
endian = 'little'
EOF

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

# 1. FreeType
download_extract "https://download.savannah.gnu.org/releases/freetype/freetype-2.13.3.tar.xz" freetype
meson setup "$WORK/freetype/build" "$WORK/freetype" \
  --cross-file "$CROSS_FILE" \
  --prefix="$PREFIX" \
  -Dzlib=system -Dbzip2=disabled -Dpng=disabled -Dharfbuzz=disabled -Dbrotli=disabled -Dtests=disabled
ninja -C "$WORK/freetype/build" -j "$NPROC" install

# 2. FriBidi
download_extract "https://github.com/fribidi/fribidi/releases/download/v1.0.16/fribidi-1.0.16.tar.xz" fribidi
meson setup "$WORK/fribidi/build" "$WORK/fribidi" \
  --cross-file "$CROSS_FILE" \
  --prefix="$PREFIX" \
  -Ddocs=false -Dtests=false -Dbin=false
ninja -C "$WORK/fribidi/build" -j "$NPROC" install

# 3. HarfBuzz
download_extract "https://github.com/harfbuzz/harfbuzz/releases/download/10.2.0/harfbuzz-10.2.0.tar.xz" harfbuzz
meson setup "$WORK/harfbuzz/build" "$WORK/harfbuzz" \
  --cross-file "$CROSS_FILE" \
  --prefix="$PREFIX" \
  -Dtests=disabled -Ddocs=disabled -Dbenchmarks=disabled \
  -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dicu=disabled \
  -Dgraphite2=disabled -Dutilities=disabled -Dfreetype=enabled
ninja -C "$WORK/harfbuzz/build" -j "$NPROC" install

# 4. libass 0.17.4 (autotools)
download_extract "https://github.com/libass/libass/releases/download/0.17.4/libass-0.17.4.tar.xz" libass
(
  cd "$WORK/libass"
  CC="$CLANG" CXX="$CLANGXX" AR="$AR" RANLIB="$RANLIB" STRIP="$STRIP" \
  CFLAGS="$COMMON_FLAGS -I${PREFIX}/include" \
  LDFLAGS="$COMMON_FLAGS -L${PREFIX}/lib" \
  ./configure \
    --host="$AUTOTOOLS_HOST" \
    --prefix="$PREFIX" \
    --enable-static --disable-shared \
    --disable-fontconfig --enable-coretext --disable-require-system-font-provider \
    --disable-libunibreak --disable-asm
  make -j "$NPROC"
  make install
)

# 5. FFmpeg 7.1.1 (static, VideoToolbox + AudioToolbox enabled)
download_extract "https://ffmpeg.org/releases/ffmpeg-7.1.1.tar.xz" ffmpeg
(
  cd "$WORK/ffmpeg"
  ./configure \
    --prefix="$PREFIX" \
    --enable-cross-compile \
    --target-os=darwin \
    --arch="$FF_ARCH" \
    --cc="$CLANG" \
    --cxx="$CLANGXX" \
    --ar="$AR" \
    --ranlib="$RANLIB" \
    --strip="$STRIP" \
    --sysroot="$SDK_PATH" \
    --extra-cflags="$COMMON_FLAGS" \
    --extra-ldflags="$COMMON_FLAGS" \
    --enable-static \
    --disable-shared \
    --enable-pic \
    --disable-programs \
    --disable-doc \
    --disable-debug \
    --disable-avdevice \
    --disable-vulkan \
    --disable-appkit \
    --disable-avfoundation \
    --disable-coreimage \
    --enable-zlib \
    --enable-bzlib \
    --enable-videotoolbox \
    --enable-audiotoolbox \
    $FF_EXTRA
  make -j "$NPROC"
  make install
)

touch "$PREFIX/.deps-complete-v1"
echo "[OK] iOS static deps installed to $PREFIX"
ls -lh "$PREFIX/lib/"*.a
