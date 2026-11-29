#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes and input trees for the sparse group.

gen_images.py adds the fixed options (noappend, all-root, one processor, the
frozen timestamps, the pseudo file and no progress). prepare() writes the four
deterministic sparse trees from the old slice-three generator; every hole is a
host hole created with truncate/seek, never written zero bytes.
post_build() derives the three mutated images from
three_b4k_nofrag_noD_noI.sqfs, whose metadata and data are uncompressed.
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))

MiB = 1024 * 1024
BLOCK_4K = 4096
FRAG_BLOCK = 128 * 1024

FOUR_K = "four_k"
ONE_M_PURE = "one_m_pure"
ONE_M_MID = "one_m_mid"
TAILENDS = "tailends"


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_mutate = _load("sqfs_mutate", os.path.join(HERE, "mutate.py"))


def make_path(root, name):
    path = os.path.join(root, name)
    os.makedirs(os.path.dirname(path) or root, exist_ok=True)
    return path


def make_hole(path, size):
    """Creates a file whose whole body is a host hole."""
    with open(path, "wb") as handle:
        handle.truncate(size)
    os.chmod(path, 0o644)


def make_ranges(path, size, chunks):
    """Creates a sparse file of size bytes and writes only the given ranges."""
    with open(path, "wb") as handle:
        handle.truncate(size)
    with open(path, "r+b") as handle:
        for offset, blob in chunks:
            handle.seek(offset)
            handle.write(blob)
    os.chmod(path, 0o644)


def build_four_k(root):
    base = os.path.join(root, FOUR_K)
    os.makedirs(base, exist_ok=True)
    os.chmod(base, 0o755)
    for name, size in (("f_hole100", 100),
                       ("f_hole5000", 5000),
                       ("f_hole10000", 10000),
                       ("f_hole64k", 65536),
                       ("f_hole100001", 100001)):
        make_hole(make_path(base, name), size)
    make_ranges(make_path(base, "f_midhole16k"), 16384,
                [(0, b"M" * BLOCK_4K), (12288, b"N" * BLOCK_4K)])
    make_ranges(make_path(base, "f_tailhole16000"), 16000,
                [(0, b"T" * BLOCK_4K)])
    make_ranges(make_path(base, "f_eof5000"), 5000, [(0, b"E" * 5000)])
    make_ranges(make_path(base, "f_bighole12m"), 12 * MiB,
                [(0, b"G" * BLOCK_4K)])


def build_one_m_pure(root):
    base = os.path.join(root, ONE_M_PURE)
    os.makedirs(base, exist_ok=True)
    os.chmod(base, 0o755)
    make_hole(make_path(base, "f_hole5g"), 5 * 1024 * MiB)


def build_one_m_mid(root):
    base = os.path.join(root, ONE_M_MID)
    os.makedirs(base, exist_ok=True)
    os.chmod(base, 0o755)
    make_ranges(make_path(base, "f_midhole3m"), 3 * MiB,
                [(0, b"A" * MiB), (2 * MiB, b"B" * MiB)])


def build_tailends(root):
    base = os.path.join(root, TAILENDS)
    os.makedirs(base, exist_ok=True)
    os.chmod(base, 0o755)
    make_ranges(make_path(base, "f_hole_frag_tail"), 322144,
                [(0, b"B" * FRAG_BLOCK), (262144, b"C" * 60000)])


def prepare(tree):
    """Writes the four sparse trees plus their empty pseudo files."""
    build_four_k(tree)
    build_one_m_pure(tree)
    build_one_m_mid(tree)
    build_tailends(tree)
    for name in (FOUR_K, ONE_M_PURE, ONE_M_MID, TAILENDS):
        with open(os.path.join(tree, name + ".pseudo"), "w",
                  encoding="ascii") as handle:
            handle.write("")


IMAGES = {
    "three_b4k_nofrag.sqfs": {
        "source": FOUR_K,
        "pseudo": FOUR_K + ".pseudo",
        "options": ["-b", "4096", "-no-fragments"],
    },
    "three_b4k_nofrag_noD_noI.sqfs": {
        "source": FOUR_K,
        "pseudo": FOUR_K + ".pseudo",
        "options": ["-b", "4096", "-no-fragments", "-noD", "-noI"],
    },
    "three_b1m_nofrag_hole5g.sqfs": {
        "source": ONE_M_PURE,
        "pseudo": ONE_M_PURE + ".pseudo",
        "options": ["-b", "1M", "-no-fragments"],
    },
    "three_b1m_nofrag_midhole.sqfs": {
        "source": ONE_M_MID,
        "pseudo": ONE_M_MID + ".pseudo",
        "options": ["-b", "1M", "-no-fragments"],
    },
    "three_tailends_hole_frag.sqfs": {
        "source": TAILENDS,
        "pseudo": TAILENDS + ".pseudo",
        "options": ["-tailends"],
    },
    "three_hole100_sparse101.sqfs": {"derived": True},
    "three_tailhole_bit24.sqfs": {"derived": True},
    "three_tailhole_shared_byte.sqfs": {"derived": True},
}


def post_build(out, names):
    """Derives the three mutated images selected for this build."""
    selected = {name for name in names if IMAGES.get(name, {}).get("derived")}
    if not selected:
        return
    if _mutate.SPARSE_BASE not in names:
        raise SystemExit("sparse base %s is not selected" % _mutate.SPARSE_BASE)
    _mutate.make_sparse_variants(out)
