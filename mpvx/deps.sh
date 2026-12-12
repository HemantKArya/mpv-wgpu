#!/bin/bash
set -eu
# Build pinned playback dependencies in an isolated CI container.
cd /tmp
if [ ! -d pl ]; then
    git clone --filter=blob:none https://github.com/haasn/libplacebo.git pl
    git -C pl checkout ac109d5af25577ad7deaab275ca7db73962e3112
    git -C pl submodule update --init --recursive --depth 1
fi
if [ ! -d ff ]; then
    git init ff
    git -C ff fetch --depth=1 https://github.com/FFmpeg/FFmpeg.git 22b33bc19642b4bb46470fb06dd78706c07d8eb9
    git -C ff checkout FETCH_HEAD
fi
meson setup pl/out pl --prefix=/opt/mpvx --libdir=lib -Ddemos=false -Dbuildtype=release
ninja -C pl/out -j8 install
cd ff
./configure --prefix=/opt/mpvx --enable-shared --disable-static --disable-doc \
    --disable-programs --disable-debug --enable-libxml2 --enable-openssl
make -j"$(nproc)" install
