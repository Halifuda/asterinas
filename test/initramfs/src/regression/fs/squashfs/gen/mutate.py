#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Length-preserving patches for the two retained malformed images.

Usage: python3 -I -B mutate.py <source> <target> <offset> <hex-bytes>

Both variants patch one fixed-width field of base_noI_noD.sqfs and keep the
image length, so the table offsets and block lengths stay valid. The CLI form
is for ad-hoc probes; recipes.py calls the two named helpers directly.
"""

import os
import struct
import sys

MAGIC = 0x73717368
BAD_MAGIC = 0x73717369
INODE_TABLE_START_OFF = 64
META_LEN_ZERO = 0x0000
META_LEN_ZERO_OLD = 0x1481


def _read(path):
    with open(path, "rb") as handle:
        return bytearray(handle.read())


def _write(path, data):
    with open(path, "wb") as handle:
        handle.write(data)


def _require(condition, message):
    if not condition:
        raise SystemExit(message)


def bad_magic(images_dir, base="base_noI_noD.sqfs"):
    """Writes bad_magic.sqfs from base by changing only s_magic."""
    data = _read(os.path.join(images_dir, base))
    current = struct.unpack_from("<I", data, 0)[0]
    _require(current == MAGIC, "bad_magic base has s_magic %#x" % current)
    struct.pack_into("<I", data, 0, BAD_MAGIC)
    _write(os.path.join(images_dir, "bad_magic.sqfs"), data)


def meta_len_zero(images_dir, base="base_noI_noD.sqfs"):
    """Writes seven_meta_len_zero.sqfs from base by zeroing inode block 0."""
    data = _read(os.path.join(images_dir, base))
    offset = struct.unpack_from("<Q", data, INODE_TABLE_START_OFF)[0]
    current = struct.unpack_from(">H", data, offset)[0]
    _require(current == META_LEN_ZERO_OLD,
             "meta_len_zero base has block header %#x" % current)
    struct.pack_into("<H", data, offset, META_LEN_ZERO)
    _write(os.path.join(images_dir, "seven_meta_len_zero.sqfs"), data)


def main():
    if len(sys.argv) != 5:
        raise SystemExit("usage: mutate.py <source> <target> <offset> <hex>")
    data = _read(sys.argv[1])
    offset = int(sys.argv[3], 0)
    new = bytes.fromhex(sys.argv[4])
    data[offset:offset + len(new)] = new
    _write(sys.argv[2], data)


if __name__ == "__main__":
    main()
