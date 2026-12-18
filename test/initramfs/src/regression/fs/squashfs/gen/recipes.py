#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes and input trees for the retained fifteen-image corpus.

gen_images.py adds the fixed options (noappend, all-root, one processor, the
frozen timestamps, the pseudo file and no progress); an entry here lists only
the per-image switches. source_tree.py supplies the slice-zero tree and its
pseudo file; prepare() writes the fragment, sparse and xattr trees. post_build()
applies the two xattr-index patches that four_mixed.sqfs carries in the
checked-in manifest and derives the five malformed images: bad_magic,
seven_meta_len_zero and the three LZ4 option probes.
"""

import hashlib
import importlib.util
import os
import shutil
import socket

HERE = os.path.dirname(os.path.abspath(__file__))

EPOCH = 1700000000
SELINUX = "system_u:object_r:etc_t:s0"
SELINUX_LONG = "S" * 200
MIXED = "mixed"
FOUR_K = "four_k"
ONE_M_PURE = "one_m_pure"
LARGE_DIR = "large_dir"
MiB = 1024 * 1024
GiB = 1024 * MiB
BLOCK_4K = 4096
BIGDIR_COUNT = 400
LARGE_DIR_COUNT = 300
MEDIUM_DIR_COUNT = 200
# Byte offsets of the xattr index field in the two patched inodes.
MIXED_XATTR_INDEX_OFFSETS = (13180, 13204)
# The xattr index field's two states: the value mksquashfs states during
# construction and the no-attribute marker the checked-in image carries.
XATTR_INDEX_SET = b"\x01\x00\x00\x00"
XATTR_INDEX_NONE = b"\xff\xff\xff\xff"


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
        out += hashlib.sha256(b"sqfs-one-%d-%d" % (seed, counter)).digest()
        counter += 1
    return bytes(out[:length])


def repeatable(step, offset, length):
    """Deterministic ramp the gzip compressor shrinks well below raw size."""
    return bytes(((i * step + offset) & 0xFF) for i in range(length))


def write_file(path, data, mode=0o644):
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
        os.chmod(parent, 0o755)
    with open(path, "wb") as handle:
        handle.write(data)
    os.chmod(path, mode)


def write_hole(path, length, mode=0o644):
    with open(path, "wb") as handle:
        handle.truncate(length)
    os.chmod(path, mode)


def write_empty_pseudo(tree, name):
    with open(os.path.join(tree, name + ".pseudo"), "w",
              encoding="ascii") as handle:
        handle.write("")


# ------------------------------------------------------------ fragment tree

FRAG_FILES = {
    "t_shared_a.txt": repeatable(3, 1, 100),
    "t_shared_b.txt": repeatable(5, 2, 200),
    "t_shared_c.txt": repeatable(7, 3, 300),
    "t_empty.bin": b"",
    "t_exact128k.bin": pattern(7, 131072),
    "t_multi.bin": pattern(9, 131072 * 2 + 5000),
}


def build_frag_tree(tree):
    root = os.path.join(tree, "frag")
    os.makedirs(root, exist_ok=True)
    os.chmod(root, 0o755)
    for relative, blob in FRAG_FILES.items():
        path = os.path.join(root, relative)
        with open(path, "wb") as handle:
            handle.write(blob)
        os.chmod(path, 0o644)
    write_empty_pseudo(tree, "frag")


# --------------------------------------------------------------- sparse tree

def make_ranges(path, size, chunks):
    """Creates a sparse file of size bytes and writes only the given ranges."""
    with open(path, "wb") as handle:
        handle.truncate(size)
    with open(path, "r+b") as handle:
        for offset, blob in chunks:
            handle.seek(offset)
            handle.write(blob)
    os.chmod(path, 0o644)


def build_four_k(tree):
    base = os.path.join(tree, FOUR_K)
    os.makedirs(base, exist_ok=True)
    os.chmod(base, 0o755)
    for name, size in (("f_hole100", 100),
                       ("f_hole5000", 5000),
                       ("f_hole10000", 10000),
                       ("f_hole64k", 65536),
                       ("f_hole100001", 100001)):
        write_hole(os.path.join(base, name), size)
    make_ranges(os.path.join(base, "f_midhole16k"), 16384,
                [(0, b"M" * BLOCK_4K), (12288, b"N" * BLOCK_4K)])
    make_ranges(os.path.join(base, "f_tailhole16000"), 16000,
                [(0, b"T" * BLOCK_4K)])
    make_ranges(os.path.join(base, "f_eof5000"), 5000, [(0, b"E" * 5000)])
    make_ranges(os.path.join(base, "f_bighole12m"), 12 * MiB,
                [(0, b"G" * BLOCK_4K)])
    write_empty_pseudo(tree, FOUR_K)


def build_one_m_pure(tree):
    base = os.path.join(tree, ONE_M_PURE)
    os.makedirs(base, exist_ok=True)
    os.chmod(base, 0o755)
    write_hole(os.path.join(base, "f_hole5g"), 5 * GiB)
    write_empty_pseudo(tree, ONE_M_PURE)


# ---------------------------------------------------------------- xattr tree

MIXED_FILES = (
    ("a.txt", b"alpha\n", 0o644),
    ("b.txt", b"beta\n", 0o644),
    ("longselinux.txt", b"x\n", 0o644),
    ("plain.txt", b"plain\n", 0o644),
    ("hard1.txt", b"hard\n", 0o644),
    ("sparse.bin", 100, 0o644),
    ("xdir/f.txt", b"d\n", 0o644),
)
MIXED_HARD_LINKS = (("hard1.txt", "hard2.txt"),)
MIXED_LINKS = (("link", "plain.txt"),)
MIXED_NODES = (("fifo", "fifo"), ("sock", "socket"))
MIXED_HOST_XATTRS = (
    ("a.txt", (("user.short", b"hello"),
               ("user.empty", b""),
               ("user.long", b"L" * 900))),
)
MIXED_PSEUDO = (
    ("dev", "c", 0o644, 5, 1),
    ("ldev", "c", 0o644, 5, 2),
    ("lfifo", "f", 0o644, 0, 0),
)
MIXED_PSEUDO_XATTRS = (
    ("ldev", "trusted.overlay.opaque", b"y"),
    ("lfifo", "trusted.overlay.opaque", b"y"),
    ("xdir", "trusted.overlay.opaque", b"y"),
    ("a.txt", "security.selinux", SELINUX.encode("ascii")),
    ("a.txt", "trusted.overlay.opaque", b"y"),
    ("longselinux.txt", "security.selinux", SELINUX_LONG.encode("ascii")),
)


def set_time(path):
    os.utime(path, (EPOCH, EPOCH), follow_symlinks=False)


def make_dir(path):
    os.makedirs(path, exist_ok=True)
    os.chmod(path, 0o755)
    set_time(path)


def tree_file(path, data, mode):
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
        os.chmod(parent, 0o755)
        set_time(parent)
    with open(path, "wb") as handle:
        handle.write(data)
    os.chmod(path, mode)
    set_time(path)


def make_symlink(path, target):
    if os.path.lexists(path):
        os.unlink(path)
    os.symlink(target, path)
    set_time(path)


def make_fifo(path):
    if os.path.lexists(path):
        os.unlink(path)
    os.mkfifo(path, 0o644)
    os.chmod(path, 0o644)
    set_time(path)


def make_socket(path):
    if os.path.lexists(path):
        os.unlink(path)
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        sock.bind(path)
    finally:
        sock.close()
    os.chmod(path, 0o755)
    set_time(path)


def build_mixed_tree(tree):
    base = os.path.join(tree, MIXED)
    make_dir(base)
    for name, data, mode in MIXED_FILES:
        path = os.path.join(base, name)
        if isinstance(data, int):
            write_hole(path, data, mode)
            set_time(path)
        else:
            tree_file(path, data, mode)
        set_time(os.path.dirname(path) or base)
    for name, target in MIXED_LINKS:
        make_symlink(os.path.join(base, name), target)
        set_time(base)
    for src, dst in MIXED_HARD_LINKS:
        os.link(os.path.join(base, src), os.path.join(base, dst))
        set_time(base)
    for name, kind in MIXED_NODES:
        path = os.path.join(base, name)
        if kind == "fifo":
            make_fifo(path)
        else:
            make_socket(path)
        set_time(base)
    big = os.path.join(base, "bigdir")
    make_dir(big)
    for index in range(BIGDIR_COUNT):
        tree_file(os.path.join(big, "d%03d" % index), b"e\n", 0o644)
    set_time(big)
    set_time(base)
    for path, ordered in MIXED_HOST_XATTRS:
        absolute = os.path.join(base, path)
        for name, value in ordered:
            os.setxattr(absolute, name, value)
    write_empty_pseudo(tree, MIXED)


def build_large_dir_tree(tree):
    """Writes a directory tree exercising large (> 64 KiB) and medium dirs."""
    base = os.path.join(tree, LARGE_DIR)
    if os.path.isdir(base):
        shutil.rmtree(base)
    make_dir(base)
    suffix = "x" * 234
    for subdir, count in (("large", LARGE_DIR_COUNT),
                          ("medium", MEDIUM_DIR_COUNT)):
        directory = os.path.join(base, subdir)
        make_dir(directory)
        for index in range(count):
            name = "e%04d_%s" % (index, suffix)
            tree_file(os.path.join(directory, name), b"", 0o644)
        set_time(directory)
    set_time(base)
    write_empty_pseudo(tree, LARGE_DIR)


def prepare(tree):
    """Writes the fragment, sparse, xattr and large-dir trees and pseudos."""
    for stale in (MIXED, LARGE_DIR):
        if os.path.isdir(os.path.join(tree, stale)):
            shutil.rmtree(os.path.join(tree, stale))
    build_frag_tree(tree)
    build_four_k(tree)
    build_one_m_pure(tree)
    build_mixed_tree(tree)
    build_large_dir_tree(tree)


# --------------------------------------------------------------- image specs

def _p(entries):
    out = []
    for entry in entries:
        out.extend(["-p", entry])
    return out


MIXED_PSEUDO_ARGS = []
for _path, _kind, _mode, _major, _minor in MIXED_PSEUDO:
    if _kind == "f":
        MIXED_PSEUDO_ARGS.append("%s i %o 0 0 f" % (_path, _mode))
    else:
        MIXED_PSEUDO_ARGS.append("%s %s %o 0 0 %d %d" %
                                 (_path, _kind, _mode, _major, _minor))
for _path, _name, _value in MIXED_PSEUDO_XATTRS:
    MIXED_PSEUDO_ARGS.append("%s x %s=%s" %
                             (_path, _name, _value.decode("ascii")))

IMAGES = {
    "base_noI_noD.sqfs": {
        "source": "src",
        "pseudo": "pseudo.txt",
        "options": ["-comp", "gzip", "-no-fragments", "-noI", "-noD"],
    },
    "one_frag.sqfs": {
        "source": "frag",
        "pseudo": "frag.pseudo",
        "options": ["-comp", "gzip"],
    },
    "three_b4k_nofrag.sqfs": {
        "source": FOUR_K,
        "pseudo": FOUR_K + ".pseudo",
        "options": ["-b", "4096", "-no-fragments"],
    },
    "three_b1m_nofrag_hole5g.sqfs": {
        "source": ONE_M_PURE,
        "pseudo": ONE_M_PURE + ".pseudo",
        "options": ["-b", "1M", "-no-fragments"],
    },
    "four_mixed.sqfs": {
        "source": MIXED,
        "pseudo": MIXED + ".pseudo",
        "options": (["-b", "4096", "-comp", "gzip", "-noI", "-noX"] +
                    _p(MIXED_PSEUDO_ARGS)),
    },
    "lz4_one_frag.sqfs": {
        "source": "frag",
        "pseudo": "frag.pseudo",
        "options": ["-comp", "lz4"],
    },
    "lz4_b4k_holes.sqfs": {
        "source": FOUR_K,
        "pseudo": FOUR_K + ".pseudo",
        "options": ["-comp", "lz4", "-b", "4096", "-no-fragments"],
    },
    "lz4_b1m_holes.sqfs": {
        "source": FOUR_K,
        "pseudo": FOUR_K + ".pseudo",
        "options": ["-comp", "lz4", "-b", "1M", "-no-fragments"],
    },
    "lz4_mixed.sqfs": {
        "source": MIXED,
        "pseudo": MIXED + ".pseudo",
        "options": (["-b", "4096", "-comp", "lz4", "-noI", "-noX"] +
                    _p(MIXED_PSEUDO_ARGS)),
    },
    "lz4_hc_one_frag.sqfs": {
        "source": "frag",
        "pseudo": "frag.pseudo",
        "options": ["-comp", "lz4", "-Xhc"],
    },
    "large_dir.sqfs": {
        "source": LARGE_DIR,
        "pseudo": LARGE_DIR + ".pseudo",
        "options": ["-comp", "gzip", "-b", "4096"],
    },
    "lz4_options_absent.sqfs": {"derived": True},
    "lz4_bad_options_version.sqfs": {"derived": True},
    "lz4_options_truncated.sqfs": {"derived": True},
    "bad_magic.sqfs": {"derived": True},
    "seven_meta_len_zero.sqfs": {"derived": True},
}


def _patch_xattr_indexes(images_dir):
    """Clears the two construction xattr indexes four_mixed is checked in with."""
    path = os.path.join(images_dir, "four_mixed.sqfs")
    with open(path, "rb") as handle:
        data = bytearray(handle.read())
    for offset in MIXED_XATTR_INDEX_OFFSETS:
        current = bytes(data[offset:offset + 4])
        if current != XATTR_INDEX_SET:
            raise SystemExit("four_mixed: bytes %s at %d, expected %s" %
                             (current.hex(), offset, XATTR_INDEX_SET.hex()))
        data[offset:offset + 4] = XATTR_INDEX_NONE
    with open(path, "wb") as handle:
        handle.write(data)


def post_build(out, names):
    """Applies the four_mixed patches and derives the seven malformed images."""
    if "four_mixed.sqfs" in names:
        _patch_xattr_indexes(out)
    if "lz4_options_absent.sqfs" in names:
        _mutate.lz4_options_absent(out)
    if "lz4_bad_options_version.sqfs" in names:
        _mutate.lz4_options_version(out)
    if "lz4_options_truncated.sqfs" in names:
        _mutate.lz4_options_len(out)
    if "bad_magic.sqfs" in names:
        _mutate.bad_magic(out)
    if "seven_meta_len_zero.sqfs" in names:
        _mutate.meta_len_zero(out)
