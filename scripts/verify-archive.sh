#!/usr/bin/env bash
#
# verify-archive.sh — Verify a libmpv prebuilt archive
#
# Usage:
#   ./scripts/verify-archive.sh <archive.tar.gz> [expected-symbols.txt]
#
set -euo pipefail

if [ $# -lt 1 ]; then
  echo "Usage: $0 <archive.tar.gz> [expected-symbols.txt]"
  exit 1
fi

ARCHIVE="$1"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SYMBOLS_FILE="${2:-${SCRIPT_DIR}/../config/expected-symbols.txt}"

echo "══════════════════════════════════════════"
echo "Verifying: $(basename "$ARCHIVE")"
echo "══════════════════════════════════════════"
echo ""

BASENAME=$(basename "$ARCHIVE" .tar.gz)
PLATFORM_ARCH=$(echo "$BASENAME" | sed 's/^libmpv-//')

case "$PLATFORM_ARCH" in
  android-*)       PLATFORM_TYPE="android" ;;
  linux-*)         PLATFORM_TYPE="linux" ;;
  windows-*)       PLATFORM_TYPE="windows" ;;
  macos-*)         PLATFORM_TYPE="macos" ;;
  ios-*)           PLATFORM_TYPE="ios" ;;
  iossimulator-*)  PLATFORM_TYPE="iossimulator" ;;
  *)               PLATFORM_TYPE="unknown" ;;
esac

echo "Platform type: $PLATFORM_TYPE"
echo ""

TMPDIR=$(mktemp -d)
trap 'rm -rf "$TMPDIR"' EXIT

tar -xzf "$ARCHIVE" -C "$TMPDIR"

ERRORS=0
WARNINGS=0

# ── Check 1: Required headers ──
echo "── Headers ──"
REQUIRED_HEADERS=(client.h render.h render_wgpu.h)
OPTIONAL_HEADERS=(stream_cb.h mpv_wgpu.h mpv_net.h)

for hdr in "${REQUIRED_HEADERS[@]}"; do
  if [ -f "$TMPDIR/include/mpv/$hdr" ]; then
    echo "  ✓ include/mpv/$hdr"
  else
    echo "  ✗ MISSING (required): include/mpv/$hdr"
    ERRORS=$((ERRORS + 1))
  fi
done

for hdr in "${OPTIONAL_HEADERS[@]}"; do
  if [ -f "$TMPDIR/include/mpv/$hdr" ]; then
    echo "  ✓ include/mpv/$hdr"
  else
    echo "  ⚠ MISSING (optional): include/mpv/$hdr"
    WARNINGS=$((WARNINGS + 1))
  fi
done

# ── Check 2: Libraries ──
echo ""
echo "── Libraries ──"

case "$PLATFORM_TYPE" in
  android|linux)
    if ls "$TMPDIR"/lib/libmpv.so* 1>/dev/null 2>&1; then
      echo "  ✓ libmpv.so found"
      file "$TMPDIR"/lib/libmpv.so* 2>/dev/null | sed 's/^/    /' || true
    else
      echo "  ✗ MISSING: libmpv.so"
      ERRORS=$((ERRORS + 1))
    fi

    if [ -f "$TMPDIR/lib/libmpv.so" ] && command -v readelf >/dev/null 2>&1; then
      ARCH_INFO=$(readelf -h "$TMPDIR/lib/libmpv.so" 2>/dev/null | grep Machine || true)
      [ -n "$ARCH_INFO" ] && echo "  Architecture: $ARCH_INFO"
    fi

    SO_COUNT=$(find "$TMPDIR/lib" -name '*.so*' | wc -l)
    echo "  Total .so entries: $SO_COUNT"
    ;;

  windows)
    HAS_DLL=false
    if ls "$TMPDIR"/bin/libmpv-*.dll 1>/dev/null 2>&1 || ls "$TMPDIR"/bin/mpv-*.dll 1>/dev/null 2>&1; then
      echo "  ✓ Windows DLL found:"
      ls "$TMPDIR"/bin/*.dll | sed 's/^/    /'
      HAS_DLL=true
    fi
    if [ "$HAS_DLL" = false ]; then
      echo "  ✗ MISSING: libmpv-2.dll or mpv-2.dll in bin/"
      ERRORS=$((ERRORS + 1))
    fi

    HAS_IMPLIB=false
    if [ -f "$TMPDIR/lib/libmpv.dll.a" ] || [ -f "$TMPDIR/lib/mpv.lib" ] || [ -f "$TMPDIR/lib/libmpv.lib" ]; then
      echo "  ✓ Import library present in lib/"
      HAS_IMPLIB=true
    fi
    if [ "$HAS_IMPLIB" = false ]; then
      echo "  ⚠ No import library found (libmpv.dll.a or mpv.lib)"
      WARNINGS=$((WARNINGS + 1))
    fi
    ;;

  macos)
    HAS_LIB=false
    if ls "$TMPDIR"/lib/*.dylib 1>/dev/null 2>&1; then
      echo "  ✓ .dylib files found:"
      ls "$TMPDIR"/lib/*.dylib | sed 's/^/    /'
      HAS_LIB=true
    fi
    if [ "$HAS_LIB" = false ]; then
      echo "  ✗ MISSING: no .dylib in lib/"
      ERRORS=$((ERRORS + 1))
    fi
    ;;

  ios|iossimulator)
    if ls "$TMPDIR"/lib/*.a 1>/dev/null 2>&1; then
      echo "  ✓ .a (static) files found:"
      ls "$TMPDIR"/lib/*.a | sed 's/^/    /'
    else
      echo "  ✗ MISSING: no .a static library in lib/"
      ERRORS=$((ERRORS + 1))
    fi
    ;;

  *)
    echo "  ⚠ Unknown platform, skipping library check"
    WARNINGS=$((WARNINGS + 1))
    ;;
esac

# ── Check 3: Exported symbols (when host nm supports target binary) ──
if [ "$PLATFORM_TYPE" = "linux" ] || [ "$PLATFORM_TYPE" = "android" ]; then
  TARGET_SO=$(find "$TMPDIR/lib" -maxdepth 1 -name 'libmpv.so*' -type f | head -n 1 || true)
  if [ -n "$TARGET_SO" ] && command -v nm >/dev/null 2>&1; then
    echo ""
    echo "── Exported Symbols ──"
    EXPORTED=$(nm -D --defined-only "$TARGET_SO" 2>/dev/null | awk '$2 == "T" {print $3}' | grep '^mpv_' | sort -u || true)
    EXPORTED_COUNT=$(echo "$EXPORTED" | grep -c '^mpv_' || true)
    echo "  Total mpv_* symbols: $EXPORTED_COUNT"

    if [ "$EXPORTED_COUNT" -eq 0 ]; then
      echo "  ⚠ Host nm could not inspect cross-arch ELF symbols (skipping symbol check)"
      WARNINGS=$((WARNINGS + 1))
    elif [ -f "$SYMBOLS_FILE" ]; then
      MISSING_SYMBOLS=0
      while IFS= read -r symbol; do
        [[ "$symbol" =~ ^#.*$ ]] && continue
        [[ -z "$symbol" ]] && continue
        symbol=$(echo "$symbol" | tr -d '[:space:]')
        if ! echo "$EXPORTED" | grep -qx "$symbol"; then
          echo "  ✗ Missing symbol: $symbol"
          MISSING_SYMBOLS=$((MISSING_SYMBOLS + 1))
        fi
      done < "$SYMBOLS_FILE"

      if [ "$MISSING_SYMBOLS" -eq 0 ]; then
        echo "  ✓ All expected symbols present"
      else
        echo "  ✗ $MISSING_SYMBOLS expected symbol(s) missing"
        ERRORS=$((ERRORS + MISSING_SYMBOLS))
      fi

      if [ "$PLATFORM_TYPE" = "android" ]; then
        ALL_DYN_SYMS=$(nm -D --defined-only "$TARGET_SO" 2>/dev/null || true)
        if grep -q ' T av_jni_set_java_vm$' <<< "$ALL_DYN_SYMS"; then
          echo "  ✓ av_jni_set_java_vm exported"
        else
          echo "  ✗ Missing Android JNI symbol: av_jni_set_java_vm"
          ERRORS=$((ERRORS + 1))
        fi
      fi
    fi
  fi
fi

# ── Check 4: Metadata & Notices ──
echo ""
echo "── Metadata ──"
if [ -s "$TMPDIR/NOTICE.md" ]; then
  echo "  ✓ NOTICE.md present"
else
  echo "  ✗ MISSING or empty: NOTICE.md"
  ERRORS=$((ERRORS + 1))
fi

if [ -s "$TMPDIR/META-INF/BUILD_INFO.txt" ]; then
  echo "  ✓ META-INF/BUILD_INFO.txt present"
else
  echo "  ✗ MISSING or empty: META-INF/BUILD_INFO.txt"
  ERRORS=$((ERRORS + 1))
fi

# ── Summary ──
echo ""
echo "══════════════════════════════════════════"
echo "Files: $(find "$TMPDIR" -type f | wc -l)"
echo "Size:  $(du -sh "$TMPDIR" | cut -f1)"
echo ""

if [ "$ERRORS" -gt 0 ]; then
  echo "RESULT: ✗ FAILED ($ERRORS error(s), $WARNINGS warning(s))"
  exit 1
elif [ "$WARNINGS" -gt 0 ]; then
  echo "RESULT: ⚠ PASSED with $WARNINGS warning(s)"
  exit 0
else
  echo "RESULT: ✓ PASSED"
  exit 0
fi
