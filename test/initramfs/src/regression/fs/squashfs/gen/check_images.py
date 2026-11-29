#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Verify built images against images.sha256, optionally rebuilding them.

Usage:
  python3 -I -B check_images.py OUT [--repro --mksquashfs PATH
                                     [--select ci|all]]

Missing, extra, wrong-size and wrong-hash images all fail. --select all checks
every manifest entry (the default); --select ci checks the images named by
ci-images.txt. With --repro a second build is made in a temporary directory
and must match the same selection, which proves that the pinned tool
reproduces the corpus.
"""

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGE = os.path.dirname(HERE)
MANIFEST = os.path.join(PACKAGE, "images.sha256")


def tool_version(path):
    """Returns the first -version line and the version it names."""
    result = subprocess.run([path, "-version"], stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, check=False)
    first = result.stdout.splitlines()[0] if result.stdout else ""
    match = re.search(r"\b(\d+\.\d+\.\d+)\b", first)
    return first, (match.group(1) if match else None)


def check_tool_version(path):
    """Fails unless path reports the version in pinned_version.txt."""
    if not os.access(path, os.X_OK):
        raise SystemExit("mksquashfs is not executable: %s" % path)
    pinned = read_lines(os.path.join(HERE, "pinned_version.txt"))[0]
    first, version = tool_version(path)
    if version != pinned:
        raise SystemExit("mksquashfs %r is not the pinned %s" %
                         (first, pinned))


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


def read_manifest(path):
    """Returns (name, sha256, size) entries from the manifest."""
    entries = []
    with open(path, "r", encoding="ascii") as handle:
        for line in handle:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            fields = line.split()
            if len(fields) != 3 or len(fields[0]) != 64:
                raise SystemExit("bad manifest line: %r" % line)
            entries.append((fields[2], fields[0], int(fields[1])))
    return entries


def selected_entries(entries, select):
    """Returns the manifest entries selected by the ci or all mode."""
    if select == "all":
        return entries
    wanted = set(read_lines(os.path.join(HERE, "ci-images.txt")))
    by_name = {name: (name, digest, size) for name, digest, size in entries}
    missing = sorted(wanted - set(by_name))
    if missing:
        raise SystemExit("manifest lacks CI images: %r" % missing)
    return [by_name[name] for name in sorted(wanted)]


def verify(directory, entries):
    """Returns a list of problems found in directory."""
    problems = []
    names = set()
    for name, digest, size in entries:
        if name in names:
            problems.append("duplicate manifest entry %s" % name)
        names.add(name)
        path = os.path.join(directory, name)
        if not os.path.isfile(path):
            problems.append("missing image %s" % name)
            continue
        actual_size = os.path.getsize(path)
        if actual_size != size:
            problems.append("%s: size %d != %d" % (name, actual_size, size))
            continue
        actual = sha256_file(path)
        if actual != digest:
            problems.append("%s: sha256 %s != %s" % (name, actual, digest))
    extras = sorted(name for name in os.listdir(directory)
                    if name.endswith(".sqfs") and name not in names)
    if extras:
        problems.append("unexpected images: %r" % extras)
    return problems


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out")
    parser.add_argument("--repro", action="store_true")
    parser.add_argument("--mksquashfs")
    parser.add_argument("--select", choices=("ci", "all"), default="all")
    args = parser.parse_args()

    out = os.path.abspath(args.out)
    entries = selected_entries(read_manifest(MANIFEST), args.select)
    problems = verify(out, entries)
    if problems:
        for problem in problems:
            print("FAIL: " + problem)
        return 1

    if args.repro:
        if not args.mksquashfs:
            print("FAIL: --repro needs --mksquashfs")
            return 1
        check_tool_version(os.path.abspath(args.mksquashfs))
        temp = tempfile.mkdtemp(prefix="sqfs-repro-")
        rebuilt = os.path.join(temp, "images")
        try:
            command = [sys.executable, "-I", "-B",
                       os.path.join(HERE, "gen_images.py"),
                       "--mksquashfs", os.path.abspath(args.mksquashfs),
                       "--out", rebuilt, "--select", args.select]
            result = subprocess.run(command, check=False)
            if result.returncode != 0:
                print("FAIL: the second build failed")
                return 1
            problems = verify(rebuilt, entries)
            if problems:
                for problem in problems:
                    print("FAIL: repro " + problem)
                return 1
        finally:
            shutil.rmtree(temp, ignore_errors=True)

    print("OK: %d image(s) verified against %s (select=%s)" %
          (len(entries), MANIFEST, args.select))
    return 0


if __name__ == "__main__":
    sys.exit(main())
