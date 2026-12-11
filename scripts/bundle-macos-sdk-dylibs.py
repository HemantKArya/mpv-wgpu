#!/usr/bin/env python3
"""Bundle non-system macOS dylib dependencies for libmpv into a relocatable SDK lib/ directory.

Rewrites libmpv.2.dylib's install name ID to @rpath/libmpv.2.dylib and all bundled
dependency load commands to @loader_path/<basename>, then ad-hoc codesigns every dylib.
"""

from collections import deque
import os
import re
import shutil
import stat
import subprocess
import sys


SYSTEM_PREFIXES = ("/System/", "/usr/lib/")
SKIP_SUBSTRINGS = ("libobjc.", "libSystem.", "libswift")


def is_external_lib(dep: str, self_basename: str, own_id: str) -> bool:
    if dep == own_id:
        return False
    if any(dep.startswith(p) for p in SYSTEM_PREFIXES):
        return False
    if dep.startswith("@loader_path/") or dep.startswith("@executable_path/"):
        return False
    if any(s in dep for s in SKIP_SUBSTRINGS):
        return False
    if os.path.basename(dep) == self_basename:
        return False
    return True


def get_own_id(objfile: str) -> str:
    out = subprocess.check_output(["otool", "-D", objfile], text=True)
    lines = [l.strip() for l in out.splitlines() if l.strip()]
    return lines[1] if len(lines) >= 2 else ""


def get_rpaths(objfile: str) -> list[str]:
    out = subprocess.check_output(["otool", "-l", objfile], text=True)
    rpaths = []
    loader_dir = os.path.dirname(os.path.abspath(objfile))
    for line in out.splitlines():
        m = re.match(r"^\s*path (.+) \(offset \d+\)$", line)
        if m:
            p = m.group(1).strip()
            if p.startswith("@loader_path"):
                p = os.path.normpath(p.replace("@loader_path", loader_dir, 1))
            rpaths.append(p)
    return rpaths


def get_deps(objfile: str) -> list[str]:
    out = subprocess.check_output(["otool", "-L", objfile], text=True)
    deps = []
    for line in out.splitlines()[1:]:
        if not line.startswith("\t"):
            continue
        dep = line.strip().split()[0]
        deps.append(dep)
    return deps


def resolve_dep(dep: str, rpaths: list[str], fallback_dirs: list[str]) -> str | None:
    if os.path.isabs(dep) and os.path.exists(dep):
        return os.path.realpath(dep)
    if dep.startswith("@rpath/"):
        rel = dep[len("@rpath/"):]
        for base in rpaths + fallback_dirs:
            cand = os.path.join(base, rel)
            if os.path.exists(cand):
                return os.path.realpath(cand)
    return None


def make_writable(path: str) -> None:
    mode = os.stat(path).st_mode
    os.chmod(path, mode | stat.S_IWUSR | stat.S_IRUSR | stat.S_IXUSR)


def main() -> int:
    if len(sys.argv) != 2:
        print(f"Usage: {sys.argv[0]} <sdk_lib_dir>", file=sys.stderr)
        return 1

    lib_dir = os.path.abspath(sys.argv[1])
    if not os.path.isdir(lib_dir):
        print(f"ERROR: directory not found: {lib_dir}", file=sys.stderr)
        return 1

    root_dylibs = [
        os.path.join(lib_dir, f)
        for f in sorted(os.listdir(lib_dir))
        if f.startswith("libmpv") and f.endswith(".dylib") and not os.path.islink(os.path.join(lib_dir, f))
    ]
    if not root_dylibs:
        print(f"ERROR: no libmpv*.dylib found in {lib_dir}", file=sys.stderr)
        return 1

    fallback_dirs = [lib_dir, "/opt/homebrew/lib", "/usr/local/lib"]
    try:
        brew_prefix = subprocess.check_output(["brew", "--prefix"], text=True, stderr=subprocess.DEVNULL).strip()
        if brew_prefix:
            fallback_dirs.insert(1, os.path.join(brew_prefix, "lib"))
    except Exception:
        pass

    bundled: dict[str, str] = {}
    queue: deque[tuple[str, str]] = deque()

    for root in root_dylibs:
        base = os.path.basename(root)
        bundled[base] = root
        queue.append((root, root))

    while queue:
        dest_path, orig_path = queue.popleft()
        self_base = os.path.basename(dest_path)
        make_writable(dest_path)

        own_id = get_own_id(dest_path)
        new_id = f"@rpath/{self_base}" if self_base.startswith("libmpv") else f"@loader_path/{self_base}"
        subprocess.check_call(["install_name_tool", "-id", new_id, dest_path])

        rpaths = get_rpaths(orig_path)
        for dep in get_deps(dest_path):
            if not is_external_lib(dep, self_base, own_id):
                continue
            dep_base = os.path.basename(dep)
            resolved = resolve_dep(dep, rpaths, fallback_dirs)
            if resolved is None:
                print(f"WARNING: could not resolve {dep} (referenced by {self_base})", file=sys.stderr)
                continue

            dep_dest = os.path.join(lib_dir, dep_base)
            if dep_base not in bundled:
                shutil.copy2(resolved, dep_dest)
                make_writable(dep_dest)
                bundled[dep_base] = resolved
                queue.append((dep_dest, resolved))

            subprocess.check_call(
                ["install_name_tool", "-change", dep, f"@loader_path/{dep_base}", dest_path]
            )

    for base in sorted(bundled.keys()):
        target = os.path.join(lib_dir, base)
        subprocess.run(["codesign", "--force", "-s", "-", target], check=False)

    for root in root_dylibs:
        remaining = [
            d for d in get_deps(root)
            if d.startswith("/opt/homebrew/") or d.startswith("/usr/local/")
        ]
        if remaining:
            print(f"ERROR: non-relocatable deps remain in {os.path.basename(root)}: {remaining}", file=sys.stderr)
            return 1

    print(f"Bundled {len(bundled) - len(root_dylibs)} runtime dylib(s) alongside {[os.path.basename(r) for r in root_dylibs]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
