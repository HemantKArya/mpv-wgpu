#!/usr/bin/env bash

set -e

. ./ci/build-common.sh

objc_args="-Wno-error=deprecated -Wno-error=deprecated-declarations"
c_args=""
if [[ "${MACOS_TARGET_OS}" == "test" ]]; then
    # remove -werror + tests and keep libmpv for test builds only
    common_args="-Dlibmpv=true"
    # add back -werror for compiling only, not for linking
    objc_args="-Werror ${objc_args}"
    c_args="-Werror"
fi

PKG_CONFIG_PATH="$(brew --prefix libarchive)/lib/pkgconfig/" CC="${CC}" CXX="${CXX}" \
meson setup build $common_args \
  -Dobjc_args="${objc_args}" \
  -Dc_args="${c_args}" \
  -D{cdda,dvda,dvdnav,iconv,lcms2,libarchive,libbluray,lua,jpeg}=enabled \
  -D{rubberband,vapoursynth,zimg,zlib}=enabled \
  -D{cocoa,coreaudio}=enabled \
  -D{swift-build,macos-media-player,macos-touchbar}=enabled \
  -Dswift-flags="${SWIFT_FLAGS}"

meson compile -C build -j4
meson install -C build
./build/mpv -v --no-config

bundled_packages() {
    {
        TOOLS/osxbundle.py --list-libs build/mpv |
            sed -E 's|.*/Cellar/([^/]+)/([^/]+)/.*|\1 \2|'
        # Nothing links to MoltenVK, the bundle has it for the Vulkan loader.
        brew list --versions molten-vk
    } | sort -u
}
build_details build bundled_packages > build-details.md
