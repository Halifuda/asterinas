#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes and input trees for the fragment group.

gen_images.py adds the fixed options (noappend, all-root, one processor, the
frozen timestamps, the pseudo file and no progress). prepare() writes the two
deterministic trees from the old slice-one generator; post_build() derives the
eleven bad1_frag_* images from one_frag_noID.sqfs and base_noI_noD.sqfs.
"""

import hashlib
import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_mutate = _load("sqfs_mutate", os.path.join(HERE, "mutate.py"))

MULTI_BLOCK = 4096
MULTI_TAIL = 3000
MULTI_LAYOUT = (("d0", 200), ("d1", 200), ("d2", 120))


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


FRAG_FILES = {
    "t_shared_a.txt": repeatable(3, 1, 100),
    "t_shared_b.txt": repeatable(5, 2, 200),
    "t_shared_c.txt": repeatable(7, 3, 300),
    "t_empty.bin": b"",
    "t_exact128k.bin": pattern(7, 131072),
    "t_multi.bin": pattern(9, 131072 * 2 + 5000),
}


def write_tree(root, files):
    """Writes files under root with fixed 0644/0755 modes."""
    os.makedirs(root, exist_ok=True)
    os.chmod(root, 0o755)
    for relative, blob in files.items():
        path = os.path.join(root, relative)
        parent = os.path.dirname(path)
        if parent:
            os.makedirs(parent, exist_ok=True)
            os.chmod(parent, 0o755)
        with open(path, "wb") as handle:
            handle.write(blob)
        os.chmod(path, 0o644)


def prepare(tree):
    """Writes the frag and multi trees plus their empty pseudo files."""
    write_tree(os.path.join(tree, "frag"), FRAG_FILES)
    multi = {}
    index = 0
    for dirname, count in MULTI_LAYOUT:
        for _entry in range(count):
            multi["%s/m%04d.bin" % (dirname, index)] = pattern(
                1000 + index, MULTI_BLOCK + MULTI_TAIL)
            index += 1
    write_tree(os.path.join(tree, "multi"), multi)
    for name in ("frag.pseudo", "multi.pseudo"):
        with open(os.path.join(tree, name), "w", encoding="ascii") as handle:
            handle.write("")


IMAGES = {
    "one_frag.sqfs": {
        "source": "frag",
        "pseudo": "frag.pseudo",
        "options": ["-comp", "gzip"],
    },
    "one_frag_af.sqfs": {
        "source": "frag",
        "pseudo": "frag.pseudo",
        "options": ["-comp", "gzip", "-always-use-fragments"],
    },
    "one_frag_noID.sqfs": {
        "source": "frag",
        "pseudo": "frag.pseudo",
        "options": ["-comp", "gzip", "-noI", "-noD"],
    },
    "one_frag_nofrag_unc.sqfs": {
        "source": "frag",
        "pseudo": "frag.pseudo",
        "options": ["-comp", "gzip", "-noI", "-noD", "-noF"],
    },
    "one_frag_multi.sqfs": {
        "source": "multi",
        "pseudo": "multi.pseudo",
        "options": ["-comp", "gzip", "-b", "4096",
                    "-always-use-fragments"],
    },
    "base_noI_noD.sqfs": {
        "source": "src",
        "pseudo": "pseudo.txt",
        "options": ["-comp", "gzip", "-no-fragments", "-noI", "-noD"],
    },
    "bad1_frag_table_len.sqfs": {"derived": True},
    "bad1_frag_index0_hi.sqfs": {"derived": True},
    "bad1_frag_index_oob.sqfs": {"derived": True},
    "bad1_frag_meta_decompress.sqfs": {"derived": True},
    "bad1_frag_item_reserved.sqfs": {"derived": True},
    "bad1_frag_filesize_blocksize.sqfs": {"derived": True},
    "bad1_frag_tail_short.sqfs": {"derived": True},
    "bad1_frag_block_oob.sqfs": {"derived": True},
    "bad1_frag_block_badgzip.sqfs": {"derived": True},
    "bad1_frag_zero_frags_inode.sqfs": {"derived": True},
    "bad1_frag_index_read_oob.sqfs": {"derived": True},
}


def post_build(out, names):
    """Derives the bad1_frag_* images selected for this build."""
    selected = {name for name in names if IMAGES.get(name, {}).get("derived")}
    if not selected:
        return
    for base in (_mutate.FRAG_BASE, _mutate.ZERO_BASE):
        if base not in names:
            raise SystemExit("fragment base %s is not selected" % base)
    _mutate.make_fragment_variants(out)
