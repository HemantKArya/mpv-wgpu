#!/usr/bin/env bash
# Install the native graphics dependencies newer than Ubuntu 24.04 provides.
set -euo pipefail

prefix="${1:?Provide an absolute install prefix}"
version=v1.4.341
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT

for project in Vulkan-Headers Vulkan-Loader; do
    git clone --quiet --depth 1 --branch "$version" \
        https://github.com/KhronosGroup/"$project".git "$work/$project"
    cmake -S "$work/$project" -B "$work/$project/build" -G Ninja \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" \
        -DCMAKE_INSTALL_LIBDIR=lib -DCMAKE_PREFIX_PATH="$prefix" \
        -DBUILD_TESTS=OFF
    cmake --build "$work/$project/build"
    cmake --install "$work/$project/build"
done

git clone --quiet --depth 1 --branch 1.24.0 \
    https://github.com/wayland-mirror/wayland.git "$work/wayland"
meson setup "$work/wayland/build" "$work/wayland" --prefix "$prefix" --libdir lib \
    --buildtype=release -Ddocumentation=false -Dtests=false -Dicon_directory=/usr/share/icons
meson compile -C "$work/wayland/build"
meson install -C "$work/wayland/build"

git clone --quiet --depth 1 --branch 1.48 \
    https://github.com/wayland-mirror/wayland-protocols.git "$work/wayland-protocols"
meson setup "$work/wayland-protocols/build" "$work/wayland-protocols" \
    --prefix "$prefix" --libdir lib -Dtests=false
meson install -C "$work/wayland-protocols/build"
