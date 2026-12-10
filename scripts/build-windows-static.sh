#!/usr/bin/env bash
# Run from the repository root in the FFmpeg-Builds Windows GPL image.
set -euo pipefail

: "${FFBUILD_PREFIX:?Use a Windows FFmpeg-Builds container}"
: "${FFBUILD_RUST_TARGET:?Missing Windows Rust target}"
: "${FF_CONFIGURE:?Missing the FFmpeg-Builds feature profile}"

root="$PWD"
build="$root/mpv/build"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
jobs="${MPVX_BUILD_JOBS:-$(nproc)}"
section_flags="-ffunction-sections -fdata-sections"
# Run target executables on native Windows. Skip the image's Wine wrapper
# during compiler sanity checks.
cross_file="$work/portable-cross.meson"
sed '/^exe_wrapper[[:space:]]*=/d' /cross.meson > "$cross_file"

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
# The image profile follows FFmpeg git and includes flags absent from older releases.
ffmpeg=f5326266c916fea1288df0957d09de293f14adec
fetch "https://github.com/FFmpeg/FFmpeg/archive/$ffmpeg.tar.gz"
pushd "$work/FFmpeg-$ffmpeg"
read -r -a target_flags <<< "$FFBUILD_TARGET_FLAGS"
read -r -a feature_flags <<< "$FF_CONFIGURE"
./configure --prefix="$FFBUILD_PREFIX" "${target_flags[@]}" "${feature_flags[@]}" \
    --pkg-config-flags=--static --cc="$CC" --cxx="$CXX" \
    --ar="$AR" --ranlib="$RANLIB" --nm="$NM" \
    --extra-cflags="$CFLAGS $FF_CFLAGS $section_flags" \
    --extra-cxxflags="$CXXFLAGS ${FF_CXXFLAGS:-} $section_flags" \
    --extra-ldflags="$LDFLAGS $FF_LDFLAGS" --extra-ldexeflags="${FF_LDEXEFLAGS:-}" \
    --extra-libs="$FF_LIBS" \
    --enable-static --disable-shared --disable-debug --disable-doc --disable-programs \
    --disable-librav1e --disable-librsvg --disable-openal || { cat ffbuild/config.log; exit 1; }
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

sixel=1.10.3
fetch "https://github.com/libsixel/libsixel/archive/refs/tags/v$sixel.tar.gz"
meson setup "$work/libsixel-build" "$work/libsixel-$sixel" --cross-file "$cross_file" \
    --prefix "$FFBUILD_PREFIX" --libdir lib --default-library=static \
    -D{img2sixel,sixel2png,gd,jpeg,png}=disabled
meson compile -C "$work/libsixel-build" -j "$jobs"
meson install -C "$work/libsixel-build"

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
meson setup "$build" "$root/mpv" --cross-file "$cross_file" --wrap-mode=nofallback \
    --buildtype=release --prefer-static --default-library=shared \
    -Dc_args="$CFLAGS $section_flags" -Dcpp_args="$CXXFLAGS $section_flags" \
    -Dc_link_args="$link_args" -Dcpp_link_args="$link_args" \
    -Drust-target="$FFBUILD_RUST_TARGET" -Dtests=true -Dcplayer=true -Dlibmpv=true \
    -Dlua=lua52 -Dmanpage-build=disabled \
    -D{amf,d3d11,dvda,dvdnav,gl,iconv,javascript,jpeg,lcms2,libarchive,libbluray,libcurl,rubberband}=enabled \
    -D{sdl2-audio,sdl2-gamepad,sdl2-video,shaderc,sixel,spirv-cross,uchardet,vapoursynth,vulkan,zimg}=enabled
meson compile -C "$build" -j "$jobs"
cp -p "$FFBUILD_PREFIX"/share/java/libbluray-*.jar "$build/"
echo "::endgroup::"
