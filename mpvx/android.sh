#!/bin/bash
# Supply an isolated arm64 dependency prefix and r27+ Android NDK.
set -eu
p=$(realpath "${PREFIX:?set PREFIX to arm64 dependencies}")
out=${OUT:-build-android-arm64}
mkdir -p "$out"
export PATH="${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/linux-x86_64/bin:$PATH"
export PKG_CONFIG_LIBDIR="$p/lib/pkgconfig"
for dep in libavformat libass libcurl libplacebo; do
    pkg-config --exists "$dep" || { echo "Missing $dep"; exit 1; }
done
pkg-config --atleast-version=62.12.102 libavformat
cat >"$out/toolchain.ini" <<'CROSS'
[binaries]
c = 'aarch64-linux-android26-clang'
cpp = 'aarch64-linux-android26-clang++'
ar = 'llvm-ar'
strip = 'llvm-strip'
pkg-config = 'pkg-config'
[host_machine]
system = 'android'
cpu_family = 'aarch64'
cpu = 'aarch64'
endian = 'little'
[properties]
needs_exe_wrapper = true
CROSS
meson setup "$out" --cross-file="$out/toolchain.ini" --prefer-static \
    -Dbuildtype=release -Dmpvx=true -Dmpvx-target=aarch64-linux-android \
    -Dlibcurl=enabled -Dlibmpv=true -Dcplayer=false -Dlua=disabled \
    -Dc_link_args="-Wl,-z,max-page-size=16384 -Wl,--exclude-libs,ALL -lc++_static -lc++abi -lunwind -lz -llog"
ninja -C "$out" -j6
dest=dist/android/jniLibs/arm64-v8a
mkdir -p "$dest"
llvm-strip --strip-unneeded -o "$dest/libmpv.so" "$out/libmpv.so"
llvm-readelf -l -d "$dest/libmpv.so" >dist/android/elf.txt
llvm-nm -D "$dest/libmpv.so" >dist/android/symbols.txt
grep -q ' T mpv_render_context_create$' dist/android/symbols.txt
grep -q ' T mpv_initialize$' dist/android/symbols.txt
awk '$1=="LOAD" && $NF!="0x4000" {exit 1}' dist/android/elf.txt
cp LICENSE* Copyright mpvx/README.md dist/android/
cp -r mpvx/results dist/android/
tar czf dist/mpvx-android-arm64-v8a.tar.gz -C dist android
