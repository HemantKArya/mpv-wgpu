#!/bin/sh
set -e

. ./ci/build-common.sh

meson setup build $common_args \
  -Dffmpeg:werror=false \
  -Dlua=enabled \
  -Dopenal=enabled \
  -Dpulse=enabled \
  -Ddvdnav=enabled \
  -Dcdda=disabled
meson compile -C build
./build/mpv -v --no-config
