#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
destination="$root/mpv/subprojects/libplacebo"
if [ ! -d "$destination/.git" ]; then
    git clone --depth=1 --branch v7.387.0 --recurse-submodules --shallow-submodules \
        https://github.com/haasn/libplacebo.git "$destination"
fi
