#!/usr/bin/env bash
# build-windows-deps.sh -- Build static C dependencies (FFmpeg + libass stack)
# for self-contained single-DLL libmpv-2.dll on Windows (clang64 / clangarm64).

set -euo pipefail

PREFIX=""
ARCH="x86_64"

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) PREFIX="$2"; shift 2 ;;
    --arch)   ARCH="$2"; shift 2 ;;
    -h|--help)
      echo "Usage: $0 --prefix <dir> [--arch x86_64|aarch64]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

if [ -z "$PREFIX" ]; then
  echo "Error: --prefix is required" >&2
  exit 1
fi

if [ -f "$PREFIX/.deps-built-v1" ]; then
  echo "Cached static Windows deps already present in $PREFIX"
  exit 0
fi

PREFIX="$(cd "$(dirname "$PREFIX")" && pwd)/$(basename "$PREFIX")"
mkdir -p "$PREFIX/lib/pkgconfig" "$PREFIX/include"

WORKDIR="${RUNNER_TEMP:-/tmp}/win-deps-src-${ARCH}"
rm -rf "$WORKDIR"
mkdir -p "$WORKDIR"
cd "$WORKDIR"

NPROC="$(nproc 2>/dev/null || echo 4)"

export CC=clang
export CXX=clang++
export AR=llvm-ar
export RANLIB=llvm-ranlib
export NM=llvm-nm
export STRIP=llvm-strip
export PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig"
export CFLAGS="-O3 -ffunction-sections -fdata-sections -I$PREFIX/include"
export CXXFLAGS="-O3 -ffunction-sections -fdata-sections -I$PREFIX/include"
export LDFLAGS="-L$PREFIX/lib"

ZLIB_VERSION="1.3.1"
FREETYPE_VERSION="2.13.3"
FRIBIDI_VERSION="1.0.16"
HARFBUZZ_VERSION="10.4.0"
LIBUNIBREAK_VERSION="6.1"
LIBASS_VERSION="0.17.3"
DAV1D_VERSION="1.5.1"
LCMS2_VERSION="2.16"
LIBJPEG_TURBO_VERSION="3.1.0"
UCHARDET_VERSION="0.0.8"
MUJS_VERSION="1.3.5"
LUA_VERSION="5.2.4"
NVCODEC_VERSION="12.2.72.0"
FFMPEG_VERSION="7.1.1"

fetch_tar() {
  local url="$1"
  local file="$2"
  if [ ! -f "$file" ]; then
    curl -fsSL --retry 3 --retry-delay 2 -o "$file" "$url"
  fi
  tar -xf "$file"
}

echo "==> [1/13] zlib $ZLIB_VERSION"
fetch_tar "https://github.com/madler/zlib/releases/download/v${ZLIB_VERSION}/zlib-${ZLIB_VERSION}.tar.gz" "zlib-${ZLIB_VERSION}.tar.gz"
cmake -S "zlib-${ZLIB_VERSION}" -B "zlib-${ZLIB_VERSION}/build" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" \
  -DCMAKE_C_FLAGS="-O3 -ffunction-sections -fdata-sections" \
  -DZLIB_BUILD_EXAMPLES=OFF
cmake --build "zlib-${ZLIB_VERSION}/build" -j"$NPROC"
cmake --install "zlib-${ZLIB_VERSION}/build"
rm -f "$PREFIX"/bin/libzlib*.dll "$PREFIX"/lib/libzlib*.dll.a
if [ -f "$PREFIX/lib/libzlibstatic.a" ] && [ ! -f "$PREFIX/lib/libz.a" ]; then
  cp -p "$PREFIX/lib/libzlibstatic.a" "$PREFIX/lib/libz.a"
fi
cat > "$PREFIX/lib/pkgconfig/zlib.pc" <<EOF
prefix=$PREFIX
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: zlib
Description: zlib compression library
Version: ${ZLIB_VERSION}
Libs: -L\${libdir} -lz
Cflags: -I\${includedir}
EOF

echo "==> [2/13] freetype $FREETYPE_VERSION"
fetch_tar "https://download.savannah.gnu.org/releases/freetype/freetype-${FREETYPE_VERSION}.tar.xz" "freetype-${FREETYPE_VERSION}.tar.xz"
meson setup "freetype-${FREETYPE_VERSION}/build" "freetype-${FREETYPE_VERSION}" \
  --prefix="$PREFIX" --libdir=lib --default-library=static --buildtype=release \
  -Dbrotli=disabled -Dbzip2=disabled -Dharfbuzz=disabled -Dpng=disabled -Dzlib=enabled
ninja -C "freetype-${FREETYPE_VERSION}/build" -j"$NPROC" install

echo "==> [3/13] fribidi $FRIBIDI_VERSION"
fetch_tar "https://github.com/fribidi/fribidi/releases/download/v${FRIBIDI_VERSION}/fribidi-${FRIBIDI_VERSION}.tar.xz" "fribidi-${FRIBIDI_VERSION}.tar.xz"
meson setup "fribidi-${FRIBIDI_VERSION}/build" "fribidi-${FRIBIDI_VERSION}" \
  --prefix="$PREFIX" --libdir=lib --default-library=static --buildtype=release \
  -Ddocs=false -Dtests=false -Dbin=false
ninja -C "fribidi-${FRIBIDI_VERSION}/build" -j"$NPROC" install

echo "==> [4/13] harfbuzz $HARFBUZZ_VERSION"
fetch_tar "https://github.com/harfbuzz/harfbuzz/releases/download/${HARFBUZZ_VERSION}/harfbuzz-${HARFBUZZ_VERSION}.tar.xz" "harfbuzz-${HARFBUZZ_VERSION}.tar.xz"
meson setup "harfbuzz-${HARFBUZZ_VERSION}/build" "harfbuzz-${HARFBUZZ_VERSION}" \
  --prefix="$PREFIX" --libdir=lib --default-library=static --buildtype=release \
  -Dtests=disabled -Ddocs=disabled -Dutilities=disabled -Ddirectwrite=enabled
ninja -C "harfbuzz-${HARFBUZZ_VERSION}/build" -j"$NPROC" install

echo "==> [5/13] libunibreak $LIBUNIBREAK_VERSION"
fetch_tar "https://github.com/adah1972/libunibreak/releases/download/libunibreak_6_1/libunibreak-${LIBUNIBREAK_VERSION}.tar.gz" "libunibreak-${LIBUNIBREAK_VERSION}.tar.gz"
(
  cd "libunibreak-${LIBUNIBREAK_VERSION}"
  ./configure --prefix="$PREFIX" --enable-static --disable-shared
  make -j"$NPROC"
  make install
)

echo "==> [6/13] libass $LIBASS_VERSION"
fetch_tar "https://github.com/libass/libass/releases/download/${LIBASS_VERSION}/libass-${LIBASS_VERSION}.tar.xz" "libass-${LIBASS_VERSION}.tar.xz"
meson setup "libass-${LIBASS_VERSION}/build" "libass-${LIBASS_VERSION}" \
  --prefix="$PREFIX" --libdir=lib --default-library=static --buildtype=release \
  -Dasm=disabled -Dlibunibreak=enabled -Dfontconfig=disabled -Ddirectwrite=enabled
ninja -C "libass-${LIBASS_VERSION}/build" -j"$NPROC" install

echo "==> [7/13] dav1d $DAV1D_VERSION"
fetch_tar "https://code.videolan.org/videolan/dav1d/-/archive/${DAV1D_VERSION}/dav1d-${DAV1D_VERSION}.tar.gz" "dav1d-${DAV1D_VERSION}.tar.gz"
meson setup "dav1d-${DAV1D_VERSION}/build" "dav1d-${DAV1D_VERSION}" \
  --prefix="$PREFIX" --libdir=lib --default-library=static --buildtype=release \
  -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false -Denable_asm=true
ninja -C "dav1d-${DAV1D_VERSION}/build" -j"$NPROC" install

echo "==> [8/13] lcms2 $LCMS2_VERSION"
fetch_tar "https://github.com/mm2/Little-CMS/releases/download/lcms${LCMS2_VERSION}/lcms2-${LCMS2_VERSION}.tar.gz" "lcms2-${LCMS2_VERSION}.tar.gz"
meson setup "lcms2-${LCMS2_VERSION}/build" "lcms2-${LCMS2_VERSION}" \
  --prefix="$PREFIX" --libdir=lib --default-library=static --buildtype=release
ninja -C "lcms2-${LCMS2_VERSION}/build" -j"$NPROC" install

echo "==> [9/13] libjpeg-turbo $LIBJPEG_TURBO_VERSION"
fetch_tar "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/${LIBJPEG_TURBO_VERSION}/libjpeg-turbo-${LIBJPEG_TURBO_VERSION}.tar.gz" "libjpeg-turbo-${LIBJPEG_TURBO_VERSION}.tar.gz"
cmake -S "libjpeg-turbo-${LIBJPEG_TURBO_VERSION}" -B "libjpeg-turbo-${LIBJPEG_TURBO_VERSION}/build" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" \
  -DCMAKE_INSTALL_LIBDIR=lib \
  -DENABLE_SHARED=OFF \
  -DENABLE_STATIC=ON \
  -DWITH_TURBOJPEG=OFF
cmake --build "libjpeg-turbo-${LIBJPEG_TURBO_VERSION}/build" -j"$NPROC"
cmake --install "libjpeg-turbo-${LIBJPEG_TURBO_VERSION}/build"

echo "==> [10/13] uchardet $UCHARDET_VERSION"
fetch_tar "https://www.freedesktop.org/software/uchardet/releases/uchardet-${UCHARDET_VERSION}.tar.xz" "uchardet-${UCHARDET_VERSION}.tar.xz"
cmake -S "uchardet-${UCHARDET_VERSION}" -B "uchardet-${UCHARDET_VERSION}/build" -G Ninja \
  -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" \
  -DCMAKE_INSTALL_LIBDIR=lib \
  -DBUILD_SHARED_LIBS=OFF \
  -DBUILD_STATIC=ON \
  -DBUILD_BINARY=OFF
cmake --build "uchardet-${UCHARDET_VERSION}/build" -j"$NPROC"
cmake --install "uchardet-${UCHARDET_VERSION}/build"
if [ -f "$PREFIX/lib/pkgconfig/uchardet.pc" ]; then
  sed -i 's/-lstdc++/-lc++/g' "$PREFIX/lib/pkgconfig/uchardet.pc"
  if ! grep -q -- '-lc++' "$PREFIX/lib/pkgconfig/uchardet.pc"; then
    if grep -q '^Libs\.private:' "$PREFIX/lib/pkgconfig/uchardet.pc"; then
      sed -i 's/^Libs\.private:.*/& -lc++/' "$PREFIX/lib/pkgconfig/uchardet.pc"
    else
      printf '\nLibs.private: -lc++\n' >> "$PREFIX/lib/pkgconfig/uchardet.pc"
    fi
  fi
fi

echo "==> [11/13] lua $LUA_VERSION"
fetch_tar "https://www.lua.org/ftp/lua-${LUA_VERSION}.tar.gz" "lua-${LUA_VERSION}.tar.gz"
(
  cd "lua-${LUA_VERSION}/src"
  make -j"$NPROC" CC="$CC" AR="$AR rcu" RANLIB="$RANLIB" MYCFLAGS="-O3 -ffunction-sections -fdata-sections" liblua.a
  mkdir -p "$PREFIX/include/lua5.2"
  cp -p lua.h luaconf.h lualib.h lauxlib.h "$PREFIX/include/lua5.2/"
  cp -p liblua.a "$PREFIX/lib/"
)
cat > "$PREFIX/lib/pkgconfig/lua52.pc" <<EOF
prefix=$PREFIX
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include/lua5.2

Name: Lua
Description: Lua 5.2
Version: ${LUA_VERSION}
Libs: -L\${libdir} -llua -lm
Cflags: -I\${includedir}
EOF

echo "==> [12/13] mujs $MUJS_VERSION"
fetch_tar "https://mujs.com/downloads/mujs-${MUJS_VERSION}.tar.gz" "mujs-${MUJS_VERSION}.tar.gz"
(
  cd "mujs-${MUJS_VERSION}"
  make -j"$NPROC" CC="$CC" AR="$AR" CFLAGS="-O3 -ffunction-sections -fdata-sections -I." build/release/libmujs.a
  "$RANLIB" build/release/libmujs.a
  cp -p mujs.h "$PREFIX/include/"
  cp -p build/release/libmujs.a "$PREFIX/lib/"
)
cat > "$PREFIX/lib/pkgconfig/mujs.pc" <<EOF
prefix=$PREFIX
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: mujs
Description: MuJS embeddable Javascript interpreter
Version: ${MUJS_VERSION}
Libs: -L\${libdir} -lmujs -lm
Cflags: -I\${includedir}
EOF

echo "==> [13/13] nv-codec-headers $NVCODEC_VERSION + ffmpeg $FFMPEG_VERSION"
fetch_tar "https://github.com/FFmpeg/nv-codec-headers/releases/download/n${NVCODEC_VERSION}/nv-codec-headers-${NVCODEC_VERSION}.tar.gz" "nv-codec-headers-${NVCODEC_VERSION}.tar.gz"
make -C "nv-codec-headers-${NVCODEC_VERSION}" install PREFIX="$PREFIX"

fetch_tar "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz" "ffmpeg-${FFMPEG_VERSION}.tar.xz"
mkdir -p ffmpeg-build
(
  cd ffmpeg-build
  EXTRA_FF_ARGS=()
  if [ "$ARCH" = "x86_64" ]; then
    EXTRA_FF_ARGS+=(--arch=x86_64 --enable-nvdec --enable-cuvid)
  else
    EXTRA_FF_ARGS+=(--arch=aarch64 --disable-nvdec --disable-cuvid)
  fi
  "../ffmpeg-${FFMPEG_VERSION}/configure" \
    --prefix="$PREFIX" \
    --cc="$CC" \
    --cxx="$CXX" \
    --ar="$AR" \
    --ranlib="$RANLIB" \
    --nm="$NM" \
    --strip="$STRIP" \
    --pkg-config=pkg-config \
    --pkg-config-flags="--static" \
    --enable-static \
    --disable-shared \
    --disable-doc \
    --disable-programs \
    --enable-gpl \
    --enable-version3 \
    --enable-schannel \
    --enable-d3d11va \
    --enable-dxva2 \
    --enable-libdav1d \
    --disable-encoders \
    --disable-muxers \
    --disable-devices \
    --disable-outdevs \
    "${EXTRA_FF_ARGS[@]}" \
    --extra-cflags="-I$PREFIX/include -O3 -ffunction-sections -fdata-sections" \
    --extra-ldflags="-L$PREFIX/lib"
  make -j"$NPROC"
  make install
)

# Remove any accidental .la files so pkg-config / meson stays purely static
rm -f "$PREFIX"/lib/*.la
touch "$PREFIX/.deps-built-v1"
rm -rf "$WORKDIR"
echo "Static Windows dependencies built cleanly in $PREFIX"
