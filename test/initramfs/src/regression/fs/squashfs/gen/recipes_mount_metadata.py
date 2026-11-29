#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes for the mount_metadata group.

gen_images.py adds the fixed options (noappend, all-root, one processor, the
frozen timestamps, the pseudo file and no progress); an entry here lists only
the per-image switches. The slice-zero base tree is source_tree.py's "src";
prepare() writes the slice-two trees (small, large, frag, big5g, dirs) and
post_build() derives the 40 bad_* and 12 bad2_* single-field variants.
"""

import hashlib
import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))

SMALL_SIZE = 100
BLK16_BYTES = 16 * 4096
BIGLIST_BLOCKS = 2100
BIGLIST_BLOCK = 4096
FRAG_TAIL_BYTES = 2 * 131072 + 5000
BIG5G_BYTES = 5 * 1024 * 1024 * 1024
BIGDIR_ENTRIES = 2500
LONGDIR_ENTRIES = 300
LONG_NAME = 255


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_mutate = _load("sqfs_mutate", os.path.join(HERE, "mutate.py"))


def pattern(seed, length):
    """Deterministic, incompressible bytes, unique per seed (no dedup)."""
    out = bytearray()
    counter = 0
    while len(out) < length:
        out += hashlib.sha256(b"sqfs-two-%d-%d" % (seed, counter)).digest()
        counter += 1
    return bytes(out[:length])


def repeatable(step, offset, length):
    """Deterministic ramp the gzip compressor shrinks well below raw size."""
    return bytes(((i * step + offset) & 0xFF) for i in range(length))


def write_file(path, blob, mode=0o644):
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(blob)
    os.chmod(path, mode)


def long_name(index):
    return "%03d%s" % (index, "x" * (LONG_NAME - 3))


def build_two_trees(root):
    """Writes the five slice-two trees from the old generator."""
    small = os.path.join(root, "small")
    write_file(os.path.join(small, "f_link.txt"),
               repeatable(3, 1, SMALL_SIZE))
    os.link(os.path.join(small, "f_link.txt"),
            os.path.join(small, "f_link2.txt"))
    write_file(os.path.join(small, "f_empty.bin"), b"")
    os.link(os.path.join(small, "f_empty.bin"),
            os.path.join(small, "f_empty2.bin"))

    large = os.path.join(root, "large")
    write_file(os.path.join(large, "blk16.bin"), pattern(11, BLK16_BYTES))
    os.link(os.path.join(large, "blk16.bin"),
            os.path.join(large, "blk16_link.bin"))
    write_file(os.path.join(large, "biglist.bin"),
               pattern(13, BIGLIST_BLOCKS * BIGLIST_BLOCK))
    os.link(os.path.join(large, "biglist.bin"),
            os.path.join(large, "biglist_link.bin"))
    for index in range(LONGDIR_ENTRIES):
        write_file(os.path.join(large, "longdir", long_name(index)),
                   pattern(2000 + index, 8))

    frag = os.path.join(root, "two_frag")
    write_file(os.path.join(frag, "tail.bin"), pattern(17, FRAG_TAIL_BYTES))
    os.link(os.path.join(frag, "tail.bin"),
            os.path.join(frag, "tail_link.bin"))

    big5g = os.path.join(root, "big5g")
    os.makedirs(big5g, exist_ok=True)
    big5g_path = os.path.join(big5g, "big5g.bin")
    with open(big5g_path, "wb") as handle:
        handle.truncate(BIG5G_BYTES)
    os.chmod(big5g_path, 0o644)

    dirs = os.path.join(root, "dirs")
    for index in range(BIGDIR_ENTRIES):
        write_file(os.path.join(dirs, "bigdir", "m%04d.bin" % index),
                   pattern(1000 + index, 32))
    for index in range(LONGDIR_ENTRIES):
        write_file(os.path.join(dirs, "longdir", long_name(index)),
                   pattern(2000 + index, 8))


def prepare(tree):
    """Writes the slice-two trees plus their empty pseudo files."""
    build_two_trees(tree)
    for name in ("small", "large", "two_frag", "big5g", "dirs"):
        with open(os.path.join(tree, name + ".pseudo"), "w",
                  encoding="ascii") as handle:
            handle.write("")


IMAGES = {
    "base_gzip_nofrag.sqfs": ["-comp", "gzip", "-no-fragments"],
    "base_b4k.sqfs": {
        "source": "src",
        "pseudo": "pseudo.txt",
        "options": ["-comp", "gzip", "-no-fragments", "-b", "4096"],
    },
    "two_basic.sqfs": {
        "source": "small",
        "pseudo": "small.pseudo",
        "options": ["-noI"],
    },
    "two_large.sqfs": {
        "source": "large",
        "pseudo": "large.pseudo",
        "options": ["-noI", "-b", "4096", "-no-fragments"],
    },
    "two_frag.sqfs": {
        "source": "two_frag",
        "pseudo": "two_frag.pseudo",
        "options": ["-noI", "-always-use-fragments"],
    },
    "two_big5g.sqfs": {
        "source": "big5g",
        "pseudo": "big5g.pseudo",
        "options": ["-noI", "-b", "1M", "-no-fragments"],
    },
    "two_dir.sqfs": {
        "source": "dirs",
        "pseudo": "dirs.pseudo",
        "options": ["-noI"],
    },
}

for _name in (
        "bad_magic", "bad_version_major_3", "bad_version_minor_1",
        "bad_compression_0", "bad_compression_2", "bad_compression_3",
        "bad_compression_4", "bad_compression_5", "bad_compression_6",
        "bad_compression_7", "bad_block_size_2m", "bad_block_log_21",
        "bad_block_size_2048", "bad_block_size_log_mismatch",
        "bad_block_size_zero", "bad_root_offset_8193",
        "bad_bytes_used_negative", "bad_bytes_used_beyond_device",
        "bad_inode_table_ge_directory_table",
        "bad_directory_table_past_end", "bad_no_ids_zero",
        "bad_id_table_length", "bad_id_index_gap",
        "bad_root_meta_block_beyond", "bad_root_meta_offset_8192",
        "bad_root_meta_decompress", "bad_root_type_0", "bad_root_type_15",
        "bad_root_inode_number_0", "bad_root_mode_type_bits",
        "bad_file_uid_index", "bad_id_block_header", "bad_file_type_0",
        "bad_file_type_15", "bad_file_mode_type_bits",
        "bad_file_inode_number_0", "bad_dir_count_256",
        "bad_dirent_size_256", "bad_dir_start_block_beyond",
        "bad_file_data_block_beyond", "bad2_sparse_wrap",
        "bad2_dir_index_size", "bad2_dir_index_nonmono",
        "bad2_dir_index_block_oob", "bad2_lreg_size_negative",
        "bad2_lreg_frag_blocksize", "bad2_lreg_frag_zero_size",
        "bad2_lreg_frag_oob", "bad2_lreg_frag_meta",
        "bad2_lreg_frag_reserved", "bad2_biglist_meta_badgzip",
        "bad2_biglist_data_oob"):
    IMAGES[_name + ".sqfs"] = {"derived": True}


def post_build(out, names):
    """Derives the bad_* and bad2_* images selected for this build."""
    selected = set()
    for name in names:
        spec = IMAGES.get(name)
        if isinstance(spec, dict) and spec.get("derived"):
            selected.add(name)
    if not selected:
        return
    zero = {name for name in selected if name.startswith("bad_")}
    two = {name for name in selected if name.startswith("bad2_")}
    if zero:
        if _mutate.ZERO_BASE not in names:
            raise SystemExit("zero base %s is not selected" %
                             _mutate.ZERO_BASE)
        _mutate.make_zero_variants(out, selected)
    if two:
        for base in (_mutate.TWO_BASIC, _mutate.TWO_LARGE, _mutate.TWO_FRAG,
                     _mutate.TWO_DIR):
            if base not in names:
                raise SystemExit("two base %s is not selected" % base)
        _mutate.make_two_variants(out, selected)
