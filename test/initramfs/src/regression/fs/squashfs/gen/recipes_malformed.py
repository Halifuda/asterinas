#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes for the malformed group.

Every seven_* image is one fixed-width byte patch of a checked-in image that
another recipe already builds (base_noI_noD, two_dir, three_b1m_nofrag_hole5g,
one_frag_noID, four_mixed). post_build() verifies the original bytes and
writes only the variants selected for this build. twofive_ext needs no change.
"""

import importlib.util
import os
import struct

HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_xattr = _load("sqfs_recipes_xattr", os.path.join(HERE, "recipes_xattr.py"))

MUTATIONS = [
    ("seven_meta_len_zero.sqfs", "base_noI_noD.sqfs", 104241, 2,
     "1481", "0000"),
    ("seven_meta_len_over.sqfs", "base_noI_noD.sqfs", 104241, 2,
     "1481", "01a0"),
    ("seven_inode_truncated.sqfs", "base_noI_noD.sqfs", 104241, 2,
     "1481", "1381"),
    ("seven_dir_count_256.sqfs", "two_dir.sqfs", 179106, 4,
     "df000000", "00010000"),
    ("seven_dir_name_256.sqfs", "base_noI_noD.sqfs", 104587, 2,
     "0a00", "0001"),
    ("seven_dir_type_8.sqfs", "base_noI_noD.sqfs", 104585, 2,
     "0200", "0800"),
    ("seven_dir_name_nonutf8.sqfs", "base_noI_noD.sqfs", 104589, 1,
     "66", "ff"),
    ("seven_dir_ino_zero.sqfs", "base_noI_noD.sqfs", 104583, 2,
     "0100", "ffff"),
    ("seven_dir_ino_over.sqfs", "base_noI_noD.sqfs", 104583, 2,
     "0100", "ff7f"),
    ("seven_blist_reserved.sqfs", "base_noI_noD.sqfs", 104343, 4,
     "a0860101", "a0860103"),
    ("seven_blist_over_size.sqfs", "base_noI_noD.sqfs", 104343, 4,
     "a0860101", "01000200"),
    ("seven_sparse_meta_bad.sqfs", "three_b1m_nofrag_hole5g.sqfs", 162, 2,
     "1f00", "0100"),
    ("seven_xattr_ids_zero.sqfs", "four_mixed.sqfs", 23311, 4,
     "03000000", "00000000"),
    ("seven_xattr_ids_len.sqfs", "four_mixed.sqfs", 23311, 4,
     "03000000", "01020000"),
    ("seven_xattr_ids_wrap.sqfs", "four_mixed.sqfs", 23311, 4,
     "03000000", "00010010"),
    ("seven_frag_index_overflow.sqfs", "one_frag_noID.sqfs", 16, 4,
     "01000000", "f0ffffff"),
    ("seven_fragment_zero_size.sqfs", "one_frag_noID.sqfs", 399301, 4,
     "54020000", "00000000"),
    ("seven_xattr_record_trunc.sqfs", "four_mixed.sqfs", 23232, 2,
     "0700", "ffff"),
    ("seven_xattr_ool_bad.sqfs", "four_mixed.sqfs", 22931, 8,
     "0000000000000000", "0000ffffffff0000"),
    ("seven_xattr_vsize_big.sqfs", "four_mixed.sqfs", 22897, 4,
     "05000000", "00000080"),
    ("seven_xattr_ref_out.sqfs", "four_mixed.sqfs", 23255, 8,
     "8803000000000000", "0000f70400000000"),
    ("seven_root_offset_8192.sqfs", "base_noI_noD.sqfs", 32, 8,
     "f400000000000000", "0020000000000000"),
]

IMAGES = {name: {"derived": True} for name, *_rest in MUTATIONS}


def _patched_mixed(images_dir):
    """Returns four_mixed with the two construction xattr indexes cleared.

    The xattr recipe owns the in-place patch of four_mixed.sqfs; here the same
    two fields are applied to an in-memory copy so the seven_* images derived
    from four_mixed match the old corpus regardless of post_build order.
    """
    path = os.path.join(images_dir, "four_mixed.sqfs")
    with open(path, "rb") as handle:
        data = handle.read()
    img = _xattr.FourImage(path)
    walk = _xattr._mutate.walk_all(img)
    for name, relative in (("/ldev", 0x18), ("/lfifo", 0x14)):
        inode = walk[name]
        if inode.get("xattr") == _xattr.INVALID_XATTR:
            continue
        data = _xattr._patch_field(img, data, inode, relative, "<I",
                                   _xattr.INVALID_XATTR)
        segments = _xattr._mutate.field_at(img, inode, relative, 4)
        if (struct.unpack_from("<I", data, segments[0]["abs"])[0] !=
                _xattr.INVALID_XATTR):
            raise SystemExit("%s construction patch failed" % name)
    return data


def post_build(out, names):
    """Writes the seven_* variants selected for this build."""
    selected = set(names)
    mixed = None
    for name, base, offset, width, old_hex, new_hex in MUTATIONS:
        if name not in selected:
            continue
        if base not in selected:
            raise SystemExit("seven base %s is not selected" % base)
        if base == "four_mixed.sqfs":
            if mixed is None:
                mixed = _patched_mixed(out)
            data = bytearray(mixed)
        else:
            with open(os.path.join(out, base), "rb") as handle:
                data = bytearray(handle.read())
        current = data[offset:offset + width].hex()
        if current != old_hex:
            raise SystemExit("%s: bytes %s at %d, expected %s" %
                             (name, current, offset, old_hex))
        if len(bytes.fromhex(new_hex)) != width:
            raise SystemExit("%s: new bytes width mismatch" % name)
        data[offset:offset + width] = bytes.fromhex(new_hex)
        with open(os.path.join(out, name), "wb") as handle:
            handle.write(data)
