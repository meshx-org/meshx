#!/usr/bin/env python3
"""Vendors gpui-ce (GPUI Community Edition) into third_party/gpui-ce.

Copies the crates the shell needs (gpui-ce and gpui_ce_platform, with
everything they depend on by path, dev-dependencies included since Cargo
loads those too) and rewrites the gpui-ce block of the root Cargo.toml's
[workspace.dependencies] to match. MeshX's own changes to gpui-ce are made
in the vendored copy and committed with it; re-vendoring overwrites them, so
carry them over (git diff the old copy first).

  python tools/vendor_gpui_ce.py                       # the pinned revision
  python tools/vendor_gpui_ce.py --rev <commit>        # move to another one
  python tools/vendor_gpui_ce.py --source ~/src/gpui-ce   # a local checkout, as it is
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEST = os.path.join(ROOT, "third_party", "gpui-ce")
REPO = "https://github.com/gpui-ce/gpui-ce"

# Bump deliberately: re-vendor, carry over local changes, build, look at it.
DEFAULT_REV = "b79c04bc78d416fdfde82d08e12b82adbafffb89"

# What the shell uses; the rest is what these need.
ROOTS = ["gpui-ce", "gpui_ce_platform"]

# Files from gpui-ce's root kept beside the crates.
ROOT_FILES = ["LICENSE.md", "README.md", "clippy.toml"]

# Workspace dependencies MeshX moves on from gpui-ce's, kept across
# re-vendors: name -> its entry. Drop one when gpui-ce catches up.
OVERRIDES = {
    # Blitz's accessibility tree (the Html widget's) is AccessKit 0.25: gpui's
    # must be too, so the shell hands it on as it is. The adapters go with it.
    "accesskit": 'accesskit = { version = "0.25.2", features = ["enumn"] }',
    "accesskit_consumer": 'accesskit_consumer = "0.39.3"',
    "accesskit_macos": 'accesskit_macos = "0.27.3"',
    "accesskit_unix": 'accesskit_unix = "0.24.2"',
    "accesskit_windows": 'accesskit_windows = "0.35.3"',
}

BEGIN = "# BEGIN gpui-ce: written by tools/vendor_gpui_ce.py, don't edit by hand"
END = "# END gpui-ce"


def run(args, cwd):
    return subprocess.run(args, cwd=cwd, check=True, capture_output=True, text=True).stdout


def checkout(rev: str, into: str) -> str:
    src = os.path.join(into, "gpui-ce")
    run(["git", "init", "-q", src], into)
    run(["git", "fetch", "-q", "--depth", "1", REPO, rev], src)
    run(["git", "checkout", "-q", "FETCH_HEAD"], src)
    return src


def needed_crates(src: str) -> dict:
    """Package name -> crate directory (relative to src), for ROOTS and their path dependencies."""
    meta = json.loads(run(["cargo", "metadata", "--format-version", "1", "--no-deps"], src))
    packages = {p["name"]: p for p in meta["packages"]}
    needed, stack = {}, list(ROOTS)
    while stack:
        name = stack.pop()
        if name in needed:
            continue
        package = packages[name]
        needed[name] = os.path.relpath(os.path.dirname(package["manifest_path"]), src)
        stack += [d["name"] for d in package["dependencies"] if d.get("path") and d["name"] in packages]
    return needed


def dependency_tables(manifest: dict):
    for key in ("dependencies", "dev-dependencies", "build-dependencies"):
        yield manifest.get(key, {})
    for target in manifest.get("target", {}).values():
        for key in ("dependencies", "dev-dependencies", "build-dependencies"):
            yield target.get(key, {})


def workspace_dependency_names(crate_dirs) -> set:
    names = set()
    for crate_dir in crate_dirs:
        with open(os.path.join(crate_dir, "Cargo.toml"), "rb") as f:
            manifest = tomllib.load(f)
        for table in dependency_tables(manifest):
            names |= {name for name, spec in table.items() if isinstance(spec, dict) and spec.get("workspace")}
    return names


def workspace_dependency_entries(src: str) -> dict:
    """gpui-ce's [workspace.dependencies], name -> its text (entries can span lines)."""
    with open(os.path.join(src, "Cargo.toml")) as f:
        lines = f.read().splitlines()
    start = lines.index("[workspace.dependencies]") + 1
    entries, current, depth = {}, None, 0
    for line in lines[start:]:
        if depth == 0:
            if line.startswith("["):
                break
            match = re.match(r'^"?([A-Za-z0-9_-]+)"?\s*=', line)
            if not match:
                continue
            current = match.group(1)
            entries[current] = []
        entries[current].append(line)
        code = line.split("#", 1)[0]
        depth += code.count("{") + code.count("[") - code.count("}") - code.count("]")
    entries = {name: "\n".join(text) for name, text in entries.items()}

    # Ones written as their own table, `[workspace.dependencies.windows]`.
    tables = {}
    for i, line in enumerate(lines):
        match = re.match(r"^\[workspace\.dependencies\.([A-Za-z0-9_-]+)\]$", line)
        if match:
            end = next((j for j in range(i + 1, len(lines)) if lines[j].startswith("[")), len(lines))
            tables[match.group(1)] = "\n".join(lines[i:end]).rstrip()
    return entries, tables


def write_workspace_block(entries: dict, tables: dict, names: set):
    path = os.path.join(ROOT, "Cargo.toml")
    with open(path) as f:
        text = f.read()
    if BEGIN not in text or END not in text:
        sys.exit(f"{path}: no `{BEGIN}` ... `{END}` block in [workspace.dependencies]")
    missing = names - entries.keys() - tables.keys()
    if missing:
        sys.exit(f"gpui-ce's root Cargo.toml doesn't define: {sorted(missing)}")

    def local(entry):
        entry = entry.replace('path = "./crates/', 'path = "third_party/gpui-ce/crates/')
        return entry.replace('path = "crates/', 'path = "third_party/gpui-ce/crates/')

    entries = {**entries, **{name: entry for name, entry in OVERRIDES.items() if name in entries}}
    # Inline entries first: a table header ends [workspace.dependencies].
    body = [local(entries[name]) for name in sorted(names & entries.keys())]
    body += ["\n" + local(tables[name]) for name in sorted(names & tables.keys())]
    before, rest = text.split(BEGIN, 1)
    _, after = rest.split(END, 1)
    with open(path, "w") as f:
        f.write(before + BEGIN + "\n" + "\n".join(body) + "\n" + END + after)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--rev", default=DEFAULT_REV)
    parser.add_argument("--source", help="a gpui-ce checkout to copy instead of fetching --rev")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory() as tmp:
        if args.source:
            src = os.path.abspath(os.path.expanduser(args.source))
            rev = run(["git", "rev-parse", "HEAD"], src).strip()
        else:
            src, rev = checkout(args.rev, tmp), args.rev
        crates = needed_crates(src)

        if os.path.exists(DEST):
            shutil.rmtree(DEST)
        os.makedirs(os.path.join(DEST, "crates"))
        ignore = shutil.ignore_patterns("target", ".git")
        for crate_dir in sorted(crates.values()):
            shutil.copytree(os.path.join(src, crate_dir), os.path.join(DEST, crate_dir), ignore=ignore)
        for name in ROOT_FILES:
            shutil.copy2(os.path.join(src, name), os.path.join(DEST, name))
        with open(os.path.join(DEST, "REVISION"), "w") as f:
            f.write(f"{REPO} {rev}\n")

        names = workspace_dependency_names(os.path.join(DEST, d) for d in crates.values())
        write_workspace_block(*workspace_dependency_entries(src), names)

        lock = os.path.join(ROOT, "Cargo.lock")
        if not os.path.exists(lock):
            # Start from the versions gpui-ce's CI tested; Cargo trims the rest.
            shutil.copy2(os.path.join(src, "Cargo.lock"), lock)

    print(f"vendored gpui-ce {rev[:10]}: {len(crates)} crates, {len(names)} workspace dependencies")
    for name, crate_dir in sorted(crates.items()):
        print(f"  {name:28} third_party/gpui-ce/{crate_dir}")


if __name__ == "__main__":
    main()
