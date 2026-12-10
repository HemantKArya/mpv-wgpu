#!/usr/bin/env python3
"""Collect runtime DLLs or check that PE binaries only import Windows system DLLs."""

from __future__ import annotations

import argparse
from collections import deque
import os
import re
import shutil
import subprocess
import sys

WINDOWS_SYSTEM_DLLS = frozenset({
    "advapi32.dll",
    "avrt.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "cfgmgr32.dll",
    "combase.dll",
    "comctl32.dll",
    "comdlg32.dll",
    "crypt32.dll",
    "cryptbase.dll",
    "d2d1.dll",
    "d3d9.dll",
    "d3d11.dll",
    "d3d12.dll",
    "d3dcompiler_47.dll",
    "dbghelp.dll",
    "dnsapi.dll",
    "dwmapi.dll",
    "dwrite.dll",
    "dxgi.dll",
    "dxva2.dll",
    "evr.dll",
    "gdi32.dll",
    "imagehlp.dll",
    "imm32.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "ksuser.dll",
    "mf.dll",
    "mfplat.dll",
    "mfuuid.dll",
    "msacm32.dll",
    "msvcrt.dll",
    "mswsock.dll",
    "ncrypt.dll",
    "netapi32.dll",
    "normaliz.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleacc.dll",
    "oleaut32.dll",
    "opengl32.dll",
    "powrprof.dll",
    "propsys.dll",
    "psapi.dll",
    "quartz.dll",
    "rpcrt4.dll",
    "sechost.dll",
    "secur32.dll",
    "setupapi.dll",
    "shcore.dll",
    "shell32.dll",
    "shfolder.dll",
    "shlwapi.dll",
    "strmiids.dll",
    "synchronization.dll",
    "ucrtbase.dll",
    "user32.dll",
    "userenv.dll",
    "usp10.dll",
    "uxtheme.dll",
    "version.dll",
    "winhttp.dll",
    "wininet.dll",
    "winmm.dll",
    "winspool.drv",
    "wldap32.dll",
    "avicap32.dll",
    "gdiplus.dll",
    "msimg32.dll",
    "wsock32.dll",
    "ws2_32.dll",
    "wtsapi32.dll",
    "xmllite.dll",
})


def is_windows_system_dll(name_lower: str, *, check_host: bool = True) -> bool:
    if name_lower in WINDOWS_SYSTEM_DLLS:
        return True
    if name_lower.startswith(("api-ms-win-", "ext-ms-win-")):
        return True
    if check_host:
        sys_root = os.environ.get("SystemRoot") or os.environ.get("WINDIR")
        if sys_root and os.path.isfile(os.path.join(sys_root, "System32", name_lower)):
            return True
    return False


def resolve_mingw_bin(prefix: str) -> str:
    posix_bin = f"{prefix.rstrip('/')}/bin"
    if shutil.which("cygpath"):
        try:
            win_path = subprocess.check_output(
                ["cygpath", "-w", posix_bin],
                text=True,
                stderr=subprocess.DEVNULL,
            ).strip()
            if win_path and os.path.isdir(win_path):
                return win_path
        except subprocess.CalledProcessError:
            pass
    candidate = os.path.join(prefix, "bin")
    if os.path.isdir(candidate):
        return candidate
    if os.path.isdir(posix_bin):
        return posix_bin
    raise FileNotFoundError(
        f"MSYS2/MinGW bin directory not found for prefix '{prefix}' "
        f"(tried cygpath '{posix_bin}' and '{candidate}')"
    )


def get_pe_imports(binary_path: str) -> list[str]:
    if shutil.which("llvm-readobj"):
        out = subprocess.check_output(
            ["llvm-readobj", "--coff-imports", binary_path],
            text=True,
            errors="replace",
        )
        return re.findall(r"^\s*Name:\s*(\S+\.(?:dll|drv))\s*$", out, flags=re.I | re.M)

    for tool in ("llvm-objdump", "objdump"):
        if shutil.which(tool):
            out = subprocess.check_output(
                [tool, "-p", binary_path],
                text=True,
                errors="replace",
            )
            return re.findall(r"DLL Name:\s*(\S+)", out, flags=re.IGNORECASE)

    raise RuntimeError(
        "No PE inspection tool found (tried llvm-objdump, objdump, llvm-readobj)."
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--out-dir", help="Directory to copy collected DLLs into")
    mode.add_argument("--verify-static", action="store_true", help="Reject non-system DLL imports")
    parser.add_argument(
        "--mingw-prefix",
        default=os.environ.get("MINGW_PREFIX", "/clang64"),
        help="MSYS2/MinGW prefix (e.g. /clang64 or /clangarm64)",
    )
    parser.add_argument("binaries", nargs="+", help="Root PE binaries to inspect")
    args = parser.parse_args()

    if args.verify_static:
        failed = False
        for binary in args.binaries:
            imports = get_pe_imports(binary)
            if not imports:
                raise RuntimeError(f"No PE imports found in {binary}")
            external = sorted({
                name.lower() for name in imports
                if not is_windows_system_dll(name.lower(), check_host=False)
            })
            if external:
                print(f"{binary} imports non-system DLLs: {', '.join(external)}", file=sys.stderr)
                failed = True
            else:
                print(f"{binary}: only Windows system DLL imports")
        return int(failed)

    mingw_bin = resolve_mingw_bin(args.mingw_prefix)
    dll_map: dict[str, str] = {}
    for entry in sorted(os.listdir(mingw_bin)):
        if entry.lower().endswith(".dll"):
            dll_map[entry.lower()] = os.path.join(mingw_bin, entry)

    os.makedirs(args.out_dir, exist_ok=True)

    root_names = {os.path.basename(b).lower() for b in args.binaries}
    queue: deque[str] = deque()
    for binary in args.binaries:
        if os.path.exists(binary):
            queue.append(binary)

    if not queue:
        print("Error: none of the specified input binaries exist.", file=sys.stderr)
        return 1

    copied: list[str] = []
    seen_copied: set[str] = set()
    visited_bins: set[str] = set()
    unresolved: dict[str, set[str]] = {}

    while queue:
        current = queue.popleft()
        norm_current = os.path.normcase(os.path.abspath(current))
        if norm_current in visited_bins:
            continue
        visited_bins.add(norm_current)

        current_base = os.path.basename(current).lower()
        for dep in get_pe_imports(current):
            dep_lower = dep.lower()
            if dep_lower in root_names:
                continue
            # Some DLLs (e.g. Rust cdylibs like libdovi.dll / librav1e.dll) embed their own
            # export name without the "lib" prefix (dovi.dll / rav1e.dll) which PE dumpers
            # list as a "DLL Name"; that is a self-reference, not a real dependency.
            if dep_lower == current_base or f"lib{dep_lower}" == current_base:
                continue
            if dep_lower in dll_map:
                src_path = dll_map[dep_lower]
                if dep_lower not in seen_copied:
                    seen_copied.add(dep_lower)
                    dest_path = os.path.join(args.out_dir, os.path.basename(src_path))
                    shutil.copy2(src_path, dest_path)
                    copied.append(os.path.basename(src_path))
                queue.append(src_path)
            elif not is_windows_system_dll(dep_lower):
                unresolved.setdefault(dep, set()).add(os.path.basename(current))

    if unresolved:
        print("Error: unresolved non-system DLL imports:", file=sys.stderr)
        for dep, parents in sorted(unresolved.items()):
            print(f"  - {dep} (imported by: {', '.join(sorted(parents))})", file=sys.stderr)
        return 1

    if not copied:
        print(
            f"0 extra MSYS2 runtime DLLs required from '{mingw_bin}' "
            "(all non-system dependencies are statically linked)."
        )
        return 0

    print(f"Collected {len(copied)} MSYS2 runtime DLLs from {mingw_bin}:")
    for name in sorted(copied):
        print(f"  - {name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
