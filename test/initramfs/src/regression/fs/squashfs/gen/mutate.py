#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Length-preserving patches for squashfs images.

Usage: python3 -I -B mutate.py <source> <target> <offset> <hex-bytes>

A mutation changes field bytes without changing the image length, so every
superblock field that records a table offset stays valid. Recipes reuse
apply_patches() when they need more than one field.
"""

import sys


def apply_patches(data, patches):
    """Applies (offset, payload) pairs to a bytes object and returns bytes."""
    patched = bytearray(data)
    for offset, payload in patches:
        if offset < 0 or offset + len(payload) > len(patched):
            raise ValueError("patch outside the image")
        patched[offset:offset + len(payload)] = payload
    return bytes(patched)


def patch_file(source, target, patches):
    """Reads source, applies patches, and writes the result to target."""
    with open(source, "rb") as handle:
        data = handle.read()
    with open(target, "wb") as handle:
        handle.write(apply_patches(data, patches))


def main():
    if len(sys.argv) != 5:
        raise SystemExit("usage: mutate.py <source> <target> <offset> <hex>")
    offset = int(sys.argv[3], 0)
    payload = bytes.fromhex(sys.argv[4])
    patch_file(sys.argv[1], sys.argv[2], [(offset, payload)])


if __name__ == "__main__":
    main()
