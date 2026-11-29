#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Build the selected squashfs corpus images with the pinned mksquashfs.

Usage:
  python3 -I -B gen_images.py --mksquashfs PATH --out DIR [--select ci|all]

The tool must report the version in pinned_version.txt. Every image is built
from the same deterministic source tree with one processor and frozen
timestamps; per-image switches come from the recipes_*.py modules. The output
directory is a build directory, never the repository source tree.
"""

import argparse
import glob
import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGE = os.path.dirname(HERE)


def load_module(name, path):
    """Loads a sibling module by path, since -I keeps it off sys.path."""
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def read_lines(path):
    """Returns the non-empty, non-comment lines of a text file."""
    lines = []
    with open(path, "r", encoding="ascii") as handle:
        for line in handle:
            line = line.strip()
            if line and not line.startswith("#"):
                lines.append(line)
    return lines


def sha256_file(path):
    """Returns the hexadecimal SHA-256 of a file."""
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tool_version(path):
    """Returns the first -version line and the version it names."""
    result = subprocess.run([path, "-version"], stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, check=False)
    first = result.stdout.splitlines()[0] if result.stdout else ""
    match = re.search(r"\b(\d+\.\d+\.\d+)\b", first)
    return first, (match.group(1) if match else None)


def selected_images(select, recipes):
    """Returns the image names selected by the ci or all mode."""
    if select == "all":
        return list(recipes)
    names = read_lines(os.path.join(HERE, "ci-images.txt"))
    unknown = [name for name in names if name not in recipes]
    if unknown:
        raise SystemExit("ci-images.txt names unknown recipes: %r" % unknown)
    return names


def load_recipe_modules():
    """Loads every recipes_*.py module in name order."""
    modules = []
    for path in sorted(glob.glob(os.path.join(HERE, "recipes_*.py"))):
        name = os.path.basename(path)[:-3]
        modules.append(load_module(name, path))
    return modules


def merge_recipes(modules):
    """Merges the IMAGES maps of the loaded recipe modules."""
    recipes = {}
    for module in modules:
        for image, spec in module.IMAGES.items():
            if image in recipes:
                raise SystemExit("duplicate recipe for %s" % image)
            recipes[image] = spec
    return recipes


def find_repo_root(start):
    """Returns the nearest ancestor holding .git, or None."""
    path = os.path.abspath(start)
    while True:
        if os.path.isdir(os.path.join(path, ".git")):
            return path
        parent = os.path.dirname(path)
        if parent == path:
            return None
        path = parent


def is_inside(path, parent):
    """Returns True when path is parent or below it, after resolving links."""
    path = os.path.realpath(path)
    parent = os.path.realpath(parent)
    return path == parent or path.startswith(parent + os.sep)


def reject_source_path(out):
    """Refuses --out directories inside the repository source tree."""
    forbidden = [PACKAGE]
    repo = find_repo_root(PACKAGE)
    if repo is not None:
        forbidden.append(os.path.join(repo, "test", "initramfs", "src"))
    for parent in forbidden:
        if is_inside(out, parent):
            raise SystemExit("--out %s is inside the source tree" % out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mksquashfs", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--select", choices=("ci", "all"), default="ci")
    args = parser.parse_args()

    tool = os.path.abspath(args.mksquashfs)
    if not os.access(tool, os.X_OK):
        raise SystemExit("mksquashfs is not executable: %s" % tool)
    first_line, version = tool_version(tool)
    pinned = read_lines(os.path.join(HERE, "pinned_version.txt"))[0]
    if version != pinned:
        raise SystemExit("mksquashfs %r is not the pinned %s" %
                         (first_line, pinned))

    source_tree = load_module("source_tree",
                              os.path.join(HERE, "source_tree.py"))
    modules = load_recipe_modules()
    recipes = merge_recipes(modules)
    names = selected_images(args.select, recipes)

    out = os.path.abspath(args.out)
    reject_source_path(out)
    os.makedirs(out, exist_ok=True)
    stage = os.path.join(out, "_stage")
    if os.path.isdir(stage):
        shutil.rmtree(stage)
    os.makedirs(stage)
    reference = os.path.join(stage, "reference")
    os.makedirs(reference)
    tree = os.path.join(stage, "_tree")
    os.makedirs(tree)
    src, pseudo = source_tree.write(tree)
    for module in modules:
        prepare = getattr(module, "prepare", None)
        if prepare is not None:
            prepare(tree)

    for name in names:
        spec = recipes[name]
        if isinstance(spec, dict):
            if spec.get("derived"):
                continue
            build_src = os.path.join(tree, spec.get("source", "src"))
            build_pseudo = os.path.join(tree, spec.get("pseudo", "pseudo.txt"))
            options = spec.get("options", [])
        else:
            build_src = src
            build_pseudo = pseudo
            options = spec
        target = os.path.join(stage, name)
        command = [tool, build_src, target, "-noappend", "-all-root",
                   "-processors", "1", "-mkfs-time", "1700000000",
                   "-all-time", "1700000000", "-root-time", "1700000000",
                   "-pseudo-override", "-pf", build_pseudo, "-no-progress"]
        command.extend(options)
        log_path = os.path.join(reference, name + ".mksquashfs.txt")
        with open(log_path, "w", encoding="utf-8") as log:
            result = subprocess.run(command, stdout=log,
                                    stderr=subprocess.STDOUT, check=False)
        if result.returncode != 0:
            shutil.rmtree(stage, ignore_errors=True)
            raise SystemExit("mksquashfs failed for %s, see %s" %
                             (name, log_path))
        print("built %s %s %d" % (name, sha256_file(target),
                                  os.path.getsize(target)))

    for module in modules:
        post_build = getattr(module, "post_build", None)
        if post_build is not None:
            post_build(stage, names)
    for name in names:
        spec = recipes[name]
        if isinstance(spec, dict) and spec.get("derived"):
            target = os.path.join(stage, name)
            print("derived %s %s %d" % (name, sha256_file(target),
                                        os.path.getsize(target)))

    with open(os.path.join(stage, "mksquashfs.version"), "w",
              encoding="utf-8", newline="\n") as handle:
        handle.write(first_line + "\n")

    check = os.path.join(HERE, "check_images.py")
    result = subprocess.run([sys.executable, "-I", "-B", check, stage,
                             "--select", args.select], check=False)
    if result.returncode != 0:
        shutil.rmtree(stage, ignore_errors=True)
        raise SystemExit("check_images.py rejected the build")

    for name in os.listdir(out):
        if name.endswith(".sqfs"):
            os.remove(os.path.join(out, name))
    for name in names:
        os.replace(os.path.join(stage, name), os.path.join(out, name))
    for directory in ("reference", "_tree"):
        final = os.path.join(out, directory)
        if os.path.isdir(final):
            shutil.rmtree(final)
        os.replace(os.path.join(stage, directory), final)
    os.replace(os.path.join(stage, "mksquashfs.version"),
               os.path.join(out, "mksquashfs.version"))

    with open(os.path.join(out, ".stamp"), "w", encoding="ascii",
              newline="\n") as handle:
        handle.write(pinned + "\n")
    shutil.rmtree(stage)


if __name__ == "__main__":
    main()
