#!/usr/bin/env python3
"""Stage cross-built Meson tests and run them against the packaged Windows SDK."""

import ctypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile


def stage(source, build, output):
    output.mkdir(parents=True, exist_ok=True)
    tests = json.loads(subprocess.check_output(["meson", "introspect", "--tests", build]))
    manifest = {"source": str(source), "build": str(build), "tests": tests}
    (output / "tests.json").write_text(json.dumps(manifest), encoding="utf-8")
    for artifact in (build / "test").rglob("*"):
        if artifact.suffix in {".exe", ".mkv", ".flac", ".ts"}:
            dest = output / artifact.relative_to(build)
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(artifact, dest)


def load_sdk(dll):
    # Search the DLL's directory and System32. The child process unloads the
    # library on exit before the caller removes the extracted package.
    libmpv = ctypes.WinDLL(str(dll), winmode=0x100 | 0x800)
    libmpv.mpv_client_api_version.restype = ctypes.c_ulong
    if libmpv.mpv_client_api_version() == 0:
        raise RuntimeError("libmpv returned an invalid API version")


def run_tests(source, tests_dir, sdk_bin, env):
    manifest = json.loads((tests_dir / "tests.json").read_text(encoding="utf-8"))

    def relocate(arg):
        for base, target in ((manifest["build"], tests_dir), (manifest["source"], source)):
            if arg == base:
                return str(target)
            if arg.startswith(base + "/"):
                return str(target / arg[len(base) + 1:])
        return arg

    (tests_dir / "test" / "out").mkdir(parents=True, exist_ok=True)
    if not manifest["tests"]:
        raise RuntimeError("No Meson tests in the cross-build")
    for test in manifest["tests"]:
        print(f"Running {test['name']}", flush=True)
        test_env = dict(env, **test["env"])
        test_env["PATH"] = str(sdk_bin) + os.pathsep + env["PATH"]
        subprocess.run(
            [relocate(arg) for arg in test["cmd"]],
            cwd=relocate(test["workdir"]) if test["workdir"] else tests_dir,
            env=test_env,
            check=True,
            timeout=test["timeout"] or 60,
        )
    print(f"{len(manifest['tests'])} Windows tests passed.")


def check_packages(source, tests_dir, dist, arch):
    with tempfile.TemporaryDirectory() as temp:
        sdk = Path(temp) / "sdk"
        cli = Path(temp) / "cli"
        with tarfile.open(dist / f"libmpv-windows-{arch}.tar.gz") as archive:
            archive.extractall(sdk, filter="data")
        with zipfile.ZipFile(dist / f"mpv-windows-{arch}.zip") as archive:
            archive.extractall(cli)
        sdk_bin = sdk / "bin"
        dll = sdk_bin / "libmpv-2.dll"
        if list(sdk.rglob("*.dll")) != [dll] or any(cli.rglob("*.dll")):
            raise RuntimeError("Expected only libmpv-2.dll in the SDK and no DLLs in the CLI")

        env = dict(os.environ, PATH=str(Path(os.environ["SystemRoot"]) / "System32"))
        subprocess.run([sys.executable, __file__, "load", str(dll)], env=env, check=True, timeout=30)
        for player in ("mpv.exe", "mpv.com"):
            subprocess.run(
                [str(cli / player), "--no-config", "--version"],
                cwd=cli, env=env, stdin=subprocess.DEVNULL, check=True, timeout=30,
            )
        run_tests(source, tests_dir, sdk_bin, env)


if __name__ == "__main__":
    action, *args = sys.argv[1:]
    if action == "stage":
        stage(*(Path(arg).resolve() for arg in args))
    elif action == "load":
        load_sdk(Path(args[0]))
    elif action == "check":
        source, tests_dir, dist = (Path(arg).resolve() for arg in args[:3])
        check_packages(source, tests_dir, dist, args[3])
    else:
        raise ValueError(f"Unknown action: {action}")
