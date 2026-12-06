"""Check this release workspace on the current Windows, macOS, or Linux host."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys


CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def cargo(*args, capture=False):
    command = ["cargo", *args]
    print("+", *command, flush=True)
    return subprocess.run(
        command, check=True, stdout=subprocess.PIPE if capture else None,
        text=True, encoding="utf-8",
    ).stdout


def graph(*selection):
    # Count active dependencies, not optional compatibility rows in Cargo.lock.
    tree = cargo("tree", *selection, "--prefix", "none", "--edges", "normal,build",
                 "--format", "{p}", capture=True)
    majors = set(re.findall(r"^wgpu v(\d+)\.", tree, re.MULTILINE))
    if majors != {"30"}:
        sys.exit(f"{selection}: expected the shared wgpu 30, found {sorted(majors)}")


def main():
    os.chdir(os.environ.get("WGPU_FLEET_CHECKOUT", Path(__file__).resolve().parents[1]))
    metadata = json.loads(cargo("metadata", "--no-deps", "--format-version", "1", capture=True))
    members = {Path(p["manifest_path"]).parent.resolve() for p in metadata["packages"]}
    for package in metadata["packages"]:
        for dependency in package["dependencies"]:
            name = f"{package['name']} -> {dependency['name']}"
            if dependency.get("path") and Path(dependency["path"]).resolve() not in members:
                sys.exit(f"{name}: path dependency outside this workspace")
            if dependency["source"] not in (None, CRATES_IO) or dependency.get("registry") is not None:
                sys.exit(f"{name}: not a crates.io dependency")
            if ">=" in dependency["req"] and "<" not in dependency["req"]:
                sys.exit(f"{name}: missing upper bound in {dependency['req']}")
    resolved = json.loads(cargo("metadata", "--format-version", "1", capture=True))
    for package in resolved["packages"]:
        if package["id"] not in resolved["workspace_members"] and package["source"] != CRATES_IO:
            sys.exit(f"{package['id']}: resolved outside crates.io")
    # Build the engine implementations, not only their default shells.
    engines = ["--workspace", "--features",
               "cue-weld/cef-runtime,cue-netrender/cpu,cue-netrender/hybrid"]
    graph(*engines)
    cargo("test", *engines)
    # cue-servo is its own workspace: Servo and Genet need different ICU minors.
    servo = ["--manifest-path", "adapters/servo/Cargo.toml", "--features", "servo"]
    graph(*servo)
    cargo("test", *servo)
    # cue-genet and execution-proof are their own workspaces too: they need
    # genet-documents, which is not on crates.io, so these fail until it is.
    for manifest in ("adapters/genet/Cargo.toml", "support/execution-proof/Cargo.toml"):
        cargo("check", "--manifest-path", manifest, "--all-targets")
    cargo("build", "--workspace", "--examples")
    # GTK 3 and 4 own different event loops and may not link together. Build
    # each platform adapter on its own, rather than enabling every feature.
    system_rows = {
        "win32": ["scry-windows"],
        "darwin": [],
        "linux": ["scry-webkitgtk", "scry-webkit6", "scry-wpe"],
    }[sys.platform]
    for feature in system_rows:
        row = ["-p", "cue-scry", "--no-default-features", "--features", feature]
        graph(*row)
        cargo("test", *row, "--lib")
    if sys.platform == "darwin":
        pair = ["-p", "cue-scry", "--features", "same-page-demo"]
        graph(*pair)
        cargo("build", *pair, "--bins")


if __name__ == "__main__":
    main()
