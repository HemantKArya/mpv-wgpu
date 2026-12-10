#!/usr/bin/env bash
#
# package-libmpv.sh — Package libmpv SDK (libmpv-bins layout) and optional mpv CLI binary
#
# Usage:
#   ./scripts/package-libmpv.sh \
#     --platform <linux|windows|macos|android|ios|iossimulator> \
#     --arch <x86_64|aarch64|arm64|arm64-v8a|armeabi-v7a|x86> \
#     --build-dir <meson-build-dir> \
#     --out-dir <dist-dir> \
#     [--version <ver>] \
#     [--bundle-libs-dir <dir>] \
#     [--android-ndk-home <dir>] \
#     [--android-abi <abi>] \
#     [--ndk-version <ver>] \
#     [--with-cli]
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
MPV_DIR="$ROOT_DIR/mpv"

PLATFORM=""
ARCH=""
BUILD_DIR=""
OUT_DIR=""
VERSION=""
BUNDLE_LIBS_DIR=""
ANDROID_NDK_HOME_ARG="${ANDROID_NDK_HOME:-}"
ANDROID_ABI=""
NDK_VERSION=""
WITH_CLI=false

while [ $# -gt 0 ]; do
  case "$1" in
    --platform)         PLATFORM="$2"; shift 2 ;;
    --arch)             ARCH="$2"; shift 2 ;;
    --build-dir)        BUILD_DIR="$2"; shift 2 ;;
    --out-dir)          OUT_DIR="$2"; shift 2 ;;
    --version)          VERSION="$2"; shift 2 ;;
    --bundle-libs-dir)  BUNDLE_LIBS_DIR="$2"; shift 2 ;;
    --android-ndk-home) ANDROID_NDK_HOME_ARG="$2"; shift 2 ;;
    --android-abi)      ANDROID_ABI="$2"; shift 2 ;;
    --ndk-version)      NDK_VERSION="$2"; shift 2 ;;
    --with-cli)         WITH_CLI=true; shift ;;
    -h|--help)
      sed -n '2,20p' "$0" | sed 's/^# \?//'
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

if [ -z "$PLATFORM" ] || [ -z "$ARCH" ] || [ -z "$BUILD_DIR" ] || [ -z "$OUT_DIR" ]; then
  echo "Error: --platform, --arch, --build-dir, and --out-dir are required." >&2
  exit 1
fi

if [ ! -d "$BUILD_DIR" ]; then
  echo "Error: Build directory not found: $BUILD_DIR" >&2
  exit 1
fi

BUILD_DIR="$(cd "$BUILD_DIR" && pwd)"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

if [ -z "$VERSION" ]; then
  if [ -f "$MPV_DIR/MPV_VERSION" ]; then
    VERSION="$(tr -d '[:space:]' < "$MPV_DIR/MPV_VERSION")"
  else
    VERSION="$(date -u +%Y.%m.%d)"
  fi
fi

GIT_SHA="unknown"
if git -C "$ROOT_DIR" rev-parse --short HEAD >/dev/null 2>&1; then
  GIT_SHA="$(git -C "$ROOT_DIR" rev-parse --short HEAD)"
elif git -C "$MPV_DIR" rev-parse --short HEAD >/dev/null 2>&1; then
  GIT_SHA="$(git -C "$MPV_DIR" rev-parse --short HEAD)"
fi

ARCHIVE_NAME="libmpv-${PLATFORM}-${ARCH}.tar.gz"
STAGING="$(mktemp -d)"
CLI_STAGING="$(mktemp -d)"
trap 'rm -rf "$STAGING" "$CLI_STAGING"' EXIT

mkdir -p "$STAGING/include/mpv" "$STAGING/lib" "$STAGING/META-INF"

# 1. Public libmpv and networking headers
for hdr in client.h render.h render_gl.h render_d3d11.h stream_cb.h; do
  if [ -f "$MPV_DIR/include/mpv/$hdr" ]; then
    cp -p "$MPV_DIR/include/mpv/$hdr" "$STAGING/include/mpv/"
  fi
done
if [ -f "$ROOT_DIR/mpv-net/include/mpv_net.h" ]; then
  cp -p "$ROOT_DIR/mpv-net/include/mpv_net.h" "$STAGING/include/mpv/"
fi

# 2. Notices
if [ -f "$ROOT_DIR/NOTICE.md" ]; then
  cp -p "$ROOT_DIR/NOTICE.md" "$STAGING/NOTICE.md"
fi
for lic in LICENSE.GPL LICENSE.LGPL Copyright; do
  if [ -f "$MPV_DIR/$lic" ]; then
    cp -p "$MPV_DIR/$lic" "$STAGING/META-INF/"
  fi
done

# 3. Platform libraries (+ optional CLI)
case "$PLATFORM" in
  linux|android)
    libs=()
    while IFS= read -r f; do
      [ -n "$f" ] && libs+=("$f")
    done < <(find "$BUILD_DIR" -maxdepth 1 \( -type f -o -type l \) -name 'libmpv.so*' | sort)
    if [ ${#libs[@]} -eq 0 ]; then
      echo "Error: No libmpv.so* found in $BUILD_DIR" >&2
      exit 1
    fi
    cp -a "${libs[@]}" "$STAGING/lib/"
    if [ ! -e "$STAGING/lib/libmpv.so" ]; then
      top_path="$(find "$STAGING/lib" -maxdepth 1 -name 'libmpv.so.*' -type f | sort | tail -n 1 || true)"
      if [ -n "$top_path" ]; then
        ln -sf "$(basename "$top_path")" "$STAGING/lib/libmpv.so"
      fi
    fi

    if [ -n "$BUNDLE_LIBS_DIR" ] && [ -d "$BUNDLE_LIBS_DIR" ]; then
      bundle_libs=()
      while IFS= read -r f; do
        [ -n "$f" ] && bundle_libs+=("$f")
      done < <(find "$BUNDLE_LIBS_DIR" -maxdepth 1 \( -type f -o -type l \) -name '*.so*' | sort)
      [ ${#bundle_libs[@]} -gt 0 ] && cp -a "${bundle_libs[@]}" "$STAGING/lib/"
    fi

    if [ "$PLATFORM" = "android" ] && [ -n "$ANDROID_NDK_HOME_ARG" ]; then
      triple=""
      case "${ANDROID_ABI:-$ARCH}" in
        arm64-v8a)   triple="aarch64-linux-android" ;;
        armeabi-v7a) triple="arm-linux-androideabi" ;;
        x86_64)      triple="x86_64-linux-android" ;;
        x86)         triple="i686-linux-android" ;;
      esac
      if [ -n "$triple" ]; then
        cxx_shared="$(find "$ANDROID_NDK_HOME_ARG/toolchains/llvm/prebuilt" -path "*/$triple/libc++_shared.so" 2>/dev/null | head -n 1 || true)"
        if [ -n "$cxx_shared" ]; then
          cp -p "$cxx_shared" "$STAGING/lib/"
        fi
      fi
    fi

    if command -v patchelf >/dev/null 2>&1 && [ "$PLATFORM" = "linux" ]; then
      find "$STAGING/lib" -maxdepth 1 -type f -name '*.so*' -exec patchelf --set-rpath '$ORIGIN' {} + 2>/dev/null || true
    fi

    if [ "$WITH_CLI" = true ] && [ -f "$BUILD_DIR/mpv" ]; then
      mkdir -p "$CLI_STAGING/bin" "$CLI_STAGING/lib"
      cp -p "$BUILD_DIR/mpv" "$CLI_STAGING/bin/mpv"
      if [ -n "$BUNDLE_LIBS_DIR" ] && [ -d "$BUNDLE_LIBS_DIR" ]; then
        cp -a "$BUNDLE_LIBS_DIR"/*.so* "$CLI_STAGING/lib/" 2>/dev/null || true
      fi
      rmdir "$CLI_STAGING/lib" 2>/dev/null || true
      [ -f "$STAGING/NOTICE.md" ] && cp -p "$STAGING/NOTICE.md" "$CLI_STAGING/NOTICE.md"
      if command -v patchelf >/dev/null 2>&1; then
        patchelf --set-rpath '$ORIGIN/../lib' "$CLI_STAGING/bin/mpv"
        if [ -d "$CLI_STAGING/lib" ]; then
          find "$CLI_STAGING/lib" -maxdepth 1 -type f -name '*.so*' -exec patchelf --set-rpath '$ORIGIN' {} +
        fi
      fi
      tar -czf "$OUT_DIR/mpv-${PLATFORM}-${ARCH}.tar.gz" -C "$CLI_STAGING" .
    fi
    ;;

  windows)
    mkdir -p "$STAGING/bin"
    dlls=()
    for f in "$BUILD_DIR"/libmpv*.dll "$BUILD_DIR"/mpv-*.dll; do
      [ -e "$f" ] && dlls+=("$f")
    done
    implibs=()
    for f in "$BUILD_DIR"/libmpv*.dll.a "$BUILD_DIR"/mpv.lib "$BUILD_DIR"/libmpv.lib "$BUILD_DIR"/libmpv-2.lib; do
      [ -e "$f" ] && implibs+=("$f")
    done
    if [ ${#dlls[@]} -eq 0 ]; then
      echo "Error: No libmpv DLL found in $BUILD_DIR" >&2
      exit 1
    fi
    cp -p "${dlls[@]}" "$STAGING/bin/"
    for jar in "$BUILD_DIR"/libbluray-*.jar; do
      [ -f "$jar" ] && cp -p "$jar" "$STAGING/bin/"
    done
    [ ${#implibs[@]} -gt 0 ] && cp -p "${implibs[@]}" "$STAGING/lib/"
    [ -f "$BUILD_DIR/mpv.def" ] && cp -p "$BUILD_DIR/mpv.def" "$STAGING/lib/"

    if [ -n "$BUNDLE_LIBS_DIR" ] && [ -d "$BUNDLE_LIBS_DIR" ]; then
      cp -p "$BUNDLE_LIBS_DIR"/*.dll "$STAGING/bin/" 2>/dev/null || true
    fi

    if [ "$WITH_CLI" = true ] && [ -f "$BUILD_DIR/mpv.exe" ]; then
      cp -p "$BUILD_DIR/mpv.exe" "$CLI_STAGING/"
      [ -f "$BUILD_DIR/mpv.com" ] && cp -p "$BUILD_DIR/mpv.com" "$CLI_STAGING/"
      for jar in "$STAGING/bin"/libbluray-*.jar; do
        [ -f "$jar" ] && cp -p "$jar" "$CLI_STAGING/"
      done
      if [ -n "$BUNDLE_LIBS_DIR" ] && [ -d "$BUNDLE_LIBS_DIR" ]; then
        cp -p "$BUNDLE_LIBS_DIR"/*.dll "$CLI_STAGING/" 2>/dev/null || true
      fi
      cp -p "$MPV_DIR/etc"/mpv-*.bat "$CLI_STAGING/" 2>/dev/null || true
      [ -f "$STAGING/NOTICE.md" ] && cp -p "$STAGING/NOTICE.md" "$CLI_STAGING/NOTICE.md"
      if command -v zip >/dev/null 2>&1; then
        (cd "$CLI_STAGING" && zip -qr "$OUT_DIR/mpv-${PLATFORM}-${ARCH}.zip" .)
      elif command -v python3 >/dev/null 2>&1; then
        python3 - "$CLI_STAGING" "$OUT_DIR/mpv-${PLATFORM}-${ARCH}.zip" <<'PY'
import os, sys, zipfile
src, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for root, _, files in os.walk(src):
        for f in sorted(files):
            full = os.path.join(root, f)
            zf.write(full, os.path.relpath(full, src))
PY
      else
        tar -czf "$OUT_DIR/mpv-${PLATFORM}-${ARCH}.tar.gz" -C "$CLI_STAGING" .
      fi
    fi
    ;;

  macos)
    dylibs=()
    while IFS= read -r f; do
      [ -n "$f" ] && dylibs+=("$f")
    done < <(find "$BUILD_DIR" -maxdepth 1 \( -type f -o -type l \) -name 'libmpv*.dylib' | sort)
    if [ ${#dylibs[@]} -eq 0 ]; then
      echo "Error: No libmpv*.dylib found in $BUILD_DIR" >&2
      exit 1
    fi
    cp -a "${dylibs[@]}" "$STAGING/lib/"
    if [ ! -e "$STAGING/lib/libmpv.dylib" ]; then
      ver_path="$(find "$STAGING/lib" -maxdepth 1 -name 'libmpv.*.dylib' -type f | sort | tail -n 1 || true)"
      if [ -n "$ver_path" ]; then
        ln -sf "$(basename "$ver_path")" "$STAGING/lib/libmpv.dylib"
      fi
    fi

    if [ -n "$BUNDLE_LIBS_DIR" ] && [ -d "$BUNDLE_LIBS_DIR" ]; then
      cp -a "$BUNDLE_LIBS_DIR"/*.dylib "$STAGING/lib/" 2>/dev/null || true
    fi

    if [ "$WITH_CLI" = true ]; then
      mkdir -p "$CLI_STAGING/bin"
      if [ -d "$BUILD_DIR/mpv.app" ]; then
        cp -a "$BUILD_DIR/mpv.app" "$CLI_STAGING/"
        ln -s ../mpv.app/Contents/MacOS/mpv "$CLI_STAGING/bin/mpv"
      else
        cp -p "$BUILD_DIR/mpv" "$CLI_STAGING/bin/mpv"
        if [ -n "$BUNDLE_LIBS_DIR" ] && [ -d "$BUNDLE_LIBS_DIR" ]; then
          mkdir -p "$CLI_STAGING/lib"
          cp -a "$BUNDLE_LIBS_DIR"/*.dylib "$CLI_STAGING/lib/"
        fi
      fi
      [ -f "$STAGING/NOTICE.md" ] && cp -p "$STAGING/NOTICE.md" "$CLI_STAGING/NOTICE.md"
      tar -czf "$OUT_DIR/mpv-${PLATFORM}-${ARCH}.tar.gz" -C "$CLI_STAGING" .
    fi
    ;;

  ios|iossimulator)
    if [ -f "$BUILD_DIR/libmpv.a" ]; then
      cp -p "$BUILD_DIR/libmpv.a" "$STAGING/lib/"
    fi
    if [ -d "$BUNDLE_LIBS_DIR" ]; then
      cp -p "$BUNDLE_LIBS_DIR"/*.a "$STAGING/lib/" 2>/dev/null || true
    fi
    if ! ls "$STAGING/lib/"*.a >/dev/null 2>&1; then
      echo "Error: No static .a libraries found for iOS packaging" >&2
      exit 1
    fi
    ;;

  *)
    echo "Error: Unsupported platform '$PLATFORM'" >&2
    exit 1
    ;;
esac

# 4. BUILD_INFO metadata
RUST_VER="$(rustc --version 2>/dev/null || echo 'unknown')"
MESON_VER="$(meson --version 2>/dev/null || echo 'unknown')"
{
  echo "PROJECT=mpvx"
  echo "VERSION=${VERSION}"
  echo "COMMIT=${GIT_SHA}"
  echo "PLATFORM=${PLATFORM}"
  echo "ARCH=${ARCH}"
  echo "BUILD_DATE=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "RUST_VERSION=${RUST_VER}"
  echo "MESON_VERSION=${MESON_VER}"
  echo "RENDERER=mpv (gpu/gpu-next, platform dependent)"
  [ -n "$NDK_VERSION" ] && echo "NDK_VERSION=${NDK_VERSION}"
  [ -n "$ANDROID_ABI" ] && echo "ANDROID_ABI=${ANDROID_ABI}"
} > "$STAGING/META-INF/BUILD_INFO.txt"

# 5. Create deterministic archive
tar -czf "$OUT_DIR/$ARCHIVE_NAME" -C "$STAGING" .
echo "Packaged SDK archive: $OUT_DIR/$ARCHIVE_NAME"
if [ "$WITH_CLI" = true ]; then
  ls -lh "$OUT_DIR"/mpv-"${PLATFORM}-${ARCH}".* 2>/dev/null || true
fi
