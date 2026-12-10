"""Build the Rust extensions and expose their C headers to Meson."""
import filecmp
import os
from pathlib import Path
import shutil
import subprocess
import sys


def copy_changed(source, destination):
    if not destination.is_file() or not filecmp.cmp(source, destination, shallow=False):
        temporary = destination.with_suffix(destination.suffix + ".tmp")
        shutil.copyfile(source, temporary)
        temporary.replace(destination)


def main():
    cargo, workspace, target_dir, target, out_dir, archive, features, *crates = sys.argv[1:]
    workspace = Path(workspace).resolve()
    target_dir = Path(target_dir).resolve()
    out_dir = Path(out_dir)
    command = [
        cargo, "build", "--release", "--locked", "-p", "mpvx-core",
        "--manifest-path", str(workspace / "Cargo.toml"),
        "--target-dir", str(target_dir),
    ]
    artifacts = target_dir
    if target:
        command.extend(["--target", target])
        artifacts /= target

    env = os.environ.copy()
    env.pop("CARGO_BUILD_TARGET", None)
    if features:
        command.extend(["--features", features])
        if "CARGO_ENCODED_RUSTFLAGS" in env:
            flags = env["CARGO_ENCODED_RUSTFLAGS"]
            env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(filter(None, (flags, "--cfg=reqwest_unstable")))
        else:
            env["RUSTFLAGS"] = (env.get("RUSTFLAGS", "") + " --cfg=reqwest_unstable").strip()
    subprocess.run(command, env=env, check=True)
    copy_changed(artifacts / "release" / archive, out_dir / archive)
    for crate in crates:
        header = f"mpv_{crate}.h"
        copy_changed(workspace / f"mpv-{crate}" / "include" / header, out_dir / header)


if __name__ == "__main__":
    main()
