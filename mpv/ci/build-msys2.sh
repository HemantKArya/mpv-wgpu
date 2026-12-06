#!/bin/bash -e

. ./ci/build-common.sh

args=(
  -D{cdda,d3d-hwaccel,dvda,dvdnav,jpeg,lcms2,libarchive}=enabled
  -D{libbluray,lua,uchardet,vapoursynth}=enabled
  -D{pdf-build,rubberband,win32-smtc}=enabled
)

if [[ -n "$ASAN" ]]; then
    args+=(
      -Db_sanitize=address,undefined
    )
fi

if [[ -n "$AUTO_VAR_INIT" ]]; then
    args+=(
        -Dc_args="-ftrivial-auto-var-init=$AUTO_VAR_INIT"
        -Dcpp_args="-ftrivial-auto-var-init=$AUTO_VAR_INIT"
    )
fi

echo "::group::Building subrandr"
build_subrandr "/$SYS"
echo "::endgroup::"
args+=(-Dsubrandr=enabled)

meson setup build $common_args "${args[@]}"
meson compile -C build
./build/mpv.com -v --no-config
