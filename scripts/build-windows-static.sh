#!/usr/bin/env bash
# Run from the repository root in the FFmpeg-Builds Windows GPL image.
set -euo pipefail

: "${FFBUILD_PREFIX:?Use a Windows FFmpeg-Builds container}"
: "${FFBUILD_RUST_TARGET:?Missing Windows Rust target}"

root="$PWD"
build="$root/mpv/build"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
jobs="${MPVX_BUILD_JOBS:-$(nproc)}"
section_flags="-ffunction-sections -fdata-sections"

fetch() {
    local url="$1"
    local tarball="$work/${url##*/}"
    curl -fsSL --retry 4 -o "$tarball" "$url"
    tar -xf "$tarball" -C "$work"
}

cmake_static() {
    local source="$1"
    shift
    cmake -S "$work/$source" -B "$work/$source/build" -G Ninja \
        -DCMAKE_TOOLCHAIN_FILE="$FFBUILD_CMAKE_TOOLCHAIN" \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$FFBUILD_PREFIX" \
        -DCMAKE_INSTALL_LIBDIR=lib -DBUILD_SHARED_LIBS=OFF "$@"
    cmake --build "$work/$source/build" --parallel "$jobs"
    cmake --install "$work/$source/build"
}

echo "::group::Build FFmpeg"
ffmpeg=7.1.1
fetch "https://ffmpeg.org/releases/ffmpeg-$ffmpeg.tar.xz"
pushd "$work/ffmpeg-$ffmpeg"
gpu_flags=(--disable-nvdec --disable-cuvid)
if [[ "$FFBUILD_RUST_TARGET" == x86_64-* ]]; then
    gpu_flags=(--enable-nvdec --enable-cuvid)
fi
# Use the same FFmpeg feature set as our native builds. In particular, leave
# separately compiled Rust libraries (such as rav1e and librsvg) out of the link.
# The image supplies the target flags as whitespace-separated arguments.
read -r -a target_flags <<< "$FFBUILD_TARGET_FLAGS"
./configure --prefix="$FFBUILD_PREFIX" "${target_flags[@]}" \
    --pkg-config-flags=--static --cc="$CC" --cxx="$CXX" \
    --ar="$AR" --ranlib="$RANLIB" --nm="$NM" \
    --extra-cflags="$CFLAGS $FF_CFLAGS $section_flags" --extra-ldflags="$LDFLAGS $FF_LDFLAGS" \
    --extra-libs="$FF_LIBS" \
    --enable-static --disable-shared --disable-debug --disable-doc --disable-programs \
    --enable-gpl --enable-version3 --enable-schannel --enable-libdav1d \
    --enable-d3d11va --enable-dxva2 "${gpu_flags[@]}"
make -j"$jobs"
make install
popd
echo "::endgroup::"

echo "::group::Build mpv dependencies"
archive=3.8.5
fetch "https://github.com/libarchive/libarchive/releases/download/v$archive/libarchive-$archive.tar.xz"
cmake_static "libarchive-$archive" \
    -DENABLE_{CAT,CPIO,TAR,TEST,UNZIP,LIBXML2,OPENSSL,PCRE2POSIX}=OFF

jpeg=3.1.0
fetch "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/$jpeg/libjpeg-turbo-$jpeg.tar.gz"
cmake_static "libjpeg-turbo-$jpeg" -DENABLE_SHARED=OFF -DENABLE_STATIC=ON \
    -DWITH_TURBOJPEG=OFF

uchardet=0.0.8
fetch "https://www.freedesktop.org/software/uchardet/releases/uchardet-$uchardet.tar.xz"
cmake_static "uchardet-$uchardet" -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
    -DBUILD_STATIC=ON -DBUILD_BINARY=OFF
# The archive has a C API and is implemented in C++.
if [[ "$FFBUILD_RUST_TARGET" == *-gnullvm ]]; then
    cxx_runtime=-lc++
else
    cxx_runtime=-lstdc++
fi
sed -i "/^Libs:/s/$/ $cxx_runtime/" "$FFBUILD_PREFIX/lib/pkgconfig/uchardet.pc"

lua=5.2.4
fetch "https://www.lua.org/ftp/lua-$lua.tar.gz"
make -C "$work/lua-$lua/src" -j"$jobs" CC="$CC" AR="$AR rcu" RANLIB="$RANLIB" liblua.a
install -Dm644 "$work/lua-$lua/src/liblua.a" "$FFBUILD_PREFIX/lib/liblua.a"
install -Dm644 -t "$FFBUILD_PREFIX/include/lua5.2" \
    "$work/lua-$lua/src/"{lua.h,luaconf.h,lualib.h,lauxlib.h}
cat > "$FFBUILD_PREFIX/lib/pkgconfig/lua52.pc" <<EOF
Name: Lua
Description: Lua 5.2 scripting runtime
Version: $lua
Libs: -L$FFBUILD_PREFIX/lib -llua
Cflags: -I$FFBUILD_PREFIX/include/lua5.2
EOF

mujs=1.3.5
fetch "https://mujs.com/downloads/mujs-$mujs.tar.gz"
make -C "$work/mujs-$mujs" -j"$jobs" CC="$CC" AR="$AR" build/release/libmujs.a
"$RANLIB" "$work/mujs-$mujs/build/release/libmujs.a"
install -Dm644 "$work/mujs-$mujs/build/release/libmujs.a" "$FFBUILD_PREFIX/lib/libmujs.a"
install -Dm644 "$work/mujs-$mujs/mujs.h" "$FFBUILD_PREFIX/include/mujs.h"
cat > "$FFBUILD_PREFIX/lib/pkgconfig/mujs.pc" <<EOF
Name: MuJS
Description: MuJS JavaScript runtime
Version: $mujs
Libs: -L$FFBUILD_PREFIX/lib -lmujs -lm
Cflags: -I$FFBUILD_PREFIX/include
EOF
echo "::endgroup::"

echo "::group::Build mpvx"
# Keep libmpv itself a DLL and take all third-party libraries from the static
# cross prefix. The image's libplacebo does not link a separate Rust libdovi.
# FFmpeg also uses the toolchain's POSIX clock functions on Windows. Link
# pthread into every target, including tests that only link libavutil.
link_args="$FF_LIBS -L$FFBUILD_PREFIX/lib -liconv -static -pthread -Wl,--gc-sections"
mkdir -p "$build"
# Run target executables on the native Windows test jobs. In particular, stop
# the x64 image's Wine wrapper from running Meson's compiler sanity check.
cross_file="$build/portable-cross.meson"
sed '/^exe_wrapper[[:space:]]*=/d' /cross.meson > "$cross_file"
meson setup "$build" "$root/mpv" --cross-file "$cross_file" --wrap-mode=nofallback \
    --buildtype=release --prefer-static --default-library=shared \
    -Dc_args="$CFLAGS $section_flags" -Dcpp_args="$CXXFLAGS $section_flags" \
    -Dc_link_args="$link_args" -Dcpp_link_args="$link_args" \
    -Drust-target="$FFBUILD_RUST_TARGET" -Dtests=true -Dcplayer=true -Dlibmpv=true \
    -Dlua=lua52 -Dmanpage-build=disabled \
    -D{d3d11,gl,iconv,javascript,jpeg,lcms2,libarchive,libcurl,shaderc,spirv-cross,uchardet,vulkan}=enabled
meson compile -C "$build" -j "$jobs"
echo "::endgroup::"
