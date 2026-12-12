#!/usr/bin/env bash
# Cross-compile static Android dependencies (freetype, fribidi, harfbuzz, libass,
# dav1d, uchardet, lua 5.2, mbedtls 3.6, libxml2 2.14, ffmpeg 7.1) for building a
# full mpv-android-parity libmpv.so with libmpvx_core.a baked in.
set -euo pipefail

ABI="${1:?Usage: $0 <arm64-v8a|armeabi-v7a|x86_64> <ndk_home> <prefix_dir>}"
NDK_HOME="${2:?Missing NDK_HOME}"
PREFIX="$(mkdir -p "$3" && cd "$3" && pwd)"

if [ -f "$PREFIX/.deps-complete-v3" ]; then
  echo "[CACHE HIT] Android deps already built in $PREFIX"
  exit 0
fi

NDK_BIN="${NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/bin"
API_LEVEL=24

case "$ABI" in
  arm64-v8a)
    NDK_TRIPLE="aarch64-linux-android${API_LEVEL}"
    AUTOTOOLS_HOST="aarch64-linux-android"
    FF_ARCH="aarch64"
    MESON_CPU_FAMILY="aarch64"
    MESON_CPU="aarch64"
    EXTRA_CFLAGS="-O2 -fPIC"
    FF_EXTRA="--enable-neon"
    DAV1D_ASM="true"
    ;;
  armeabi-v7a)
    NDK_TRIPLE="armv7a-linux-androideabi${API_LEVEL}"
    AUTOTOOLS_HOST="arm-linux-androideabi"
    FF_ARCH="arm"
    MESON_CPU_FAMILY="arm"
    MESON_CPU="armv7-a"
    EXTRA_CFLAGS="-O2 -fPIC -march=armv7-a -mfloat-abi=softfp -mfpu=neon"
    FF_EXTRA="--enable-neon --enable-thumb"
    DAV1D_ASM="true"
    ;;
  x86_64)
    NDK_TRIPLE="x86_64-linux-android${API_LEVEL}"
    AUTOTOOLS_HOST="x86_64-linux-android"
    FF_ARCH="x86_64"
    MESON_CPU_FAMILY="x86_64"
    MESON_CPU="x86_64"
    EXTRA_CFLAGS="-O2 -fPIC"
    FF_EXTRA="--disable-x86asm"
    DAV1D_ASM="false"
    ;;
  *)
    echo "Unsupported ABI: $ABI" >&2
    exit 1
    ;;
esac

CC="${NDK_BIN}/${NDK_TRIPLE}-clang"
CXX="${NDK_BIN}/${NDK_TRIPLE}-clang++"
AR="${NDK_BIN}/llvm-ar"
RANLIB="${NDK_BIN}/llvm-ranlib"
STRIP="${NDK_BIN}/llvm-strip"
NM="${NDK_BIN}/llvm-nm"
NPROC="$(nproc 2>/dev/null || echo 4)"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

CROSS_FILE="$WORK/android-deps-cross.txt"
cat > "$CROSS_FILE" <<EOF
[binaries]
c = '${CC}'
cpp = '${CXX}'
ar = '${AR}'
strip = '${STRIP}'
pkg-config = 'pkg-config'

[built-in options]
c_args = ['-O2', '-fPIC']
cpp_args = ['-O2', '-fPIC']
default_library = 'static'
buildtype = 'release'

[properties]
pkg_config_libdir = '${PREFIX}/lib/pkgconfig'

[host_machine]
system = 'android'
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
  -Dtests=disabled -Ddocs=disabled -Dbenchmark=disabled \
  -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dicu=disabled \
  -Dgraphite2=disabled -Dutilities=disabled -Dfreetype=enabled
ninja -C "$WORK/harfbuzz/build" -j "$NPROC" install

# 4. libass 0.17.4 (autotools)
download_extract "https://github.com/libass/libass/releases/download/0.17.4/libass-0.17.4.tar.xz" libass
(
  cd "$WORK/libass"
  CC="$CC" CXX="$CXX" AR="$AR" RANLIB="$RANLIB" STRIP="$STRIP" \
  CFLAGS="$EXTRA_CFLAGS -I${PREFIX}/include" \
  LDFLAGS="-L${PREFIX}/lib" \
  ./configure \
    --host="$AUTOTOOLS_HOST" \
    --prefix="$PREFIX" \
    --enable-static --disable-shared \
    --disable-fontconfig --disable-require-system-font-provider \
    --disable-libunibreak --disable-asm
  make -j "$NPROC"
  make install
)

# 5. dav1d 1.5.1 (fast software AV1 decoder)
download_extract "https://downloads.videolan.org/pub/videolan/dav1d/1.5.1/dav1d-1.5.1.tar.xz" dav1d
meson setup "$WORK/dav1d/build" "$WORK/dav1d" \
  --cross-file "$CROSS_FILE" \
  --prefix="$PREFIX" \
  -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false \
  -Denable_asm="$DAV1D_ASM"
ninja -C "$WORK/dav1d/build" -j "$NPROC" install

# 6. uchardet 0.0.8 (subtitle encoding auto-detection)
download_extract "https://www.freedesktop.org/software/uchardet/releases/uchardet-0.0.8.tar.xz" uchardet
cmake -S "$WORK/uchardet" -B "$WORK/uchardet/build" -G Ninja \
  -DCMAKE_TOOLCHAIN_FILE="${NDK_HOME}/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI="$ABI" \
  -DANDROID_PLATFORM="android-${API_LEVEL}" \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" \
  -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
  -DBUILD_SHARED_LIBS=OFF -DBUILD_BINARY=OFF
ninja -C "$WORK/uchardet/build" -j "$NPROC" install

# 7. Lua 5.2.4 (mpv-android parity for user .lua scripts)
download_extract "https://www.lua.org/ftp/lua-5.2.4.tar.gz" lua
(
  cd "$WORK/lua"
  LUA_MYCFLAGS="-fPIC -Dgetlocaledecpoint\\(\\)=\\(46\\) -Dlua_fseek"
  make CC="$CC" AR="$AR rc" RANLIB="$RANLIB" \
    MYCFLAGS="$LUA_MYCFLAGS" \
    PLAT=linux LUA_T= LUAC_T= -j "$NPROC"
  make INSTALL_TOP="$PREFIX" TO_BIN=/dev/null install
  mkdir -p "$PREFIX/lib/pkgconfig"
  make INSTALL_TOP="$PREFIX" pc > "$PREFIX/lib/pkgconfig/lua.pc"
  cat >> "$PREFIX/lib/pkgconfig/lua.pc" <<'LUAEOF'
Name: Lua
Description: Lua 5.2 scripting engine
Version: ${version}
Libs: -L${libdir} -llua
Cflags: -I${includedir}
LUAEOF
)

# 8. mbedTLS 3.6.8 (matches mpv-android for NDK r30; HTTPS/TLS for FFmpeg HLS/DASH/RTMPS)
download_extract "https://github.com/Mbed-TLS/mbedtls/releases/download/mbedtls-3.6.8/mbedtls-3.6.8.tar.bz2" mbedtls
(
  cd "$WORK/mbedtls"
  python3 scripts/config.py set MBEDTLS_THREADING_C
  python3 scripts/config.py set MBEDTLS_THREADING_PTHREAD
  python3 scripts/config.py set MBEDTLS_PLATFORM_DEV_RANDOM '"/dev/urandom"'
)
cmake -S "$WORK/mbedtls" -B "$WORK/mbedtls/build" -G Ninja \
  -DCMAKE_TOOLCHAIN_FILE="${NDK_HOME}/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI="$ABI" \
  -DANDROID_PLATFORM="android-${API_LEVEL}" \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" \
  -DCMAKE_C_FLAGS="-fPIC" \
  -DMBEDTLS_FATAL_WARNINGS=OFF \
  -DENABLE_TESTING=OFF \
  -DENABLE_PROGRAMS=OFF \
  -DUSE_STATIC_MBEDTLS_LIBRARY=ON \
  -DUSE_SHARED_MBEDTLS_LIBRARY=OFF
ninja -C "$WORK/mbedtls/build" -j "$NPROC" install

# 9. libxml2 2.15.4 (exact mpv-android version; DASH .mpd manifest parsing in FFmpeg)
download_extract "https://download.gnome.org/sources/libxml2/2.15/libxml2-2.15.4.tar.xz" libxml2
meson setup "$WORK/libxml2/build" "$WORK/libxml2" \
  --cross-file "$CROSS_FILE" \
  --prefix="$PREFIX" \
  --libdir=lib \
  -Dminimum=true \
  -Dpush=enabled \
  -Dreader=enabled \
  -Dsax1=enabled \
  -Diso8859x=enabled \
  -Dpattern=enabled \
  -Dpython=disabled \
  -Diconv=disabled
ninja -C "$WORK/libxml2/build" -j "$NPROC" install

# 10. FFmpeg 7.1.1 (static, PIC, GPLv3 + MediaCodec + JNI + mbedTLS + libxml2 + libdav1d)
download_extract "https://ffmpeg.org/releases/ffmpeg-7.1.1.tar.xz" ffmpeg
(
  cd "$WORK/ffmpeg"
  ./configure \
    --prefix="$PREFIX" \
    --pkg-config-flags="--static" \
    --enable-cross-compile \
    --target-os=android \
    --arch="$FF_ARCH" \
    --cc="$CC" \
    --cxx="$CXX" \
    --ar="$AR" \
    --ranlib="$RANLIB" \
    --strip="$STRIP" \
    --nm="$NM" \
    --extra-cflags="$EXTRA_CFLAGS -I${PREFIX}/include" \
    --extra-ldflags="-L${PREFIX}/lib" \
    --enable-static \
    --disable-shared \
    --enable-pic \
    --enable-gpl \
    --enable-version3 \
    --disable-programs \
    --disable-doc \
    --disable-debug \
    --disable-avdevice \
    --disable-symver \
    --disable-vulkan \
    --enable-zlib \
    --enable-jni \
    --enable-mediacodec \
    --enable-mbedtls \
    --enable-libxml2 \
    --enable-libdav1d \
    $FF_EXTRA
  make -j "$NPROC"
  make install
)

touch "$PREFIX/.deps-complete-v3"
echo "[OK] Android static deps installed to $PREFIX"
ls -lh "$PREFIX/lib/"*.a
