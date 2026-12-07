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

    if [ "$PLATFORM_TYPE" = "android" ]; then
      if [ -f "$TMPDIR/lib/libc++_shared.so" ]; then
        echo "  ✓ lib/libc++_shared.so present"
      else
        echo "  ✗ MISSING: lib/libc++_shared.so"
        ERRORS=$((ERRORS + 1))
      fi

      ANDROID_ARCH="${PLATFORM_ARCH#android-}"
      if { [ "$ANDROID_ARCH" = "arm64-v8a" ] || [ "$ANDROID_ARCH" = "x86_64" ]; } && command -v readelf >/dev/null 2>&1; then
        LOAD_ALIGNS=$(readelf -lW "$TMPDIR/lib/libmpv.so" 2>/dev/null | awk '$1 == "LOAD" {print $NF}' || true)
        BAD_ALIGN=0
        for align in $LOAD_ALIGNS; do
          align_dec=$((align))
          if [ "$align_dec" -lt 16384 ]; then
            BAD_ALIGN=1
          fi
        done
        if [ -z "$LOAD_ALIGNS" ]; then
          echo "  ⚠ Could not read ELF LOAD alignments for lib/libmpv.so"
          WARNINGS=$((WARNINGS + 1))
        elif [ "$BAD_ALIGN" -eq 0 ]; then
          echo "  ✓ 16 KB ELF LOAD alignment verified ($ANDROID_ARCH)"
        else
          echo "  ✗ ELF LOAD alignment < 16 KB (0x4000) in $ANDROID_ARCH: $LOAD_ALIGNS"
          ERRORS=$((ERRORS + 1))
        fi
      fi
    fi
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
    if [ -f "$TMPDIR/lib/libmpv.dll.a" ] || [ -f "$TMPDIR/lib/mpv.lib" ] || [ -f "$TMPDIR/lib/libmpv.lib" ] || [ -f "$TMPDIR/lib/libmpv-2.lib" ]; then
      echo "  ✓ Import library present in lib/"
      HAS_IMPLIB=true
    fi
    if [ "$HAS_IMPLIB" = false ]; then
      echo "  ⚠ No import library found (libmpv.dll.a or mpv.lib)"
      WARNINGS=$((WARNINGS + 1))
    fi

    if [ -f "$TMPDIR/lib/mpv.def" ]; then
      if grep -qiE '^[[:space:]]*LIBRARY[[:space:]]+"?libmpv-2\.dll"?' "$TMPDIR/lib/mpv.def"; then
        echo "  ✓ lib/mpv.def declares LIBRARY libmpv-2.dll"
      else
        echo "  ✗ lib/mpv.def missing LIBRARY \"libmpv-2.dll\" directive (MSVC lib.exe would link mpv.dll)"
        ERRORS=$((ERRORS + 1))
      fi
    fi

    PE_OBJDUMP=""
    if command -v llvm-objdump >/dev/null 2>&1; then
      PE_OBJDUMP="llvm-objdump"
    elif command -v objdump >/dev/null 2>&1; then
      PE_OBJDUMP="objdump"
    fi

    if [ -n "$PE_OBJDUMP" ] && command -v python3 >/dev/null 2>&1 && [ "$HAS_DLL" = true ]; then
      PE_RC=0
      PYTHONIOENCODING=utf-8 python3 - "$TMPDIR/bin" "$PE_OBJDUMP" <<'PY' || PE_RC=$?
import glob, os, re, subprocess, sys

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

bin_dir, tool = sys.argv[1], sys.argv[2]
sys_dlls = {
    "advapi32.dll", "avrt.dll", "bcrypt.dll", "bcryptprimitives.dll", "cfgmgr32.dll",
    "combase.dll", "comctl32.dll", "comdlg32.dll", "crypt32.dll", "cryptbase.dll",
    "d2d1.dll", "d3d9.dll", "d3d11.dll", "d3d12.dll", "d3dcompiler_47.dll",
    "dbghelp.dll", "dnsapi.dll", "dwmapi.dll", "dwrite.dll", "dxgi.dll", "dxva2.dll",
    "evr.dll", "gdi32.dll", "imagehlp.dll", "imm32.dll", "iphlpapi.dll",
    "kernel32.dll", "ksuser.dll", "mf.dll", "mfplat.dll", "mfuuid.dll",
    "msacm32.dll", "msvcrt.dll", "mswsock.dll", "ncrypt.dll", "netapi32.dll",
    "normaliz.dll", "ntdll.dll", "ole32.dll", "oleacc.dll", "oleaut32.dll",
    "opengl32.dll", "powrprof.dll", "propsys.dll", "psapi.dll", "quartz.dll",
    "rpcrt4.dll", "sechost.dll", "secur32.dll", "setupapi.dll", "shcore.dll",
    "shell32.dll", "shfolder.dll", "shlwapi.dll", "strmiids.dll",
    "synchronization.dll", "ucrtbase.dll", "user32.dll", "userenv.dll", "usp10.dll",
    "uxtheme.dll", "version.dll", "winhttp.dll", "wininet.dll", "winmm.dll",
    "winspool.drv", "wldap32.dll", "ws2_32.dll", "wtsapi32.dll",
}
sys_root = os.environ.get("SystemRoot") or os.environ.get("WINDIR")
present = {os.path.basename(p).lower() for p in glob.glob(os.path.join(bin_dir, "*.dll"))}
missing = {}
for dll_path in sorted(glob.glob(os.path.join(bin_dir, "*.dll"))):
    res = subprocess.run([tool, "-p", dll_path], capture_output=True, text=True, errors="replace")
    if res.returncode != 0:
        print(f"  [WARN] Host {tool} cannot inspect {os.path.basename(dll_path)} (skipping PE import check)")
        sys.exit(2)
    for dep in re.findall(r"DLL Name:\s*(\S+)", res.stdout, flags=re.IGNORECASE):
        dl = dep.lower()
        own = os.path.basename(dll_path).lower()
        if dl == own or f"lib{dl}" == own:
            continue
        if dl in present or dl in sys_dlls or dl.startswith(("api-ms-win-", "ext-ms-win-")):
            continue
        if sys_root and os.path.isfile(os.path.join(sys_root, "System32", dl)):
            continue
        missing.setdefault(dep, set()).add(os.path.basename(dll_path))
if missing:
    print("  [FAIL] Missing runtime DLL dependency(ies) in bin/:")
    for dep, parents in sorted(missing.items()):
        print(f"      - {dep} (needed by: {', '.join(sorted(parents))})")
    sys.exit(1)
print(f"  [OK] All non-system PE imports resolved within bin/ ({len(present)} DLLs)")
PY
      if [ "$PE_RC" -eq 2 ]; then
        WARNINGS=$((WARNINGS + 1))
      elif [ "$PE_RC" -ne 0 ]; then
        ERRORS=$((ERRORS + 1))
      fi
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
    elif command -v otool >/dev/null 2>&1; then
      LEAKED_REFS=0
      for dylib in "$TMPDIR"/lib/*.dylib; do
        [ -f "$dylib" ] || continue
        LEAK="$(otool -L "$dylib" 2>/dev/null | tail -n +2 | grep -E '/opt/homebrew/|/usr/local/' || true)"
        if [ -n "$LEAK" ]; then
          echo "  ✗ Non-relocatable Homebrew path in $(basename "$dylib"):"
          printf '%s\n' "$LEAK" | sed 's/^/      /'
          LEAKED_REFS=$((LEAKED_REFS + 1))
        fi
      done
      if [ "$LEAKED_REFS" -eq 0 ]; then
        echo "  ✓ Zero Homebrew/Cellar load paths in lib/*.dylib"
      else
        ERRORS=$((ERRORS + LEAKED_REFS))
      fi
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
elif [ "$PLATFORM_TYPE" = "windows" ]; then
  TARGET_DLL=$(find "$TMPDIR/bin" -maxdepth 1 -name 'libmpv-*.dll' -o -name 'mpv-*.dll' | head -n 1 || true)
  if [ -n "$TARGET_DLL" ]; then
    WIN_EXPORTED=""
    if command -v llvm-readobj >/dev/null 2>&1; then
      WIN_EXPORTED=$(llvm-readobj --coff-exports "$TARGET_DLL" 2>/dev/null | sed -n 's/^[[:space:]]*Name:[[:space:]]*\(mpv_[^[:space:]]*\)/\1/p' | sort -u || true)
    elif command -v objdump >/dev/null 2>&1; then
      WIN_EXPORTED=$(objdump -p "$TARGET_DLL" 2>/dev/null | awk '/^[[:space:]]*\[[[:space:]]*[0-9]+\]/{print $NF}' | grep '^mpv_' | sort -u || true)
    fi
    if [ -n "$WIN_EXPORTED" ] && [ -f "$SYMBOLS_FILE" ]; then
      echo ""
      echo "── Exported Symbols (Windows PE) ──"
      echo "  Total mpv_* symbols: $(echo "$WIN_EXPORTED" | grep -c '^mpv_' || true)"
      MISSING_SYMBOLS=0
      while IFS= read -r symbol; do
        [[ "$symbol" =~ ^#.*$ ]] && continue
        [[ -z "$symbol" ]] && continue
        symbol=$(echo "$symbol" | tr -d '[:space:]')
        if ! echo "$WIN_EXPORTED" | grep -qx "$symbol"; then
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
    fi
  fi
elif [ "$PLATFORM_TYPE" = "macos" ] && [ "$(uname -s)" = "Darwin" ]; then
  TARGET_DYLIB=$(find "$TMPDIR/lib" -maxdepth 1 -name 'libmpv*.dylib' -type f | head -n 1 || true)
  if [ -n "$TARGET_DYLIB" ] && command -v nm >/dev/null 2>&1 && [ -f "$SYMBOLS_FILE" ]; then
    echo ""
    echo "── Exported Symbols (macOS Mach-O) ──"
    MAC_EXPORTED=$(nm -gU "$TARGET_DYLIB" 2>/dev/null | awk '$2 == "T" {sub(/^_/, "", $3); print $3}' | grep '^mpv_' | sort -u || true)
    echo "  Total mpv_* symbols: $(echo "$MAC_EXPORTED" | grep -c '^mpv_' || true)"
    MISSING_SYMBOLS=0
    while IFS= read -r symbol; do
      [[ "$symbol" =~ ^#.*$ ]] && continue
      [[ -z "$symbol" ]] && continue
      symbol=$(echo "$symbol" | tr -d '[:space:]')
      if ! echo "$MAC_EXPORTED" | grep -qx "$symbol"; then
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
