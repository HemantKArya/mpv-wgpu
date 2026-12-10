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

echo "::group::Build mpv dependencies"
archive=3.8.5
fetch "https://github.com/libarchive/libarchive/releases/download/v$archive/libarchive-$archive.tar.xz"
cmake_static "libarchive-$archive" \
    -DENABLE_{CAT,CPIO,TAR,TEST,UNZIP,LIBXML2,OPENSSL,PCRE2POSIX}=OFF

jpeg=3.1.0
fetch "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/$jpeg/libjpeg-turbo-$jpeg.tar.gz"
cmake_static "libjpeg-turbo-$jpeg" -DENABLE_SHARED=OFF -DENABLE_STATIC=ON \
    -DWITH_TURBOJPEG=OFF

sixel=c6df738c808e73d60ef641f9561c8158e3ec9543
fetch "https://github.com/saitoha/libsixel/archive/$sixel.tar.gz"
pushd "$work/libsixel-$sixel"
./configure --prefix="$FFBUILD_PREFIX" --host="$FFBUILD_TOOLCHAIN" --disable-shared \
    --disable-{img2sixel,sixel2png,python} --without-{jpeg,libcurl,png}
make -j"$jobs"
make install
popd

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

luajit=b82d612fe6d4d9901e63cb9fb9d7ddd201b03180
fetch "https://github.com/LuaJIT/LuaJIT/archive/$luajit.tar.gz"
sed -i '/^Libs\.private/d' "$work/LuaJIT-$luajit/etc/luajit.pc"
# The amalg target cleans generated files, so it must finish before install.
make -C "$work/LuaJIT-$luajit" -j1 TARGET_SYS=Windows PREFIX="$FFBUILD_PREFIX" \
    HOST_CC="$HOST_CC" CFLAGS="$HOST_CFLAGS" CROSS="$FFBUILD_CROSS_PREFIX" \
    TARGET_CFLAGS="$CFLAGS" BUILDMODE=static XCFLAGS=-DLUAJIT_ENABLE_LUA52COMPAT \
    FILE_T=luajit.exe INSTALL_DEP=src/luajit.exe amalg install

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

# Generate Windows Runtime projection headers for system media controls.
cppwinrt=2.0.250303.1
fetch "https://github.com/microsoft/cppwinrt/archive/$cppwinrt.tar.gz"
git clone --quiet --depth 1 --filter=blob:none --sparse -b 73 \
    https://github.com/microsoft/windows-rs.git "$work/windows-rs"
git -C "$work/windows-rs" sparse-checkout set crates/libs/bindgen/default
CFLAGS="$HOST_CFLAGS" CXXFLAGS="$HOST_CXXFLAGS" LDFLAGS= \
    cmake -S "$work/cppwinrt-$cppwinrt" -B "$work/cppwinrt-build" -G Ninja \
    -DCMAKE_CXX_COMPILER="$HOST_CXX" -DCPPWINRT_BUILD_VERSION="$cppwinrt"
cmake --build "$work/cppwinrt-build" --target cppwinrt --parallel "$jobs"
"$work/cppwinrt-build/cppwinrt" -input "$work/windows-rs/crates/libs/bindgen/default" \
    -output "$FFBUILD_PREFIX/include"
echo "::endgroup::"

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
    -Drust-target="$FFBUILD_RUST_TARGET" -Drust-http3=true -Dtests=true -Dcplayer=true -Dlibmpv=true \
    -Dlua=luajit -Dmanpage-build=disabled -Dwin32-smtc=enabled \
    -D{amf,d3d11,dvda,dvdnav,gl,iconv,javascript,jpeg,lcms2,libarchive,libbluray,libcurl,rubberband}=enabled \
    -D{sdl2-audio,sdl2-gamepad,sdl2-video,shaderc,sixel,spirv-cross,uchardet,vapoursynth,vulkan,zimg}=enabled
meson compile -C "$build" -j "$jobs"
cp -p "$FFBUILD_PREFIX"/share/java/libbluray-*.jar "$build/"
echo "::endgroup::"
