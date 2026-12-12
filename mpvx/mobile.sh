#!/usr/bin/env bash
# Run from a clean checkout on Linux (Android) or macOS (iOS).
set -euo pipefail
root=$PWD
target=${1:?Rust target triple}
work=${RUNNER_TEMP:-/tmp}/mpvx-$target
p=$work/prefix
mkdir -p "$p/lib/pkgconfig"
cd "$work"
export PKG_CONFIG_LIBDIR=$p/lib/pkgconfig PKG_CONFIG_PATH=
export CFLAGS="-O2 -fPIC" CXXFLAGS="-O2 -fPIC"
cpu=${target%%-*}
arch=$cpu
cross=(--buildtype=release --prefer-static)
case $cpu in
    armv7) cpu=arm; arch=arm ;;
    i686) cpu=x86; arch=x86 ;;
esac
case $target in
    *android*)
        system=android
        export PATH="${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/linux-x86_64/bin:$PATH"
        host=${target/armv7/arm}
        export CC=${target/armv7/armv7a}26-clang CXX=${target/armv7/armv7a}26-clang++
        export AR=llvm-ar RANLIB=llvm-ranlib STRIP=llvm-strip NM=llvm-nm
        extra=(--enable-jni --enable-mediacodec --enable-mbedtls --enable-version3)
        # 32-bit FFmpeg x86 assembly has absolute relocations in shared Android builds.
        if [[ $cpu = x86 ]]; then extra+=(--disable-asm); fi
        case $target in
            aarch64*) abi=arm64-v8a; goarch=arm64 ;;
            armv7*) abi=armeabi-v7a; goarch=arm ;;
            i686*) abi=x86; goarch=386 ;;
            x86_64*) abi=x86_64; goarch=amd64 ;;
        esac
        ;;
    *apple-ios*)
        system=darwin
        host=$cpu-apple-darwin
        sdk=iphonesimulator
        min=-mios-simulator-version-min=15.0
        if [[ $target = aarch64-apple-ios ]]; then sdk=iphoneos; min=-miphoneos-version-min=15.0; fi
        iosarch=${cpu/aarch64/arm64}
        export SDKROOT=$(xcrun --sdk "$sdk" --show-sdk-path)
        # FriBidi's table generators and FFmpeg's bin2c run on macOS.
        macos_sdk=$(xcrun --sdk macosx --show-sdk-path)
        macos_clang=$(xcrun --sdk macosx --find clang)
        printf '#!/bin/sh\nexec "%s" -isysroot "%s" "$@"\n' "$macos_clang" "$macos_sdk" > "$work/host-clang"
        chmod +x "$work/host-clang"
        cat > native.ini <<NATIVE
[binaries]
c = '$work/host-clang'
NATIVE
        cross+=(--native-file="$work/native.ini")
        for bin in clang clang++; do
            printf '#!/bin/sh\nexec xcrun --sdk %s %s -arch %s %s -isysroot "%s" "$@"\n' "$sdk" "$bin" "$iosarch" "$min" "$SDKROOT" > "$work/$bin"
            chmod +x "$work/$bin"
        done
        export CC=$work/clang CXX=$work/clang++ AR=ar RANLIB=ranlib STRIP=strip NM=nm
        extra=(--enable-securetransport --enable-videotoolbox --disable-audiotoolbox
               --sysroot="$SDKROOT" --host-cc="$work/host-clang")
        ;;
    *) exit 2 ;;
esac
cat > cross.ini <<CROSS
[binaries]
c = '$CC'
cpp = '$CXX'
ar = '$AR'
strip = '$STRIP'
pkg-config = 'pkg-config'
[host_machine]
system = '$system'
cpu_family = '$cpu'
cpu = '$cpu'
endian = 'little'
[properties]
needs_exe_wrapper = true
CROSS
cross+=(--cross-file="$work/cross.ini")
fetch() {
    if [[ ! -d $1 ]]; then
        [[ -f $1.tar ]] || curl --retry 3 -fLsS "$2" -o "$1.tar"
        grep "  $1.tar$" "$root/mpvx/mobile.sha256" | shasum -a 256 -c -
        mkdir "$1"
        tar xf "$1.tar" --strip-components=1 -C "$1"
    fi
}
build_dep() {
    local src=$1
    shift
    meson setup "$src-build" "$src" "${cross[@]}" --prefix="$p" --libdir=lib --default-library=static "$@"
    ninja -C "$src-build" -j4 install
}
fetch freetype https://download.savannah.gnu.org/releases/freetype/freetype-2.13.3.tar.xz
fetch fribidi https://github.com/fribidi/fribidi/releases/download/v1.0.16/fribidi-1.0.16.tar.xz
fetch harfbuzz https://github.com/harfbuzz/harfbuzz/releases/download/10.4.0/harfbuzz-10.4.0.tar.xz
fetch libass https://github.com/libass/libass/releases/download/0.17.3/libass-0.17.3.tar.xz
build_dep freetype -Dharfbuzz=disabled -Dbrotli=disabled -Dbzip2=disabled -Dpng=disabled -Dzlib=internal
build_dep fribidi -Ddocs=false -Dtests=false -Dbin=false
build_dep harfbuzz -Dtests=disabled -Dutilities=disabled -Dglib=disabled -Dfreetype=enabled
ass_args=(-Drequire-system-font-provider=false -Dfontconfig=disabled)
if [[ $cpu == x86* && $system == android ]]; then ass_args+=(-Dasm=disabled); fi
build_dep libass "${ass_args[@]}"
if [[ ! -d pl ]]; then
    git clone --filter=blob:none https://github.com/haasn/libplacebo.git pl
    git -C pl checkout ac109d5af25577ad7deaab275ca7db73962e3112
    git -C pl submodule update --init --recursive --depth 1
fi
build_dep pl -Ddemos=false -Dvulkan=disabled -Dopengl=enabled
fetch xml https://download.gnome.org/sources/libxml2/2.15/libxml2-2.15.2.tar.xz
(cd xml && ./configure --host="$host" --prefix="$p" --without-python --without-iconv --disable-shared --enable-static --without-programs && make -j4 install)
fetch tls https://github.com/Mbed-TLS/mbedtls/releases/download/mbedtls-3.6.5/mbedtls-3.6.5.tar.bz2
if [[ $system = android ]]; then
    tls_args=(-DCMAKE_TOOLCHAIN_FILE="$ANDROID_NDK_HOME/build/cmake/android.toolchain.cmake"
              -DANDROID_ABI="$abi" -DANDROID_PLATFORM=android-26)
    ca_path=--with-ca-path=/system/etc/security/cacerts
else
    tls_args=(-DCMAKE_SYSTEM_NAME=iOS -DCMAKE_OSX_SYSROOT="$SDKROOT"
              -DCMAKE_OSX_ARCHITECTURES="$iosarch" -DCMAKE_OSX_DEPLOYMENT_TARGET=15.0)
    ca_path=--without-ca-path
fi
cmake -S tls -B tls-build "${tls_args[@]}" -DCMAKE_INSTALL_PREFIX="$p" \
    -DCMAKE_BUILD_TYPE=Release -DENABLE_PROGRAMS=OFF -DENABLE_TESTING=OFF
cmake --build tls-build -j4 --target install
fetch curl https://curl.se/download/curl-8.18.0.tar.xz
(cd curl && ./configure --host="$host" --prefix="$p" --disable-shared --enable-static \
    --with-mbedtls="$p" --without-libpsl --without-brotli --without-zstd --without-libidn2 \
    --without-nghttp2 --disable-ldap --disable-ldaps --disable-manual --without-ca-bundle \
    "$ca_path" && make -C lib -j4 install && make -C include install && cp libcurl.pc "$p/lib/pkgconfig/")
fetch ff https://github.com/FFmpeg/FFmpeg/archive/22b33bc19642b4bb46470fb06dd78706c07d8eb9.tar.gz
(cd ff && ./configure --prefix="$p" --target-os="$system" --arch="$arch" --enable-cross-compile \
    --cc="$CC" --cxx="$CXX" --ar="$AR" --nm="$NM" --strip="$STRIP" --ranlib="$RANLIB" \
    --pkg-config=pkg-config --pkg-config-flags=--static --enable-pic --enable-libxml2 "${extra[@]}" \
    --disable-programs --disable-doc --disable-debug --disable-encoders --disable-muxers \
    --enable-encoder=png,mjpeg --enable-muxer=image2 --extra-cflags="-I$p/include -fPIC" \
    --extra-ldflags="-L$p/lib" && make -j4 install)
cat >"$p/lib/pkgconfig/zlib.pc" <<ZLIB
Name: zlib
Description: System zlib from the target SDK
Version: $("$CC" -dM -E -include zlib.h - </dev/null | awk '$2=="ZLIB_VERSION" {gsub(/"/,"",$3);print $3}')
Libs: -lz
ZLIB
cd "$root"
args=(-Dmpvx=true -Dmpvx-target="$target" -Dlibcurl=enabled -Dlibmpv=true -Dcplayer=false -Dlua=disabled)
out=$work/mpv-build
mkdir -p dist "$work/sdk/include/mpv"
cp include/mpv/*.h mpvx/preview.h "$work/sdk/include/mpv/"
cp LICENSE* Copyright mpvx/README.md mpvx/RELEASE.md "$work/sdk/"
cp -r mpvx/results "$work/sdk/"
if [[ $system = android ]]; then
    meson setup "$out" "${cross[@]}" "${args[@]}" -Dc_link_args="-Wl,-z,max-page-size=16384 -Wl,--exclude-libs,ALL -lc++_static -lc++abi -lunwind -lz -llog"
    ninja -C "$out" -j4
    dest=$work/sdk/jniLibs/$abi
    mkdir -p "$dest"
    llvm-strip --strip-unneeded -o "$dest/libmpv.so" "$out/libmpv.so"
    (cd mpvx/tunnel && GOOS=android GOARCH=$goarch CGO_ENABLED=1 go build -trimpath -buildmode=c-shared -ldflags="-s -w -extldflags=-Wl,-z,max-page-size=16384" -o "$dest/libmpvxwg.so" .)
    mv "$dest/libmpvxwg.h" "$work/sdk/include/"
    llvm-readelf -l "$dest"/*.so | awk '$1=="LOAD" && $NF!="0x4000" && $NF!="0x10000" {exit 1}'
else
    meson setup "$out" "${cross[@]}" "${args[@]}" --default-library=static -Dswift-build=disabled -Dcocoa=disabled -Dios-gl=enabled
    ninja -C "$out" -j4
    libtool -static -o "$work/sdk/libmpvx.a" "$out/libmpv.a" "$p"/lib/*.a
    (cd mpvx/tunnel && GOOS=ios GOARCH=${iosarch/x86_64/amd64} CGO_ENABLED=1 go build -trimpath -buildmode=c-archive -o "$work/sdk/libmpvxwg.a" .)
fi
tar czf "dist/mpvx-$target.tar.gz" -C "$work" sdk
