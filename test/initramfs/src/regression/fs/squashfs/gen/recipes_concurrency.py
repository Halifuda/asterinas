#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes for the concurrency group.

gen_images.py adds the fixed options. prepare() writes the slice-six tree from
the old generator; post_build() derives six_bad from six_128k by corrupting one
gzip payload byte of /big.bin block 1 while keeping the block-list word.
"""

import hashlib
import importlib.util
import os
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))

BLOCK_128K = 128 * 1024
BIG_SIZE = 3 * 1024 * 1024 + 11673
HUGE_SIZE = 12 * 1024 * 1024 + 777
DB_SIZE = 2 * BLOCK_128K
MANY_COUNT = 300
MANY_NAME_TAIL = "n" * 190
COMP_BIT_BLOCK = 1 << 24
BLOCK_MASK = COMP_BIT_BLOCK - 1


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_mutate = _load("sqfs_mutate", os.path.join(HERE, "mutate.py"))


def write_pattern(path, size, seed):
    """Writes size bytes of the old generator's deterministic pattern."""
    chunk = bytes(((seed + i) * 37 + (i >> 8)) & 0xFF for i in range(4096))
    with open(path, "wb") as handle:
        left = size
        while left:
            take = min(left, len(chunk))
            handle.write(chunk[:take])
            left -= take


def many_names():
    return ["f%03d_%s" % (index, MANY_NAME_TAIL) for index in range(MANY_COUNT)]


def write_sizes(root):
    lines = []
    for dirpath, _dirnames, filenames in sorted(os.walk(root)):
        for name in sorted(filenames):
            path = os.path.join(dirpath, name)
            relative = os.path.relpath(path, root)
            lines.append("%s\t%d\n" % (relative, os.path.getsize(path)))
    with open(os.path.join(root, "sizes.txt"), "w", encoding="utf-8") as handle:
        handle.writelines(lines)


def prepare(tree):
    """Writes root/ (seven files plus many/) and the empty pseudo file."""
    root = os.path.join(tree, "root")
    many = os.path.join(root, "many")
    os.makedirs(many, exist_ok=True)
    write_pattern(os.path.join(root, "big.bin"), BIG_SIZE, 11)
    write_pattern(os.path.join(root, "huge.bin"), HUGE_SIZE, 23)
    write_pattern(os.path.join(root, "db1.bin"), DB_SIZE, 71)
    write_pattern(os.path.join(root, "db2.bin"), DB_SIZE, 83)
    write_pattern(os.path.join(root, "small1.txt"), 100, 31)
    write_pattern(os.path.join(root, "small2.txt"), 200, 47)
    write_pattern(os.path.join(root, "small3.txt"), 300, 59)
    for index, name in enumerate(many_names()):
        write_pattern(os.path.join(many, name), 16 + (index % 7), 70 + index)
    write_sizes(root)
    with open(os.path.join(tree, "root.pseudo"), "w", encoding="ascii") as handle:
        handle.write("")


IMAGES = {
    "six_128k.sqfs": {
        "source": "root",
        "pseudo": "root.pseudo",
        "options": ["-b", "128K", "-comp", "gzip", "-tailends"],
    },
    "six_4k.sqfs": {
        "source": "root",
        "pseudo": "root.pseudo",
        "options": ["-b", "4096", "-comp", "gzip"],
    },
    "six_bad.sqfs": {"derived": True},
}


def make_bad_variant(images_dir):
    """Corrupts one gzip byte of /big.bin block 1 in a six_128k copy."""
    source = os.path.join(images_dir, "six_128k.sqfs")
    with open(source, "rb") as handle:
        data = bytearray(handle.read())
    img = _mutate.Image(source)
    walk = _mutate.walk_all(img)
    inode = walk["/big.bin"]
    _mutate.require(inode["type"] in (2, 9), "/big.bin is a REG/LREG")
    words = _mutate.block_items(img, inode)
    _mutate.require(len(words) >= 2, "/big.bin has two data blocks")
    _mutate.require(words[1] & COMP_BIT_BLOCK == 0,
                    "/big.bin block 1 is stored compressed")
    stored = words[1] & BLOCK_MASK
    _mutate.require(stored >= 8, "/big.bin block 1 payload is long enough")
    position = inode["start_block"]
    offsets = []
    for word in words:
        offsets.append(position)
        position += word & BLOCK_MASK
    block_offset = offsets[1]

    chosen = None
    for delta in range(stored - 4):
        slot = block_offset + 2 + ((stored // 2 + delta) % (stored - 4))
        original = data[slot]
        trial = bytearray(data)
        trial[slot] = original ^ 0xFF
        try:
            zlib.decompress(bytes(trial[block_offset:block_offset + stored]))
        except zlib.error:
            chosen = (slot, original, original ^ 0xFF)
            break
        continue
    _mutate.require(chosen is not None, "could not corrupt block 1")
    slot, _original, new = chosen
    data[slot] = new
    with open(os.path.join(images_dir, "six_bad.sqfs"), "wb") as handle:
        handle.write(data)


def post_build(out, names):
    if "six_bad.sqfs" not in names:
        return
    if "six_128k.sqfs" not in names:
        raise SystemExit("six_bad base six_128k is not selected")
    make_bad_variant(out)
