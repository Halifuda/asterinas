#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes and input trees for the xattr group.

gen_images.py adds the fixed options (noappend, all-root, one processor, the
frozen timestamps and no progress). prepare() writes the five slice-four trees
from the old generator; four_patchbase.img is built as an internal non-.sqfs
base (so it is not a corpus image) and post_build() derives four_mixed's two
construction patches plus the six single-field mutations from it.
"""

import importlib.util
import os
import shutil
import socket
import struct

HERE = os.path.dirname(os.path.abspath(__file__))

MIXED = "mixed"
ALLTYPES = "alltypes"
NO_XATTR = "no_xattr"
IDS700 = "ids700"
PATCHBASE = "patchbase"

EPOCH = 1700000000
SELINUX = "system_u:object_r:etc_t:s0"
SELINUX_LONG = "S" * 200
IDS700_COUNT = 700
IDS700_VALUE_LEN = 64
BIGDIR_COUNT = 400
INVALID_XATTR = 0xFFFFFFFF
NO_TABLE = 0xFFFFFFFFFFFFFFFF
META_SIZE = 8192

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

ALLTYPES_FILES = (("target.txt", b"t\n", 0o644),)
ALLTYPES_LINKS = (("link", "target.txt"),)
ALLTYPES_NODES = (("fifo", "fifo"), ("sock", "socket"))
ALLTYPES_PSEUDO_NODES = (("cdev", "c", 0o644, 5, 1),
                         ("bdev", "b", 0o644, 7, 0))

NO_XATTR_FILES = (("plain.txt", b"p\n", 0o644),
                  ("basic.txt", b"b\n", 0o644))
NO_XATTR_HARD_LINKS = (("basic.txt", "lreg.txt"),)
NO_XATTR_LINKS = (("link", "plain.txt"),)
NO_XATTR_NODES = (("fifo", "fifo"), ("sock", "socket"))
NO_XATTR_PSEUDO_NODES = (("dev", "c", 0o644, 5, 1),)

PATCHBASE_FILES = (
    ("with_xattr.txt", b"hi", 0o644),
    ("dup.txt", b"d\n", 0o644),
    ("unk.txt", b"u\n", 0o644),
    ("bit9.txt", b"b\n", 0o644),
)
PATCHBASE_HOST_XATTRS = (
    ("with_xattr.txt", (("user.x", b"v" * 300),)),
    ("dup.txt", (("user.aa", b"first"), ("user.bb", b"second"))),
    ("unk.txt", (("user.aa", b"keep"), ("user.zz", b"gone"))),
    ("bit9.txt", (("user.aa", b"keep"),)),
)
PATCHBASE_PSEUDO_XATTRS = (
    ("bit9.txt", "security.selinux", SELINUX.encode("ascii")),
)


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_mutate = _load("sqfs_mutate", os.path.join(HERE, "mutate.py"))


class FourImage(_mutate.Image):
    """Adds the xattr id table and record walk to the shared reader."""

    def __init__(self, path):
        super().__init__(path)
        self.table = self._xattr_table()

    def _xattr_table(self):
        start = self.xattr_id_table_start
        if start == NO_TABLE:
            return None
        table_start, ids, unused = struct.unpack_from("<QII", self.data, start)
        if unused != 0:
            raise _mutate.SquashfsError("xattr id table unused is %#x" % unused)
        count = (ids * 16 + META_SIZE - 1) // META_SIZE
        indexes = struct.unpack_from("<%dQ" % count, self.data, start + 16)
        entries = []
        for index in range(ids):
            block = indexes[index * 16 // META_SIZE]
            off = (index * 16) % META_SIZE
            raw, _ = self.meta_read(block, off, 16)
            xattr, entry_count, size = struct.unpack("<QII", raw)
            entries.append({"xattr": xattr, "count": entry_count,
                            "size": size, "block": block, "off": off})
        return {"table_start": table_start, "ids": ids, "entries": entries}

    def records(self, index):
        entry = self.table["entries"][index]
        if entry["count"] > 100000:
            raise _mutate.SquashfsError("negative xattr count")
        block = self.table["table_start"] + (entry["xattr"] >> 16)
        off = entry["xattr"] & 0xFFFF
        records = []
        for _index in range(entry["count"]):
            type_pos = (block, off)
            raw, (block, off) = self.meta_read(block, off, 4)
            ftype, name_size = struct.unpack("<HH", raw)
            name_pos = (block, off)
            name, (block, off) = self.meta_read(block, off, name_size)
            raw, (block, off) = self.meta_read(block, off, 4)
            vsize = struct.unpack("<I", raw)[0]
            if ftype & 0x0100:
                raw, (block, off) = self.meta_read(block, off, 8)
                ref = struct.unpack("<Q", raw)[0]
                target = (self.table["table_start"] + (ref >> 16),
                          ref & 0xFFFF)
                raw, (tblock, toff) = self.meta_read(target[0], target[1], 4)
                target_vsize = struct.unpack("<I", raw)[0]
                value, _ = self.meta_read(tblock, toff, target_vsize)
            else:
                value, (block, off) = self.meta_read(block, off, vsize)
            records.append({"type": ftype, "name": name, "value": value,
                            "type_pos": type_pos, "name_pos": name_pos})
        return records

    def xattr_size(self, inode):
        if self.table is None or inode.get("xattr") in (None, INVALID_XATTR):
            return None
        if inode["xattr"] >= self.table["ids"]:
            return "OUT-OF-RANGE"
        return self.table["entries"][inode["xattr"]]["size"]


def set_time(path):
    os.utime(path, (EPOCH, EPOCH), follow_symlinks=False)


def make_dir(path):
    os.makedirs(path, exist_ok=True)
    os.chmod(path, 0o755)
    set_time(path)


def write_file(path, data, mode):
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
        os.chmod(parent, 0o755)
        set_time(parent)
    with open(path, "wb") as handle:
        handle.write(data)
    os.chmod(path, mode)
    set_time(path)


def write_hole(path, length, mode):
    with open(path, "wb") as handle:
        handle.truncate(length)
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


def build_tree(root, rel, files, links, nodes, hard_links=(),
               host_xattrs=(), bigdir=None, ids700=False):
    base = os.path.join(root, rel)
    make_dir(base)
    for name, data, mode in files:
        path = os.path.join(base, name)
        if isinstance(data, int):
            write_hole(path, data, mode)
        else:
            write_file(path, data, mode)
        set_time(os.path.dirname(path) or base)
    for name, target in links:
        make_symlink(os.path.join(base, name), target)
        set_time(base)
    for src, dst in hard_links:
        os.link(os.path.join(base, src), os.path.join(base, dst))
        set_time(base)
    for name, kind in nodes:
        path = os.path.join(base, name)
        if kind == "fifo":
            make_fifo(path)
        else:
            make_socket(path)
        set_time(base)
    if bigdir is not None:
        big = os.path.join(base, "bigdir")
        make_dir(big)
        for index in range(bigdir):
            write_file(os.path.join(big, "d%03d" % index), b"e\n", 0o644)
        set_time(big)
        set_time(base)
    if ids700:
        for index in range(IDS700_COUNT):
            name = "f%03d" % index
            path = os.path.join(base, name)
            write_file(path, b"v\n", 0o644)
            os.setxattr(path, "user.k%03d" % index,
                        bytes([65 + index % 26]) * IDS700_VALUE_LEN)
            set_time(path)
        set_time(base)
    for path, ordered in host_xattrs:
        absolute = os.path.join(base, path)
        for name, value in ordered:
            os.setxattr(absolute, name, value)


def prepare(tree):
    """Writes the five slice-four trees and their empty pseudo files."""
    if os.path.isdir(os.path.join(tree, MIXED)):
        shutil.rmtree(os.path.join(tree, MIXED))
    build_tree(tree, MIXED, MIXED_FILES, MIXED_LINKS, MIXED_NODES,
               hard_links=MIXED_HARD_LINKS, host_xattrs=MIXED_HOST_XATTRS,
               bigdir=BIGDIR_COUNT)
    build_tree(tree, ALLTYPES, ALLTYPES_FILES, ALLTYPES_LINKS, ALLTYPES_NODES)
    build_tree(tree, NO_XATTR, NO_XATTR_FILES, NO_XATTR_LINKS, NO_XATTR_NODES,
               hard_links=NO_XATTR_HARD_LINKS)
    build_tree(tree, IDS700, (), (), (), ids700=True)
    build_tree(tree, PATCHBASE, PATCHBASE_FILES, (), (),
               host_xattrs=PATCHBASE_HOST_XATTRS)
    for name in (MIXED, ALLTYPES, NO_XATTR, IDS700, PATCHBASE):
        with open(os.path.join(tree, name + ".pseudo"), "w",
                  encoding="ascii") as handle:
            handle.write("")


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

ALLTYPES_PSEUDO_ARGS = []
for _path, _kind, _mode, _major, _minor in ALLTYPES_PSEUDO_NODES:
    ALLTYPES_PSEUDO_ARGS.append("%s %s %o 0 0 %d %d" %
                                (_path, _kind, _mode, _major, _minor))

PATCHBASE_PSEUDO_ARGS = []
for _path, _name, _value in PATCHBASE_PSEUDO_XATTRS:
    PATCHBASE_PSEUDO_ARGS.append("%s x %s=%s" %
                                 (_path, _name, _value.decode("ascii")))

IMAGES = {
    "four_mixed.sqfs": {
        "source": MIXED,
        "pseudo": MIXED + ".pseudo",
        "options": (["-b", "4096", "-comp", "gzip", "-noI", "-noX"] +
                    _p(MIXED_PSEUDO_ARGS)),
    },
    "four_alltypes.sqfs": {
        "source": ALLTYPES,
        "pseudo": ALLTYPES + ".pseudo",
        "options": (["-b", "4096", "-comp", "gzip", "-noI"] +
                    _p(ALLTYPES_PSEUDO_ARGS) +
                    ["-xattrs-add", "trusted.overlay.opaque=y",
                     "-xattrs-add", "security.selinux=" + SELINUX]),
    },
    "four_no_xattr.sqfs": {
        "source": NO_XATTR,
        "pseudo": NO_XATTR + ".pseudo",
        "options": (["-b", "4096", "-comp", "gzip", "-no-xattrs"] +
                    _p(["dev c 644 0 0 5 1"])),
    },
    "four_ids700.sqfs": {
        "source": IDS700,
        "pseudo": IDS700 + ".pseudo",
        "options": ["-b", "4096", "-comp", "gzip", "-noI", "-noX"],
    },
    "four_patchbase.img": {
        "source": PATCHBASE,
        "pseudo": PATCHBASE + ".pseudo",
        "options": (["-b", "4096", "-comp", "gzip", "-noI", "-noX"] +
                    _p(PATCHBASE_PSEUDO_ARGS)),
    },
}

for _name in ("four_dup", "four_unkprefix", "four_bit9", "four_badidx",
              "four_size0", "four_countneg"):
    IMAGES[_name + ".sqfs"] = {"derived": True}


def _abs(block, off):
    return block + 2 + off


def _patch_field(img, data, inode, relative, fmt, value):
    segments = _mutate.field_at(img, inode, relative, struct.calcsize(fmt))
    return _mutate.patch_stream(data, segments,
                                struct.pack(fmt, value))


def make_xattr_images(images_dir, selected, derive):
    """Patches four_mixed in place and derives the six bad-xattr images."""
    mixed_path = os.path.join(images_dir, "four_mixed.sqfs")
    with open(mixed_path, "rb") as handle:
        mixed = handle.read()
    mixed_img = FourImage(mixed_path)
    mixed_walk = _mutate.walk_all(mixed_img)
    for path, relative in (("/ldev", 0x18), ("/lfifo", 0x14)):
        inode = mixed_walk[path]
        _mutate.require(inode.get("xattr") not in (None, INVALID_XATTR),
                        "%s has an xattr index" % path)
        mixed = _patch_field(mixed_img, mixed, inode, relative, "<I",
                             INVALID_XATTR)
        segments = _mutate.field_at(mixed_img, inode, relative, 4)
        _mutate.require(struct.unpack_from("<I", mixed,
                                           segments[0]["abs"])[0] ==
                        INVALID_XATTR, "%s index cleared" % path)
    with open(mixed_path, "wb") as handle:
        handle.write(mixed)
    if not derive:
        return

    base_path = os.path.join(images_dir, "four_patchbase.img")
    with open(base_path, "rb") as handle:
        base = handle.read()
    img = FourImage(base_path)
    walk = _mutate.walk_all(img)

    def emit(name, data):
        if name + ".sqfs" not in selected:
            return
        with open(os.path.join(images_dir, name + ".sqfs"), "wb") as handle:
            handle.write(data)

    dup = walk["/dup.txt"]
    dup_records = img.records(dup["xattr"])
    _mutate.require([rec["name"] for rec in dup_records] == [b"aa", b"bb"],
                    "dup.txt records are aa, bb")
    name_block, name_off = dup_records[1]["name_pos"]
    name_pos = _abs(name_block, name_off)
    _mutate.require(base[name_pos:name_pos + 2] == b"bb",
                    "dup name position holds bb")
    out = bytearray(base)
    out[name_pos:name_pos + 2] = b"aa"
    emit("four_dup", bytes(out))

    unk = walk["/unk.txt"]
    unk_records = img.records(unk["xattr"])
    _mutate.require([rec["name"] for rec in unk_records] == [b"aa", b"zz"],
                    "unk.txt records are aa, zz")
    block, off = unk_records[1]["type_pos"]
    pos = _abs(block, off)
    _mutate.require(struct.unpack_from("<H", base, pos)[0] == 0x0000,
                    "unk.txt zz type is 0")
    out = bytearray(base)
    struct.pack_into("<H", out, pos, 0x0003)
    emit("four_unkprefix", bytes(out))

    bit9 = walk["/bit9.txt"]
    bit9_records = img.records(bit9["xattr"])
    _mutate.require([rec["name"] for rec in bit9_records] ==
                    [b"aa", b"selinux"], "bit9.txt records are aa, selinux")
    block, off = bit9_records[1]["type_pos"]
    pos = _abs(block, off)
    _mutate.require(struct.unpack_from("<H", base, pos)[0] == 0x0002,
                    "bit9.txt selinux type is 2")
    out = bytearray(base)
    struct.pack_into("<H", out, pos, 0x0202)
    emit("four_bit9", bytes(out))

    bad = walk["/with_xattr.txt"]
    data = _patch_field(img, base, bad, 0x34, "<I", img.table["ids"])
    segments = _mutate.field_at(img, bad, 0x34, 4)
    _mutate.require(struct.unpack_from("<I", data,
                                       segments[0]["abs"])[0] ==
                    img.table["ids"], "badidx index is xattr_ids")
    emit("four_badidx", data)

    entry = img.table["entries"][bad["xattr"]]
    size_pos = _abs(entry["block"], entry["off"]) + 12
    count_pos = _abs(entry["block"], entry["off"]) + 8
    old_size = struct.unpack_from("<I", base, size_pos)[0]
    data = bytearray(base)
    struct.pack_into("<I", data, size_pos, 0)
    emit("four_size0", bytes(data))
    out = bytearray(base)
    struct.pack_into("<I", out, count_pos, 0x80000000)
    emit("four_countneg", bytes(out))
    _mutate.require(old_size != 0, "id size is non-zero")


def post_build(out, names):
    selected = set()
    for name in names:
        spec = IMAGES.get(name)
        if isinstance(spec, dict) and spec.get("derived"):
            selected.add(name)
    if "four_mixed.sqfs" not in names:
        return
    if selected and "four_patchbase.img" not in names:
        raise SystemExit("xattr patch base is not selected")
    make_xattr_images(out, selected, bool(selected))
