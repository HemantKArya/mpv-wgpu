#!/usr/bin/env bash
# Install a current Vulkan SDK in a private CI prefix on Ubuntu 24.04.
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
