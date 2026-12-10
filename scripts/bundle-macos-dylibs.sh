#!/usr/bin/env bash
# Bundle Homebrew dylibs for libmpv.2.dylib and mpv CLI on macOS cleanly,
# keeping @loader_path inside bundled dylibs, rewriting only mpv's own load
# commands to @executable_path/../lib, ad-hoc signing binaries, and verifying
# no Homebrew cellar paths remain.

set -euo pipefail

BUILD_DIR="mpv/build"
OUT_DIR="bundle-dylibs"

while [ $# -gt 0 ]; do
  case "$1" in
    --build-dir) BUILD_DIR="$2"; shift 2 ;;
    --out-dir)   OUT_DIR="$2"; shift 2 ;;
    -h|--help)
      echo "Usage: $0 [--build-dir mpv/build] [--out-dir bundle-dylibs]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

strip -x "$BUILD_DIR/mpv" "$BUILD_DIR/libmpv.2.dylib" || true

mkdir "$OUT_DIR"

# Bundle dylibs using @loader_path so bundled dylibs resolve peers cleanly
# whether loaded via libmpv.2.dylib (../lib/*.dylib) or mpv's ../lib/.
dylibbundler -of -cd -b -x "$BUILD_DIR/libmpv.2.dylib" -d "$OUT_DIR" -p '@loader_path'
if [ -f "$BUILD_DIR/mpv" ]; then
  dylibbundler -of -cd -b -x "$BUILD_DIR/mpv" -d "$OUT_DIR" -p '@loader_path'
fi

# Rewrite only mpv CLI's own @loader_path/<dep> references to @executable_path/../lib/<dep>
# without modifying bundle-dylibs/*.dylib themselves.
if [ -f "$BUILD_DIR/mpv" ]; then
  while IFS= read -r line; do
    dep_path="$(printf '%s\n' "$line" | sed -n 's/^[[:space:]]*\(@loader_path\/[^[:space:]]*\) (.*/\1/p')"
    [ -n "$dep_path" ] || continue
    dep_base="$(basename "$dep_path")"
    install_name_tool -change "$dep_path" "@executable_path/../lib/$dep_base" "$BUILD_DIR/mpv"
  done < <(otool -L "$BUILD_DIR/mpv" | tail -n +2)
fi

install_name_tool -id '@rpath/libmpv.2.dylib' "$BUILD_DIR/libmpv.2.dylib"
rm -f "$OUT_DIR"/libmpv*.dylib
strip -x "$OUT_DIR"/*.dylib || true

# Re-sign modified Mach-O binaries (required on Apple Silicon after install_name_tool).
codesign --force --sign - "$BUILD_DIR/libmpv.2.dylib"
[ -f "$BUILD_DIR/mpv" ] && codesign --force --sign - "$BUILD_DIR/mpv"
for dylib in "$OUT_DIR"/*.dylib; do
  [ -f "$dylib" ] || continue
  codesign --force --sign - "$dylib"
done
if [ -f "$BUILD_DIR/mpv" ]; then
  mpv_source="$(cd "$(dirname "$0")/../mpv" && pwd)"
  python3 "$mpv_source/TOOLS/osxbundle.py" --skip-deps "$BUILD_DIR/mpv" "$mpv_source"
  mkdir -p "$BUILD_DIR/mpv.app/Contents/lib"
  cp -a "$OUT_DIR"/*.dylib "$BUILD_DIR/mpv.app/Contents/lib/"
  # The Vulkan loader finds MoltenVK through a manifest, not a Mach-O import.
  PYTHONPATH="$mpv_source/TOOLS" python3 - "$BUILD_DIR/mpv.app/Contents/MacOS/mpv" <<'PY'
import json
import sys
from pathlib import Path

from dylib_unhell import process_vulkan_loader, resources_path

binary = str(Path(sys.argv[1]).resolve())
manifest_dir = "vulkan/icd.d"
manifest_name = "MoltenVK_icd.json"
process_vulkan_loader(binary, manifest_name, manifest_dir, "ICD")
manifest = Path(resources_path(binary)) / manifest_dir / manifest_name
library = manifest.parent / json.loads(manifest.read_text())["ICD"]["library_path"]
if not library.is_file():
    raise SystemExit(f"MoltenVK missing from the app bundle: {library}")
PY
  codesign --force --sign - "$BUILD_DIR/mpv.app/Contents/Frameworks/"*.dylib
  codesign --force --sign - "$BUILD_DIR/mpv.app"
  codesign --verify --deep "$BUILD_DIR/mpv.app"
fi

# Verify zero Homebrew / Cellar paths remain.
check_no_homebrew() {
  local target="$1"
  local leaked
  leaked="$(otool -L "$target" | tail -n +2 | grep -E '/opt/homebrew/|/usr/local/' || true)"
  if [ -n "$leaked" ]; then
    echo "Error: leaked non-relocatable dylib reference in $target:" >&2
    echo "$leaked" >&2
    return 1
  fi
}

check_no_homebrew "$BUILD_DIR/libmpv.2.dylib"
[ -f "$BUILD_DIR/mpv" ] && check_no_homebrew "$BUILD_DIR/mpv"
for dylib in "$OUT_DIR"/*.dylib; do
  [ -f "$dylib" ] || continue
  check_no_homebrew "$dylib"
done

echo "Bundled $(find "$OUT_DIR" -maxdepth 1 -name '*.dylib' | wc -l | tr -d ' ') macOS dylibs cleanly into $OUT_DIR"
