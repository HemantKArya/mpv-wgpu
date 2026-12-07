#!/usr/bin/env python3
"""Generate mpv.def (with LIBRARY header) and MSVC/MinGW import library mpv.lib."""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

REQUIRED_EXPORTS = (
    "mpv_create",
    "mpv_wgpu_version",
    "mpv_net_version",
)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dll", required=True, help="Path to built libmpv-2.dll")
    parser.add_argument("--def-out", required=True, help="Output .def file path")
    parser.add_argument("--lib-out", required=True, help="Output import .lib file path")
    parser.add_argument(
        "--dlltool-arch",
        required=True,
        help="Target architecture passed to llvm-dlltool -m (e.g. i386:x86-64 or arm64)",
    )
    args = parser.parse_args()

    out = subprocess.check_output(
        ["llvm-readobj", "--coff-exports", args.dll],
        text=True,
        errors="replace",
    )
    names = sorted(set(re.findall(r"Name:\s+(mpv_\w+)", out)))

    if len(names) < 50:
        print(
            f"Error: expected at least 50 mpv_* exports in {args.dll}, found {len(names)}.",
            file=sys.stderr,
        )
        return 1

    name_set = set(names)
    missing = [sym for sym in REQUIRED_EXPORTS if sym not in name_set]
    if missing:
        print(
            f"Error: missing required exports in {args.dll}: {', '.join(missing)}",
            file=sys.stderr,
        )
        return 1

    dll_name = os.path.basename(args.dll)
    os.makedirs(os.path.dirname(os.path.abspath(args.def_out)), exist_ok=True)
    with open(args.def_out, "w", encoding="utf-8", newline="\n") as f:
        f.write(f'LIBRARY "{dll_name}"\n')
        f.write("EXPORTS\n")
        for sym in names:
            f.write(f"    {sym}\n")

    os.makedirs(os.path.dirname(os.path.abspath(args.lib_out)), exist_ok=True)
    subprocess.check_call([
        "llvm-dlltool",
        "-m", args.dlltool_arch,
        "-D", dll_name,
        "-d", args.def_out,
        "-l", args.lib_out,
    ])
    print(f"Generated {args.def_out} and {args.lib_out} for {dll_name} ({len(names)} exports)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
