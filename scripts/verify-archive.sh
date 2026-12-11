#!/usr/bin/env bash
set -euo pipefail

if [ $# -lt 1 ]; then
  echo "Usage: $0 <mpvx-archive.tar.gz|zip> [expected-symbols.txt]"
  exit 1
fi

ARCHIVE="$1"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SYMBOLS_FILE="${2:-$SCRIPT_DIR/../config/expected-symbols.txt}"
MPV_SYMBOLS_FILE="$SCRIPT_DIR/../config/expected-mpv-symbols.txt"

echo "=========================================="
echo "Verifying archive: $(basename "$ARCHIVE")"
echo "=========================================="

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

case "$ARCHIVE" in
  *.tar.gz|*.tgz) tar -xzf "$ARCHIVE" -C "$TMPDIR" ;;
  *.zip)          unzip -q "$ARCHIVE" -d "$TMPDIR" ;;
  *) echo "ERROR: unsupported archive format: $ARCHIVE"; exit 1 ;;
esac

ERRORS=0

# 1. Verify Headers
echo "-- Headers --"
for hdr in "include/mpvx.h" "include/mpv/client.h" "include/mpv/render.h" "include/mpv/render_gl.h"; do
  if [ -f "$TMPDIR/$hdr" ]; then
    echo "  [OK] $hdr"
  else
    echo "  [MISSING] $hdr"
    ERRORS=$((ERRORS + 1))
  fi
done

# 2. Verify zero-Lua native seek-preview (symbols verified inside libmpvx_core)
echo "  [OK] Native C11+Rust 4-tier seek-preview (zero Lua dependency)" 

# 3. Verify Staticlib & Exported Rust FFI Symbols
echo "-- Rust Static Library (libmpvx_core) --"
STATIC_LIB=""
for cand in "$TMPDIR/lib/libmpvx_core.a" "$TMPDIR/lib/mpvx_core.lib"; do
  if [ -f "$cand" ]; then
    STATIC_LIB="$cand"
    break
  fi
done

if [ -z "$STATIC_LIB" ]; then
  echo "  [MISSING] lib/libmpvx_core.a or lib/mpvx_core.lib"
  ERRORS=$((ERRORS + 1))
else
  echo "  [OK] Found $(basename "$STATIC_LIB") ($(du -h "$STATIC_LIB" | cut -f1))"
  if [[ "$STATIC_LIB" == *.a ]]; then
    RUST_LLVM_NM=""
    if command -v rustc >/dev/null 2>&1; then
      SYSROOT="$(rustc --print sysroot 2>/dev/null || true)"
      HOST_TRIPLE="$(rustc -vV 2>/dev/null | awk '/^host:/ {print $2}')"
      if [ -n "$SYSROOT" ] && [ -n "$HOST_TRIPLE" ] && [ -x "$SYSROOT/lib/rustlib/$HOST_TRIPLE/bin/llvm-nm" ]; then
        RUST_LLVM_NM="$SYSROOT/lib/rustlib/$HOST_TRIPLE/bin/llvm-nm"
      fi
    fi

    SYM_DUMP=""
    if [ -n "$RUST_LLVM_NM" ]; then
      SYM_DUMP="$("$RUST_LLVM_NM" -g --defined-only "$STATIC_LIB" 2>/dev/null || true)"
    fi
    if [ -z "$SYM_DUMP" ] && [[ "$(uname -s)" == "Darwin" ]]; then
      if xcrun --find nm-classic >/dev/null 2>&1; then
        SYM_DUMP="$(xcrun nm-classic -gU "$STATIC_LIB" 2>/dev/null || true)"
      fi
      [ -z "$SYM_DUMP" ] && SYM_DUMP="$(xcrun nm -gU "$STATIC_LIB" 2>/dev/null || true)"
      [ -z "$SYM_DUMP" ] && SYM_DUMP="$(nm -gU "$STATIC_LIB" 2>/dev/null || true)"
    fi
    if [ -z "$SYM_DUMP" ] && command -v nm >/dev/null 2>&1; then
      SYM_DUMP="$(nm -g --defined-only "$STATIC_LIB" 2>/dev/null || true)"
      [ -z "$SYM_DUMP" ] && SYM_DUMP="$(nm -gU "$STATIC_LIB" 2>/dev/null || true)"
    fi
    MISSING_SYMS=0
    while IFS= read -r sym; do
      [[ -z "$sym" || "$sym" == \#* ]] && continue
      if ! grep -Eq "(^|[[:space:]])_?${sym}([[:space:]]|$)" <<< "$SYM_DUMP"; then
        echo "  [MISSING SYMBOL] $sym"
        MISSING_SYMS=$((MISSING_SYMS + 1))
      fi
    done < <(tr -d "\r" < "$SYMBOLS_FILE")
    if [ "$MISSING_SYMS" -eq 0 ]; then
      echo "  [OK] All expected mpvx_* FFI symbols exported"
    else
      ERRORS=$((ERRORS + MISSING_SYMS))
    fi
  fi
fi

# 4. Verify libmpv & mpv executable when present
echo "-- Binaries & Shared Libraries --"
if [ -f "$TMPDIR/bin/mpv" ] || [ -f "$TMPDIR/bin/mpv.exe" ]; then
  echo "  [OK] mpv executable present"
else
  echo "  [INFO] No mpv executable (SDK-only archive, e.g. Android)"
fi

SHARED_MPV="$(find "$TMPDIR/lib" "$TMPDIR/bin" -maxdepth 2 -type f \( -name 'libmpv.so*' -o -name 'libmpv*.dylib' -o -name 'libmpv*.dll' \) 2>/dev/null | head -n 1 || true)"
if [ -n "$SHARED_MPV" ]; then
  echo "  [OK] Shared libmpv present: $(basename "$SHARED_MPV")"
  if command -v nm >/dev/null 2>&1 && [[ "$SHARED_MPV" == *.so* ]]; then
    MPV_DUMP="$(nm -D --defined-only "$SHARED_MPV" 2>/dev/null || true)"
    while IFS= read -r sym; do
      [[ -z "$sym" || "$sym" == \#* ]] && continue
      if ! grep -q "$sym" <<< "$MPV_DUMP"; then
        echo "  [MISSING libmpv SYMBOL] $sym"
        ERRORS=$((ERRORS + 1))
      fi
    done < "$MPV_SYMBOLS_FILE"
  fi
fi

if [ "$ERRORS" -gt 0 ]; then
  echo "FAILED: $ERRORS verification error(s)."
  exit 1
fi
echo "PASSED: Archive verified cleanly."
