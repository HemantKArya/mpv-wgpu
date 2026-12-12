#!/bin/bash
# In a disposable FFmpeg-Builds win64-gpl container with sources at /mpvx.
set -eu
cd /tmp/ff
./configure --prefix="$FFBUILD_PREFIX" --pkg-config-flags=--static \
    $FFBUILD_TARGET_FLAGS ${FF_CONFIGURE/--enable-libcurl/} \
    --extra-cflags="$FF_CFLAGS" --extra-cxxflags="$FF_CXXFLAGS" \
    --extra-libs="$FF_LIBS" --extra-ldflags="$FF_LDFLAGS" \
    --extra-ldexeflags="$FF_LDEXEFLAGS" --cc="$CC" --cxx="$CXX" \
    --ar="$AR" --ranlib="$RANLIB" --nm="$NM" --enable-static --disable-shared \
    --disable-{doc,programs,librav1e,librsvg,openal}
make -j"$(nproc)" install
cd /tmp
meson setup win /mpvx --cross-file /cross.meson --buildtype=release \
    --prefer-static --default-library=shared -Dlibcurl=enabled \
    -Dmpvx=true -Dmpvx-target=x86_64-pc-windows-gnu \
    -Dc_link_args="$FF_LIBS -L$FFBUILD_PREFIX/lib -liconv" \
    -Dcpp_link_args="$FF_LIBS -L$FFBUILD_PREFIX/lib -liconv"
ninja -C win
cd win
mkdir -p sdk/include/mpv cli
cp /mpvx/include/mpv/*.h /mpvx/mpvx/preview.h sdk/include/mpv/
cp libmpv-2.dll libmpv.dll.a sdk/
cp mpv.exe mpv.com cli/
for kind in cli sdk; do
    cp /mpvx/LICENSE* /mpvx/Copyright /mpvx/mpvx/README.md "$kind/"
    cp -r /mpvx/mpvx/results "$kind/"
done
x86_64-w64-mingw32-strip sdk/libmpv-2.dll cli/mpv.com cli/mpv.exe
zip -qr mpvx-windows-x64-cli.zip cli
zip -qr mpvx-windows-x64-sdk.zip sdk
