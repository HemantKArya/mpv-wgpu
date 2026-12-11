#!/usr/bin/env bash
# Full-feature static single-binary Windows mpv + libmpv + mpvx build
# running inside official mpv's FFmpeg-Builds container:
#   ghcr.io/ffmpeg-builds/ffmpeg-builds/{win64,winarm64}-gpl:latest
#
# Preserves 100% of official mpv's Windows features (Vulkan, D3D11 libplacebo,
# shaderc, spirv-cross, dav1d/AV1, lcms2, LuaJIT, mujs, libarchive, libbluray,
# libcurl, dvdnav, dvda, rubberband, uchardet, vapoursynth, win32-smtc, zimg,
# sdl2, sixel, iconv) with libmpvx_core.a statically baked into a single
# monolithic mpv.exe and libmpv-2.dll (0 loose DLLs).
set -euo pipefail

: "${FFBUILD_PREFIX:?not running in a FFmpeg-Builds image}"
: "${VARIANT:?not running in a FFmpeg-Builds image}"
: "${FFBUILD_RUST_TARGET:?missing FFBUILD_RUST_TARGET}"

REPO_ROOT="$PWD"
ARCH="${1:?Usage: $0 <x86_64|arm64>}"

gpl=false
[[ $VARIANT == gpl* ]] && gpl=true

git config --global --add safe.directory '*' || true

# 1. Cross-compile & strip libmpvx_core.a (Rust engine)
echo "::group::Building libmpvx_core.a for ${FFBUILD_RUST_TARGET}"
TARGET_LOWER="$(echo "$FFBUILD_RUST_TARGET" | tr '-' '_')"
TARGET_UPPER="$(echo "$FFBUILD_RUST_TARGET" | tr '[:lower:]-' '[:upper:]_')"
export "CC_${TARGET_LOWER}=${CC}"
export "AR_${TARGET_LOWER}=${AR}"
export "CC_${TARGET_UPPER}=${CC}"
export "AR_${TARGET_UPPER}=${AR}"
export "CARGO_TARGET_${TARGET_UPPER}_LINKER=${CC}"
export "CARGO_TARGET_${TARGET_UPPER}_AR=${AR}"
export RUSTFLAGS="--cfg reqwest_unstable"

cargo build --profile release-small --target "$FFBUILD_RUST_TARGET" -p mpvx-core
RUST_LIBDIR="${REPO_ROOT}/target/${FFBUILD_RUST_TARGET}/release-small"
LIBMPVX="${RUST_LIBDIR}/libmpvx_core.a"
"${FFBUILD_CROSS_PREFIX}strip" --strip-debug --remove-section=.llvmbc --remove-section=.llvmcmd "$LIBMPVX" 2>/dev/null || \
  llvm-strip --strip-debug --remove-section=.llvmbc --remove-section=.llvmcmd "$LIBMPVX" 2>/dev/null || true
ls -lh "$LIBMPVX"
echo "::endgroup::"

# 2. Build FFmpeg + official mpv static companion libs inside mpv/
cd "${REPO_ROOT}/mpv"
. ./ci/build-common.sh

CFLAGS="${CFLAGS/-I${FFBUILD_PREFIX}\/include/-isystem${FFBUILD_PREFIX}/include}"
CXXFLAGS="${CXXFLAGS/-I${FFBUILD_PREFIX}\/include/-isystem${FFBUILD_PREFIX}/include}"

gitclone="git clone --depth=1 --recursive --shallow-submodules"

echo "::group::Building FFmpeg (full official feature set)"
$gitclone https://github.com/FFmpeg/FFmpeg.git ffmpeg
pushd ffmpeg
# Disable librav1e/librsvg (they bundle a second Rust std runtime that clashes with libmpvx_core.a)
./configure --prefix="$FFBUILD_PREFIX" --pkg-config-flags="--static" \
            $FFBUILD_TARGET_FLAGS $FF_CONFIGURE \
            --extra-cflags="$FF_CFLAGS" --extra-cxxflags="$FF_CXXFLAGS" \
            --extra-libs="$FF_LIBS" --extra-ldflags="$FF_LDFLAGS" \
            --extra-ldexeflags="$FF_LDEXEFLAGS" \
            --cc="$CC" --cxx="$CXX" --ar="$AR" --ranlib="$RANLIB" --nm="$NM" \
            --enable-static --disable-shared --disable-{doc,programs} \
            --disable-{librav1e,librsvg,openal} || { cat ffbuild/config.log; exit 1; }
make -j"$(nproc)"
make install
popd
echo "::endgroup::"

echo "::group::Building LuaJIT"
$gitclone -b v2.1 https://github.com/LuaJIT/LuaJIT.git
pushd LuaJIT
sed -i "/^Libs\.private/d" etc/luajit.pc
make TARGET_SYS=Windows PREFIX="$FFBUILD_PREFIX" HOST_CC="$HOST_CC" \
     CFLAGS="$HOST_CFLAGS" CROSS="$FFBUILD_CROSS_PREFIX" TARGET_CFLAGS="$CFLAGS" \
     BUILDMODE=static XCFLAGS=-DLUAJIT_ENABLE_LUA52COMPAT FILE_T=luajit.exe \
     INSTALL_DEP=src/luajit.exe amalg install
popd
echo "::endgroup::"

echo "::group::Building libsixel"
$gitclone https://github.com/saitoha/libsixel.git
pushd libsixel
./configure --prefix="$FFBUILD_PREFIX" --host="$FFBUILD_TOOLCHAIN" --disable-shared \
            --disable-{img2sixel,sixel2png,python} --without-{jpeg,libcurl,png}
make -j"$(nproc)"
make install
popd
echo "::endgroup::"

echo "::group::Building libarchive"
$gitclone https://github.com/libarchive/libarchive.git
mkdir -p libarchive/build
pushd libarchive/build
cmake -GNinja -DCMAKE_TOOLCHAIN_FILE="$FFBUILD_CMAKE_TOOLCHAIN" \
      -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$FFBUILD_PREFIX" \
      -DBUILD_SHARED_LIBS=OFF -DENABLE_{CAT,CPIO,TAR,TEST,UNZIP}=OFF \
      -DENABLE_{LIBXML2,OPENSSL,PCRE2POSIX}=OFF ..
ninja install
popd
echo "::endgroup::"

echo "::group::Building uchardet"
$gitclone -b v0.0.8 https://gitlab.freedesktop.org/uchardet/uchardet.git
mkdir -p uchardet/build
pushd uchardet/build
cmake -GNinja -DCMAKE_TOOLCHAIN_FILE="$FFBUILD_CMAKE_TOOLCHAIN" \
      -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$FFBUILD_PREFIX" \
      -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
      -DBUILD_SHARED_LIBS=OFF -DBUILD_BINARY=OFF ..
ninja install
popd
echo "::endgroup::"

echo "::group::Building cppwinrt (win32-smtc)"
cppwinrt_ver=2.0.250303.1
windows_rs_ver=73
wget -q "https://github.com/microsoft/cppwinrt/archive/${cppwinrt_ver}.tar.gz" \
     -O "cppwinrt-$cppwinrt_ver.tar.gz"
tar -xzf "cppwinrt-$cppwinrt_ver.tar.gz"
git clone --depth=1 --filter=blob:none --sparse -b "$windows_rs_ver" \
    https://github.com/microsoft/windows-rs.git
git -C windows-rs sparse-checkout set crates/libs/bindgen/default
mkdir -p "cppwinrt-$cppwinrt_ver/build"
pushd "cppwinrt-$cppwinrt_ver/build"
CFLAGS="$HOST_CFLAGS" CXXFLAGS="$HOST_CXXFLAGS" LDFLAGS= \
    cmake -GNinja -DCMAKE_CXX_COMPILER="$HOST_CXX" -DCMAKE_BUILD_TYPE=Release \
          -DCPPWINRT_BUILD_VERSION="$cppwinrt_ver" ..
ninja cppwinrt
./cppwinrt -input ../../windows-rs/crates/libs/bindgen/default \
           -output "$FFBUILD_PREFIX/include"
popd
echo "::endgroup::"

echo "::group::Building mpv + libmpv + mpvx (100% official features)"
mkdir -p subprojects
meson wrap install mujs
meson subprojects download

EXTRA_MESON=()
if ! pkg-config --atleast-version=7.387.0 libplacebo; then
  $gitclone https://code.videolan.org/videolan/libplacebo.git subprojects/libplacebo
  EXTRA_MESON+=(--force-fallback-for=libplacebo -Dlibplacebo:default_library=static)
fi

mpv_args=(
    --cross-file /cross.meson
    --buildtype=release
    --prefer-static
    --default-library=shared
    -Dlibmpv=true
    -Dcplayer=true
    -Dc_link_args="$FF_LIBS -L$FFBUILD_PREFIX/lib -liconv"
    -Dcpp_link_args="$FF_LIBS -L$FFBUILD_PREFIX/lib -liconv"
    -Dgpl=$gpl
    --force-fallback-for=mujs
    -Dmujs:werror=false
    -Dmujs:default_library=static
    -Dlua=luajit
    -D{amf,d3d11,iconv,javascript,lcms2,libarchive,libbluray,libcurl}=enabled
    -D{sdl2-audio,sdl2-gamepad,sdl2-video}=enabled
    -D{shaderc,sixel,spirv-cross,uchardet,vapoursynth,vulkan}=enabled
    -D{win32-smtc,zimg}=enabled
    -Dsubrandr=disabled
    -Dmpvx_libdir="$RUST_LIBDIR"
    "${EXTRA_MESON[@]}"
)
if $gpl; then
    mpv_args+=(-D{dvda,dvdnav,rubberband}=enabled)
fi

meson setup build "${mpv_args[@]}"
meson compile -C build
echo "::endgroup::"

echo "::group::Packaging single-binary Windows player & SDK"
license=LICENSE.LGPL
if $gpl; then
    license=LICENSE.GPL
fi

PLAYER_STAGE="${REPO_ROOT}/dist/mpvx-windows-${ARCH}"
SDK_STAGE="${REPO_ROOT}/dist/mpvx-windows-${ARCH}-sdk"
rm -rf "$PLAYER_STAGE" "$SDK_STAGE"
mkdir -p "$PLAYER_STAGE" "$SDK_STAGE/include/mpv"

# Player archive (matches official mpv-*-w64-mingw32-full.zip layout: 1 single mpv.exe, 0 loose DLLs)
cp -p build/mpv.exe build/mpv.com etc/mpv-*.bat "$license" "$PLAYER_STAGE/"
cp -p "$FFBUILD_PREFIX"/share/java/libbluray-*.jar "$PLAYER_STAGE/" 2>/dev/null || true
"${FFBUILD_CROSS_PREFIX}strip" "$PLAYER_STAGE/mpv.exe" "$PLAYER_STAGE/mpv.com"

# SDK archive (matches official libmpv-*-w64-mingw32-gpl.zip + MSVC .lib/.def + mpvx.h)
MPV_DLL_NAME=""
for f in build/libmpv*.dll; do
  [ -f "$f" ] || continue
  MPV_DLL_NAME="$(basename "$f")"
  cp -p "$f" "$SDK_STAGE/"
  "${FFBUILD_CROSS_PREFIX}strip" "$SDK_STAGE/$MPV_DLL_NAME"
done
cp -p build/libmpv*.dll.a "$license" "$SDK_STAGE/"
cp -p "$FFBUILD_PREFIX"/share/java/libbluray-*.jar "$SDK_STAGE/" 2>/dev/null || true
cp -p include/mpv/*.h "$SDK_STAGE/include/mpv/"
cp -p "${REPO_ROOT}/include/mpvx.h" "$SDK_STAGE/include/"

# Generate MSVC-compatible libmpv.def & libmpv.lib for Visual Studio consumers
MPV_DEF="$(find build -maxdepth 2 \( -name 'mpv.def' -o -name 'libmpv*.def' \) | head -n 1 || true)"
if [ -n "$MPV_DEF" ] && [ -n "$MPV_DLL_NAME" ]; then
  cp -p "$MPV_DEF" "$SDK_STAGE/libmpv.def"
  if command -v "${FFBUILD_CROSS_PREFIX}dlltool" >/dev/null 2>&1; then
    "${FFBUILD_CROSS_PREFIX}dlltool" -d "$SDK_STAGE/libmpv.def" -l "$SDK_STAGE/libmpv.lib" -D "$MPV_DLL_NAME"
  elif command -v llvm-dlltool >/dev/null 2>&1; then
    DLLTOOL_M="i386:x86-64"
    [ "$ARCH" = "arm64" ] && DLLTOOL_M="arm64"
    llvm-dlltool -m "$DLLTOOL_M" -d "$SDK_STAGE/libmpv.def" -l "$SDK_STAGE/libmpv.lib" -D "$MPV_DLL_NAME"
  fi
fi

# Zip cleanly via Python (guaranteed available in container)
python3 - <<PYEOF
import zipfile, os
for stage, out_name in [
    ("${PLAYER_STAGE}", "${REPO_ROOT}/mpvx-windows-${ARCH}.zip"),
    ("${SDK_STAGE}", "${REPO_ROOT}/mpvx-windows-${ARCH}-sdk.zip"),
]:
    with zipfile.ZipFile(out_name, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for root, _, files in os.walk(stage):
            for fn in sorted(files):
                full = os.path.join(root, fn)
                rel = os.path.relpath(full, stage)
                zf.write(full, arcname=rel)
    print(f"Created {out_name} ({os.path.getsize(out_name)/(1024*1024):.2f} MB)")
PYEOF

ls -lh "$PLAYER_STAGE" "$SDK_STAGE"
echo "::endgroup::"
