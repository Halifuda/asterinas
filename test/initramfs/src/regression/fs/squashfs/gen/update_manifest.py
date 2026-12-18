#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Rewrite images.sha256 from a directory of built images.

Usage:
  python3 -I -B update_manifest.py OUT [--manifest PATH] [--init]

Without --init the existing manifest fixes the image set and only the hash and
size columns are rewritten, which is what a tool-version bump needs. --init
collects every .sqfs file in OUT instead.
"""

import argparse
import hashlib
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGE = os.path.dirname(HERE)
DEFAULT_MANIFEST = os.path.join(PACKAGE, "images.sha256")


def sha256_file(path):
    """Returns the hexadecimal SHA-256 of a file."""
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_names(path):
    """Returns the image names of an existing manifest."""
    names = []
    with open(path, "r", encoding="ascii") as handle:
        for line in handle:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            fields = line.split()
            if len(fields) != 3:
                raise SystemExit("bad manifest line: %r" % line)
            names.append(fields[2])
    return names


def collect_names(directory):
    """Returns every .sqfs file name in directory, sorted."""
    return sorted(name for name in os.listdir(directory)
                  if name.endswith(".sqfs"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out")
    parser.add_argument("--manifest", default=DEFAULT_MANIFEST)
    parser.add_argument("--init", action="store_true")
    args = parser.parse_args()

    out = os.path.abspath(args.out)
    if args.init or not os.path.isfile(args.manifest):
        names = collect_names(out)
    else:
        names = read_names(args.manifest)

    lines = []
    for name in names:
        path = os.path.join(out, name)
        if not os.path.isfile(path):
            raise SystemExit("missing image %s" % path)
        lines.append("%s  %d  %s" %
                     (sha256_file(path), os.path.getsize(path), name))

    with open(args.manifest, "w", encoding="ascii", newline="\n") as handle:
        handle.write("\n".join(lines) + ("\n" if lines else ""))
    print("wrote %s: %d image(s)" % (args.manifest, len(lines)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
