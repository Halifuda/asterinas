#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Length-preserving patches for the retained malformed images.

Usage: python3 -I -B mutate.py <source> <target> <offset> <hex-bytes>

Every variant patches one fixed-width field of a built image and keeps the
image length, so the table offsets and block lengths stay valid. The CLI form
is for ad-hoc probes; recipes.py calls the named helpers directly.
"""

import os
import struct
import sys

MAGIC = 0x73717368
BAD_MAGIC = 0x73717369
INODE_TABLE_START_OFF = 64
META_LEN_ZERO = 0x0000
META_LEN_ZERO_OLD = 0x8114
# s_compression in the superblock, and the LZ4 compressor id.
COMPRESSION_OFF = 0x14
LZ4_COMPRESSION = 5
# The LZ4 options metadata block: its 2-byte header and the 8-byte payload
# (version u32, flags u32). The header stores 8 with the uncompressed bit set.
LZ4_OPTIONS_OFF = 0x60
LZ4_OPTIONS_LEN = 0x8008
LZ4_OPTIONS_LEN_TRUNCATED = 0x8004
LZ4_OPTIONS_VERSION_OFF = 0x62
LZ4_OPTIONS_VERSION = 1
LZ4_OPTIONS_VERSION_BAD = 2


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
    current = struct.unpack_from("<H", data, offset)[0]
    _require(current == META_LEN_ZERO_OLD,
             "meta_len_zero base has block header %#x" % current)
    struct.pack_into("<H", data, offset, META_LEN_ZERO)
    _write(os.path.join(images_dir, "seven_meta_len_zero.sqfs"), data)


def lz4_options_absent(images_dir, base="base_noI_noD.sqfs"):
    """Writes lz4_options_absent.sqfs by switching only s_compression to LZ4.

    The base image keeps its flags word, which has no compression-options bit;
    the LZ4 mount path must reject the image with EINVAL.
    """
    data = _read(os.path.join(images_dir, base))
    current = struct.unpack_from("<H", data, COMPRESSION_OFF)[0]
    _require(current != LZ4_COMPRESSION,
             "lz4_options_absent base already has compression %#x" % current)
    struct.pack_into("<H", data, COMPRESSION_OFF, LZ4_COMPRESSION)
    _write(os.path.join(images_dir, "lz4_options_absent.sqfs"), data)


def lz4_options_version(images_dir, base="lz4_one_frag.sqfs"):
    """Writes lz4_bad_options_version.sqfs with the options version set to 2."""
    data = _read(os.path.join(images_dir, base))
    header = struct.unpack_from("<H", data, LZ4_OPTIONS_OFF)[0]
    _require(header == LZ4_OPTIONS_LEN,
             "lz4 options header is %#x, expected %#x" %
             (header, LZ4_OPTIONS_LEN))
    version = struct.unpack_from("<I", data, LZ4_OPTIONS_VERSION_OFF)[0]
    _require(version == LZ4_OPTIONS_VERSION,
             "lz4 options version is %d, expected %d" %
             (version, LZ4_OPTIONS_VERSION))
    struct.pack_into("<I", data, LZ4_OPTIONS_VERSION_OFF,
                     LZ4_OPTIONS_VERSION_BAD)
    _write(os.path.join(images_dir, "lz4_bad_options_version.sqfs"), data)


def lz4_options_len(images_dir, base="lz4_one_frag.sqfs"):
    """Writes lz4_options_truncated.sqfs with a 4-byte options block."""
    data = _read(os.path.join(images_dir, base))
    header = struct.unpack_from("<H", data, LZ4_OPTIONS_OFF)[0]
    _require(header == LZ4_OPTIONS_LEN,
             "lz4 options header is %#x, expected %#x" %
             (header, LZ4_OPTIONS_LEN))
    struct.pack_into("<H", data, LZ4_OPTIONS_OFF, LZ4_OPTIONS_LEN_TRUNCATED)
    _write(os.path.join(images_dir, "lz4_options_truncated.sqfs"), data)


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
