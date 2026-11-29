#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Compute the CI image list and the expected case count.

Usage: python3 -I -B select_ci.py [--out DIR] [--stats]

ci-images.txt is the single source of the image selection; the case tables say
how many cases each image owns. With --out the script writes ci.list (one
absolute image path per line) and ci.expected (the case count).
"""

import argparse
import glob
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGE = os.path.dirname(HERE)


def read_lines(path):
    """Returns the non-empty, non-comment lines of a text file."""
    lines = []
    with open(path, "r", encoding="ascii") as handle:
        for line in handle:
            line = line.strip()
            if line and not line.startswith("#"):
                lines.append(line)
    return lines


def read_cases(path):
    """Returns the case table rows as lists of fields."""
    rows = []
    with open(path, "r", encoding="utf-8") as handle:
        for line in handle:
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            rows.append(line.split("\t"))
    return rows


def read_all_cases():
    """Returns the rows of every cases_*.tsv table."""
    rows = []
    for path in sorted(glob.glob(os.path.join(PACKAGE, "cases_*.tsv"))):
        rows.extend(read_cases(path))
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out")
    parser.add_argument("--stats", action="store_true")
    args = parser.parse_args()

    if not args.out and not args.stats:
        parser.error("give --out, --stats, or both")

    images = read_lines(os.path.join(HERE, "ci-images.txt"))
    cases = read_all_cases()
    selected = [row for row in cases if row[2] in images]

    for name in images:
        if not any(row[2] == name for row in cases):
            raise SystemExit("no cases for CI image %s" % name)

    if args.out:
        out = os.path.abspath(args.out)
        os.makedirs(out, exist_ok=True)
        with open(os.path.join(out, "ci.list"), "w", encoding="utf-8",
                  newline="\n") as handle:
            for name in images:
                handle.write(os.path.join(out, name) + "\n")
        with open(os.path.join(out, "ci.expected"), "w", encoding="ascii",
                  newline="\n") as handle:
            handle.write("%d\n" % len(selected))

    if args.stats:
        print("images=%d cases=%d" % (len(images), len(selected)))
    elif args.out:
        print("wrote %s/ci.list and ci.expected" % out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
