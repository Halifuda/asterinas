#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Write the deterministic squashfs corpus input tree and pseudo file.

Usage: python3 -I -B source_tree.py <target-dir>

Writes <target-dir>/src and <target-dir>/pseudo.txt. File contents are fixed
byte for byte. The pseudo file carries the modes and owners that the
behavior-zero cases rely on, while the source root mode is pinned to 0755 so
the image root inode does not depend on the host umask.
"""

import os
import sys

FILES = {
    "f_root.txt": b"root file\n",
    "f_empty.bin": b"",
    "f_small.txt": b"squashfs zero slice corpus\n",
    "sub/f_nested.txt": b"nested file\n",
    "f_4k.bin": bytes((i * 37 + 11) & 0xFF for i in range(4096)),
    "f_oneblock.bin": bytes((i * 131 + 7) & 0xFF for i in range(100000)),
}

PSEUDO = """\
f_root.txt m 0644 0 0
f_empty.bin m 0644 0 0
f_small.txt m 0600 1234 5678
f_4k.bin m 0644 0 0
f_oneblock.bin m 0644 0 0
sub m 0750 1000 1001
sub/f_nested.txt m 0640 42 43
"""


def write(target_dir):
    """Writes the tree and pseudo file, returning both paths."""
    src = os.path.join(target_dir, "src")
    sub = os.path.join(src, "sub")
    pseudo = os.path.join(target_dir, "pseudo.txt")

    os.makedirs(sub, exist_ok=True)
    os.chmod(src, 0o755)
    os.chmod(sub, 0o755)
    for relative, blob in FILES.items():
        path = os.path.join(src, relative)
        with open(path, "wb") as handle:
            handle.write(blob)
        os.chmod(path, 0o644)
    with open(pseudo, "w", encoding="ascii", newline="\n") as handle:
        handle.write(PSEUDO)
    return src, pseudo


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: source_tree.py <target-dir>")
    write(sys.argv[1])


if __name__ == "__main__":
    main()
