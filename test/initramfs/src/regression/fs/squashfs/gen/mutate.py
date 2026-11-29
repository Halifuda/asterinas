#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Length-preserving patches and the malformed-image recipes.

Usage: python3 -I -B mutate.py <source> <target> <offset> <hex-bytes>

The single-field CLI is for ad-hoc probes. make_fragment_variants() derives the
eleven bad1_frag_* images from one_frag_noID.sqfs and base_noI_noD.sqfs;
make_sparse_variants() derives the three mutated sparse images from
three_b4k_nofrag_noD_noI.sqfs. Every variant patches exactly one field and
keeps the image length, so the table offsets and block lengths stay valid.

The reader below is a test tool, not a specification. It only locates records
inside images whose inode metadata is uncompressed (mksquashfs -noI).
"""

import os
import struct
import sys
import zlib

MAGIC = 0x73717368
INVALID_BLK = 0xFFFFFFFFFFFFFFFF
INVALID_FRAG = 0xFFFFFFFF
META_SIZE = 8192
COMP_BIT = 1 << 15
COMP_BIT_BLOCK = 1 << 24

TYPE_NAMES = {
    1: "DIR", 2: "REG", 3: "SYMLINK", 4: "BLKDEV", 5: "CHRDEV",
    6: "FIFO", 7: "SOCKET", 8: "LDIR", 9: "LREG", 10: "LSYMLINK",
    11: "LBLKDEV", 12: "LCHRDEV", 13: "LFIFO", 14: "LSOCKET",
}

# Fixed record sizes from facts/format-inode.md section 8.
EXT_FIXED = {1: 32, 2: 32, 3: 24, 4: 24, 5: 24, 6: 20, 7: 20, 8: 40,
             9: 56, 10: 24, 11: 28, 12: 28, 13: 24, 14: 24}

SB_FIELDS = (
    "magic", "inodes", "mkfs_time", "block_size", "fragments",
    "compression", "block_log", "flags", "no_ids", "s_major", "s_minor",
    "root_inode", "bytes_used", "id_table_start", "xattr_id_table_start",
    "inode_table_start", "directory_table_start", "fragment_table_start",
    "lookup_table_start",
)
SB_FMT = "<IIIIIHHHHHHQQQQQQQQ"
SB_SIZE = 96
SB_OFF = {
    "s_magic": 0, "inodes": 4, "mkfs_time": 8, "block_size": 12,
    "fragments": 16, "compression": 20, "block_log": 22, "flags": 24,
    "no_ids": 26, "s_major": 28, "s_minor": 30, "root_inode": 32,
    "bytes_used": 40, "id_table_start": 48, "xattr_id_table_start": 56,
    "inode_table_start": 64, "directory_table_start": 72,
    "fragment_table_start": 80, "lookup_table_start": 88,
}

BASE_INODE_FMT = "<HHHHII"
BASE_INODE_SIZE = 16
REG_INODE_SIZE = 32
REG_START_BLOCK_OFF = 16
REG_FRAGMENT_OFF = 20
REG_FRAG_OFFSET_OFF = 24
REG_FILE_SIZE_OFF = 28
DIR_INODE_SIZE = 32
DIR_START_BLOCK_OFF = 16
DIR_FILE_SIZE_OFF = 24
DIR_OFFSET_OFF = 26
DIR_HEADER_SIZE = 12
DIR_ENTRY_SIZE = 8
DIR_ENTRY_SIZE_OFF = 6
INODE_TYPE_OFF = 0
INODE_MODE_OFF = 2
INODE_UID_OFF = 4
INODE_NUMBER_OFF = 12
LREG_START_BLOCK = 0x10
LREG_FILE_SIZE = 0x18
LREG_SPARSE = 0x20
LREG_FRAGMENT = 0x2C
LREG_FIXED_SIZE = 56

ZERO_BASE = "base_noI_noD.sqfs"
TWO_BASIC = "two_basic.sqfs"
TWO_LARGE = "two_large.sqfs"
TWO_FRAG = "two_frag.sqfs"
TWO_DIR = "two_dir.sqfs"


class SquashfsError(Exception):
    pass


class Image:
    """Read-only view of a squashfs image with uncompressed inode metadata."""

    def __init__(self, path):
        with open(path, "rb") as handle:
            self.path = path
            self.data = handle.read()
        self._parse_super()

    def _parse_super(self):
        if len(self.data) < SB_SIZE:
            raise SquashfsError("image shorter than the superblock")
        values = struct.unpack_from(SB_FMT, self.data, 0)
        for name, value in zip(SB_FIELDS, values):
            setattr(self, name, value)

    def meta_block(self, start):
        """Return (body, next_start, stored_length, uncompressed) for a block."""
        if start + 2 > len(self.data):
            raise SquashfsError("metadata header beyond EOF at %#x" % start)
        raw = struct.unpack_from("<H", self.data, start)[0]
        stored = raw & ~COMP_BIT
        uncompressed = bool(raw & COMP_BIT)
        blob = self.data[start + 2:start + 2 + stored]
        if len(blob) != stored:
            raise SquashfsError("truncated metadata block at %#x" % start)
        if uncompressed:
            body = blob
        else:
            try:
                body = zlib.decompress(blob)
            except zlib.error as exc:
                raise SquashfsError(
                    "cannot inflate metadata block at %#x: %s" % (start, exc))
        if not body or len(body) > META_SIZE:
            raise SquashfsError(
                "bad metadata length %d at %#x" % (len(body), start))
        return body, start + 2 + stored, stored, uncompressed

    def body_at(self, start):
        body, _next, _stored, _uncompressed = self.meta_block(start)
        return body

    def id_block_starts(self):
        """Returns the metadata block starts of the id index table."""
        if self.no_ids == 0:
            return []
        blocks = (self.no_ids * 4 + META_SIZE - 1) // META_SIZE
        raw = self.data[self.id_table_start:self.id_table_start + blocks * 8]
        if len(raw) != blocks * 8:
            raise SquashfsError("truncated id index table")
        return list(struct.unpack("<%dQ" % blocks, raw))

    def meta_read(self, block, offset, count):
        """Read count bytes from <block, offset>; return (bytes, next_pos)."""
        out = bytearray()
        while count:
            body, nxt, _stored, _uncompressed = self.meta_block(block)
            if offset >= len(body):
                if nxt < self.bytes_used:
                    block, offset = nxt, 0
                    continue
                raise SquashfsError(
                    "offset %d beyond metadata block at %#x" % (offset, block))
            take = min(count, len(body) - offset)
            out += body[offset:offset + take]
            offset += take
            count -= take
        return bytes(out), (block, offset)

    def abs_of(self, block, offset):
        """Absolute file offset of a decompressed byte; uncompressed blocks only."""
        _body, _nxt, _stored, uncompressed = self.meta_block(block)
        if not uncompressed:
            raise SquashfsError(
                "record at %#x is compressed; patching needs -noI" % block)
        return block + 2 + offset

    def inode_abs_or_none(self, ref):
        try:
            return self.abs_of(self.inode_table_start + ref[0], ref[1])
        except SquashfsError:
            return None

    def parse_inode(self, ref):
        base_block = self.inode_table_start + ref[0]
        raw, _ = self.meta_read(base_block, ref[1], BASE_INODE_SIZE)
        (itype, mode, uid_idx, gid_idx, mtime, ino) = struct.unpack(
            BASE_INODE_FMT, raw)
        rec = {
            "ref": (ref[0], ref[1]),
            "abs": self.inode_abs_or_none(ref),
            "type": itype,
            "type_name": TYPE_NAMES.get(itype, "?%d" % itype),
            "mode": mode,
            "uid_idx": uid_idx,
            "gid_idx": gid_idx,
            "mtime": mtime,
            "inode_number": ino,
        }
        if itype == 2:  # REG
            raw, pos = self.meta_read(base_block, ref[1], REG_INODE_SIZE)
            (start_block, fragment, frag_offset, file_size) = struct.unpack_from(
                "<IIII", raw, 16)
            rec.update(start_block=start_block, fragment=fragment,
                       frag_offset=frag_offset, file_size=file_size)
            rec["block_list_pos"] = pos
        elif itype == 1:  # DIR
            raw, pos = self.meta_read(base_block, ref[1], DIR_INODE_SIZE)
            (start_block, nlink, file_size, offset, parent) = struct.unpack_from(
                "<IIHHI", raw, DIR_START_BLOCK_OFF)
            rec.update(start_block=start_block, nlink=nlink,
                       file_size=file_size, dir_offset=offset, parent=parent)
            rec["dir_pos"] = pos
        elif itype == 8:  # LDIR
            raw, pos = self.meta_read(base_block, ref[1], 40)
            (nlink, file_size, start_block, parent, i_count, offset,
             xattr) = struct.unpack_from("<IIIIHHI", raw, 16)
            rec.update(nlink=nlink, file_size=file_size,
                       start_block=start_block, parent=parent,
                       i_count=i_count, dir_offset=offset, xattr=xattr)
            rec["dir_pos"] = pos
        return rec

    def read_dir(self, inode):
        block = self.directory_table_start + inode["start_block"]
        offset = inode["dir_offset"]
        total = inode["file_size"] - 3
        length = 0
        entries = []
        while length < total:
            raw, (block, offset) = self.meta_read(block, offset,
                                                  DIR_HEADER_SIZE)
            count, start_block, base_ino = struct.unpack("<III", raw)
            length += DIR_HEADER_SIZE
            for _ in range(count + 1):
                raw, (block, offset) = self.meta_read(block, offset,
                                                      DIR_ENTRY_SIZE)
                entry_offset, delta, etype, size = struct.unpack("<HHHH", raw)
                name, (block, offset) = self.meta_read(block, offset,
                                                       size + 1)
                length += DIR_ENTRY_SIZE + size + 1
                entries.append({
                    "name": name.decode("utf-8", "replace"),
                    "type": etype,
                    "inode_number": (base_ino + struct.unpack(
                        "<h", struct.pack("<H", delta))[0]),
                    "ref": (start_block, entry_offset),
                })
        return entries

    def walk(self):
        """Map absolute path -> parsed inode, starting at the root inode."""
        acc = {}

        def visit(ref, path):
            inode = self.parse_inode(ref)
            acc[path] = inode
            if inode["type"] in (1, 8):
                for entry in self.read_dir(inode):
                    child = path.rstrip("/") + "/" + entry["name"]
                    visit(entry["ref"], child)

        visit((self.root_inode >> 16, self.root_inode & 0xFFFF), "/")
        return acc


def patch_bytes(data, offset, blob):
    """Return data with blob written at offset (data is bytes or bytearray)."""
    buf = bytearray(data)
    if offset < 0 or offset + len(blob) > len(buf):
        raise SquashfsError("patch at %#x+%d outside image" %
                            (offset, len(blob)))
    buf[offset:offset + len(blob)] = blob
    return bytes(buf)


def patch_field(data, offset, fmt, value):
    return patch_bytes(data, offset, struct.pack(fmt, value))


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


# ------------------------------------------------------- fragment variants

FRAG_BASE = "one_frag_noID.sqfs"
ZERO_BASE = "base_noI_noD.sqfs"


def index_entry_count(fragments):
    return (fragments * 16 + META_SIZE - 1) // META_SIZE


def next_table_start(img):
    candidates = [start for start in (img.lookup_table_start, img.id_table_start)
                  if start not in (INVALID_BLK, 0)]
    return min(candidates)


def fragment_layout(img):
    count = index_entry_count(img.fragments)
    raw = img.data[img.fragment_table_start:img.fragment_table_start +
                   count * 8]
    starts = list(struct.unpack("<%dQ" % count, raw))
    body = img.body_at(starts[0])
    start_block, size, unused = struct.unpack_from("<QII", body, 0)
    return {
        "index": starts,
        "meta_abs": starts[0],
        "body_abs": starts[0] + 2,
        "item_start_block": start_block,
        "item_size": size,
        "item_unused": unused,
    }


def require(condition, message):
    if not condition:
        raise SystemExit("precondition failed: " + message)


def _emit(images_dir, name, data):
    path = os.path.join(images_dir, name + ".sqfs")
    with open(path, "wb") as handle:
        handle.write(data)


def make_fragment_variants(images_dir):
    """Derives the eleven bad1_frag_* images from the two fragment bases."""
    base_path = os.path.join(images_dir, FRAG_BASE)
    with open(base_path, "rb") as handle:
        base = handle.read()
    img = Image(base_path)
    walk = img.walk()
    layout = fragment_layout(img)

    require(img.fragments == 1, "base has exactly one fragment block")
    require(layout["item_size"] & COMP_BIT_BLOCK == 0,
            "base fragment block is stored compressed")
    require(img.meta_block(layout["meta_abs"])[3],
            "base fragment metadata block is stored uncompressed")

    shared = walk["/t_shared_a.txt"]
    shared_abs = shared["abs"]
    require(shared_abs is not None, "base must be built with -noI")
    require(shared["fragment"] == 0 and shared["frag_offset"] == 0,
            "t_shared_a.txt sits at the start of fragment 0")

    frag_block = img.data[layout["item_start_block"]:
                          layout["item_start_block"] +
                          (layout["item_size"] & 0xFFFFFF)]
    decoded = zlib.decompress(frag_block)
    require(len(decoded) == 600, "fragment block decodes to 600 bytes")
    require(shared["file_size"] + shared["frag_offset"] < len(decoded),
            "t_shared_a.txt ends strictly before the decoded block end")

    data = patch_field(base, shared_abs + REG_FRAGMENT_OFF, "<I",
                       img.fragments)
    require(struct.unpack_from("<I", data,
                               shared_abs + REG_FRAGMENT_OFF)[0] >=
            img.fragments, "fragment number is at the bound")
    _emit(images_dir, "bad1_frag_index_oob", data)

    data = patch_field(base, shared_abs + REG_FILE_SIZE_OFF, "<I",
                       img.block_size)
    require(shared["fragment"] != INVALID_FRAG and
            img.block_size % img.block_size == 0,
            "fragment valid and file_size is a multiple of block_size")
    _emit(images_dir, "bad1_frag_filesize_blocksize", data)

    data = patch_field(base, shared_abs + REG_FRAG_OFFSET_OFF, "<I",
                       len(decoded))
    require(shared["frag_offset"] + shared["file_size"] <= len(decoded) and
            len(decoded) + shared["file_size"] > len(decoded),
            "offset + expected > decoded length after the patch")
    _emit(images_dir, "bad1_frag_tail_short", data)

    big = 65536
    data = patch_field(base, SB_OFF["fragments"], "<I", big)
    need = index_entry_count(big) * 8
    require(img.fragment_table_start + need > next_table_start(img),
            "index array length %d crosses the next table" % need)
    _emit(images_dir, "bad1_frag_table_len", data)

    data = patch_field(base, img.fragment_table_start, "<Q",
                       img.fragment_table_start)
    require(struct.unpack_from("<Q", data,
                               img.fragment_table_start)[0] >=
            img.fragment_table_start, "index[0] is at the table start")
    _emit(images_dir, "bad1_frag_index0_hi", data)

    count = index_entry_count(img.fragments)
    cut = img.fragment_table_start + 4
    require(img.fragment_table_start < cut < img.fragment_table_start +
            count * 8, "the index array read crosses the new bytes_used")
    require(cut < len(base), "bytes_used stays inside the device")
    require(img.fragment_table_start + count * 8 <= next_table_start(img),
            "index array still ends before the next table")
    require(img.directory_table_start <= cut,
            "directory table still ends before the new bytes_used")
    data = patch_field(base, SB_OFF["bytes_used"], "<Q", cut)
    _emit(images_dir, "bad1_frag_index_read_oob", data)

    header = struct.unpack_from("<H", base, layout["meta_abs"])[0]
    require(header & 0x8000, "metadata header marks the block uncompressed")
    data = patch_field(base, layout["meta_abs"], "<H", header & 0x7FFF)
    payload = base[layout["meta_abs"] + 2:layout["meta_abs"] + 2 + 16]
    try:
        zlib.decompress(payload)
    except zlib.error:
        pass
    else:
        raise SystemExit("precondition failed: payload inflates")
    _emit(images_dir, "bad1_frag_meta_decompress", data)

    reserved = layout["item_size"] | 0x02000000
    require(reserved != layout["item_size"] and
            (reserved & 0x01FFFFFF) == (layout["item_size"] & 0x01FFFFFF),
            "only size bits 25-31 change")
    data = patch_field(base, layout["body_abs"] + 8, "<I", reserved)
    _emit(images_dir, "bad1_frag_item_reserved", data)

    beyond = img.bytes_used + 4096
    data = patch_field(base, layout["body_abs"], "<Q", beyond)
    require(beyond + (layout["item_size"] & 0xFFFFFF) > img.bytes_used,
            "fragment block read crosses bytes_used")
    _emit(images_dir, "bad1_frag_block_oob", data)

    data = patch_bytes(base, layout["item_start_block"], b"\x00\x00")
    try:
        zlib.decompress(data[layout["item_start_block"]:
                             layout["item_start_block"] + len(frag_block)])
    except zlib.error:
        pass
    else:
        raise SystemExit("precondition failed: patched payload inflates")
    _emit(images_dir, "bad1_frag_block_badgzip", data)

    zero_path = os.path.join(images_dir, ZERO_BASE)
    with open(zero_path, "rb") as handle:
        zero = handle.read()
    zimg = Image(zero_path)
    zwalk = zimg.walk()
    zroot = zwalk["/f_root.txt"]
    require(zimg.fragments == 0, "zero base has fragments == 0")
    require(zroot["fragment"] == INVALID_FRAG,
            "zero base inode carries the fragment sentinel")
    require(zroot["abs"] is not None, "zero base must be built with -noI")
    data = patch_field(zero, zroot["abs"] + REG_FRAGMENT_OFF, "<I", 0)
    _emit(images_dir, "bad1_frag_zero_frags_inode", data)


# ------------------------------------------------------- two-five variants

TWO_FIVE_BASE = "twofive_basic.sqfs"
TWO_FIVE_SYMLINK_SIZE = 0x14
TWO_FIVE_LONG_LINKS = ["/s_l%d" % index for index in range(8)]


def u16(blob, off):
    return struct.unpack_from("<H", blob, off)[0]


def u32(blob, off):
    return struct.unpack_from("<I", blob, off)[0]


def stream_segments(img, block, offset, count):
    """Segments covering count metadata-stream bytes from (block, offset)."""
    segments = []
    while count:
        body, nxt, _stored, uncompressed = img.meta_block(block)
        if not uncompressed:
            raise SquashfsError(
                "metadata block at %#x is compressed; patching needs -noI" %
                block)
        if offset >= len(body):
            if nxt >= img.bytes_used:
                raise SquashfsError(
                    "offset %d past the metadata stream at %#x" %
                    (offset, block))
            block, offset = nxt, 0
            continue
        take = min(count, len(body) - offset)
        segments.append({
            "block": block,
            "offset": offset,
            "abs": block + 2 + offset,
            "nbytes": take,
        })
        offset += take
        count -= take
    return segments


def patch_stream(data, segments, blob):
    """Writes blob over the metadata-stream segments, in order."""
    if len(blob) != sum(segment["nbytes"] for segment in segments):
        raise SquashfsError("blob length does not match the segments")
    payload = bytearray(data)
    cursor = 0
    for segment in segments:
        take = segment["nbytes"]
        payload[segment["abs"]:segment["abs"] + take] = blob[cursor:cursor +
                                                             take]
        cursor += take
    return bytes(payload)


def field_at(img, inode, offset, length):
    """Segments of a field at offset from the record start."""
    return stream_segments(img, inode["record_block"],
                           inode["record_offset"] + offset, length)


def parse_any(img, ref):
    """Parses any inode type, extending Image.parse_inode for 3-7 and 10-14."""
    inode = img.parse_inode(ref)
    itype = inode["type"]
    block = img.inode_table_start + ref[0]
    inode["record_block"] = block
    inode["record_offset"] = ref[1]
    inode["fixed_size"] = EXT_FIXED.get(itype)
    if itype in (3, 10):
        raw, _ = img.meta_read(block, ref[1], EXT_FIXED[itype])
        inode["nlink"] = u32(raw, 16)
        inode["symlink_size"] = u32(raw, 20)
        target, _ = img.meta_read(block, ref[1] + EXT_FIXED[itype],
                                  inode["symlink_size"])
        inode["target"] = target
        if itype == 10:
            xattr, _ = img.meta_read(
                block, ref[1] + EXT_FIXED[itype] + inode["symlink_size"], 4)
            inode["xattr"] = u32(xattr, 0)
    elif itype in (4, 5, 11, 12):
        raw, _ = img.meta_read(block, ref[1], EXT_FIXED[itype])
        inode["nlink"] = u32(raw, 16)
        inode["rdev"] = u32(raw, 20)
        if itype in (11, 12):
            inode["xattr"] = u32(raw, 24)
    elif itype in (6, 7, 13, 14):
        raw, _ = img.meta_read(block, ref[1], EXT_FIXED[itype])
        inode["nlink"] = u32(raw, 16)
        if itype in (13, 14):
            inode["xattr"] = u32(raw, 20)
    elif itype == 9:
        raw, _ = img.meta_read(block, ref[1], EXT_FIXED[itype])
        (inode["start_block"], inode["file_size"],
         inode["sparse"]) = struct.unpack_from("<QQQ", raw, 16)
        inode["nlink"] = u32(raw, 40)
        inode["fragment"] = u32(raw, 44)
        inode["frag_offset"] = u32(raw, 48)
        inode["xattr"] = u32(raw, 52)
    return inode


def u64(blob, off):
    return struct.unpack_from("<Q", blob, off)[0]


def block_items(img, inode):
    """Returns the block-list items of a REG or LREG inode."""
    if inode["type"] == 2:
        fixed = REG_INODE_SIZE
    elif inode["type"] == 9:
        fixed = EXT_FIXED[9]
    else:
        raise SquashfsError("%s is not a regular file" % inode.get("type_name"))
    if inode["fragment"] == INVALID_FRAG:
        count = (inode["file_size"] + img.block_size - 1) // img.block_size
    else:
        count = inode["file_size"] >> img.block_log
    raw, _ = img.meta_read(img.inode_table_start + inode["ref"][0],
                           inode["ref"][1] + fixed, count * 4)
    return list(struct.unpack("<%dI" % count, raw))


def walk_all(img):
    """Maps absolute path -> parsed inode for every type (dirs recursed)."""
    acc = {}

    def visit(ref, path):
        inode = parse_any(img, ref)
        acc[path] = inode
        if inode["type"] in (1, 8):
            for entry in img.read_dir(inode):
                child = path.rstrip("/") + "/" + entry["name"]
                visit(entry["ref"], child)

    visit((img.root_inode >> 16, img.root_inode & 0xFFFF), "/")
    return acc


def make_twofive_variants(images_dir):
    """Derives the three bad25_* images from twofive_basic.sqfs."""
    base_path = os.path.join(images_dir, TWO_FIVE_BASE)
    with open(base_path, "rb") as handle:
        base = handle.read()
    img = Image(base_path)
    walk = walk_all(img)
    basic = walk["/s_basic"]
    require(basic["type"] == 3, "s_basic is a basic symlink")
    require(basic["symlink_size"] <= META_SIZE, "s_basic target is short")
    require(walk["/"]["type"] == 1, "the basic image root is a DIR")

    segments = field_at(img, basic, TWO_FIVE_SYMLINK_SIZE, 4)
    data = patch_stream(base, segments, struct.pack("<I", 4097))
    require(struct.unpack_from("<I", data, segments[0]["abs"])[0] == 4097,
            "symlink_size is 4097")
    _emit(images_dir, "bad25_symlink_too_long", data)

    spanning = []
    for path_name in TWO_FIVE_LONG_LINKS:
        inode = walk[path_name]
        require(inode["type"] == 3, "%s is a basic symlink" % path_name)
        segs = stream_segments(img, inode["record_block"],
                               inode["record_offset"] + 24,
                               inode["symlink_size"])
        if len(segs) > 1:
            spanning.append((path_name, inode, segs))
    require(spanning, "at least one long symlink target crosses a block")
    chosen, _chosen_inode, chosen_segments = spanning[0]
    target_block = chosen_segments[1]["block"]
    require(walk["/"]["record_block"] != target_block,
            "root inode is outside the corrupted target block")
    header = u16(base, target_block)
    require(header & COMP_BIT,
            "target metadata block is stored uncompressed")
    payload = base[target_block + 2:target_block + 2 + 64]
    try:
        zlib.decompress(payload)
    except zlib.error:
        pass
    else:
        raise SystemExit(
            "precondition failed: target metadata payload inflates")
    data = patch_field(base, target_block, "<H", header & 0x7FFF)

    errno_by_path = {}
    for path_name in TWO_FIVE_LONG_LINKS:
        inode = walk[path_name]
        blocks = set()
        for seg in stream_segments(img, inode["record_block"],
                                   inode["record_offset"], 24):
            blocks.add(seg["block"])
        for seg in stream_segments(img, inode["record_block"],
                                   inode["record_offset"] + 24,
                                   inode["symlink_size"]):
            blocks.add(seg["block"])
        errno_by_path[path_name] = "EIO" if target_block in blocks else "0"
    require(errno_by_path.get(chosen) == "EIO",
            "the chosen spanning symlink reads the corrupted block")
    require(sum(1 for value in errno_by_path.values() if value == "0") >= 1,
            "at least one long symlink still reads")
    _emit(images_dir, "bad25_symlink_target_meta", data)

    record_block = basic["record_block"]
    require(walk["/"]["record_block"] != record_block,
            "root inode is outside the corrupted record block")
    header = u16(base, record_block)
    require(header & COMP_BIT,
            "record metadata block is stored uncompressed")
    payload = base[record_block + 2:record_block + 2 + 64]
    try:
        zlib.decompress(payload)
    except zlib.error:
        pass
    else:
        raise SystemExit(
            "precondition failed: record metadata payload inflates")
    data = patch_field(base, record_block, "<H", header & 0x7FFF)
    _emit(images_dir, "bad25_inode_meta_badgzip", data)


# --------------------------------------------------------- sparse variants

SPARSE_BASE = "three_b4k_nofrag_noD_noI.sqfs"
SPARSE_FIELD_OFF = LREG_SPARSE
TAILHOLE_ITEM_OFF = LREG_FIXED_SIZE + 3 * 4


def make_sparse_variants(images_dir):
    """Derives the three mutated sparse images from the -noD -noI base."""
    base_path = os.path.join(images_dir, SPARSE_BASE)
    with open(base_path, "rb") as handle:
        base = handle.read()
    img = Image(base_path)
    walk = walk_all(img)

    hole = walk["/f_hole100"]
    require(hole["type"] == 9, "f_hole100 is an LREG inode")
    require(hole["file_size"] == 100, "f_hole100 file_size is 100")
    require(hole["sparse"] == 99, "f_hole100 sparse is 99")
    require(block_items(img, hole) == [0],
            "f_hole100 block list is one sparse item")
    segments = field_at(img, hole, SPARSE_FIELD_OFF, 8)
    data = patch_stream(base, segments, struct.pack("<Q", 101))
    require(u64(data, segments[0]["abs"]) == 101,
            "f_hole100 sparse is 101")
    _emit(images_dir, "three_hole100_sparse101", data)

    tail = walk["/f_tailhole16000"]
    require(tail["type"] == 9, "f_tailhole16000 is an LREG inode")
    require(tail["file_size"] == 16000, "f_tailhole16000 file_size is 16000")
    require(block_items(img, tail) == [0x01001000, 0, 0, 0],
            "f_tailhole16000 block list shape")
    segments = field_at(img, tail, TAILHOLE_ITEM_OFF, 4)
    data = patch_stream(base, segments, struct.pack("<I", 0x01000000))
    require(u32(data, segments[0]["abs"]) == 0x01000000,
            "f_tailhole16000 item 3 carries only bit 24")
    _emit(images_dir, "three_tailhole_bit24", data)

    eof = walk["/f_eof5000"]
    big = walk["/f_bighole12m"]
    require(eof["type"] == 2, "f_eof5000 is a REG inode")
    require(big["type"] == 9, "f_bighole12m is an LREG inode")
    shared = eof["start_block"]
    require(big["start_block"] + 4096 == shared,
            "f_bighole12m first block ends at f_eof5000")
    items = block_items(img, big)
    require(len(items) == 3072 and (items[0] & 0xFFFFFF) == 4096 and
            all((item & 0xFFFFFF) == 0 for item in items[1:]),
            "f_bighole12m block list is one data block plus tail holes")
    require(base[shared:shared + 1] == b"E",
            "the shared offset holds the f_eof5000 source byte")
    data = patch_bytes(base, shared, b"Z")
    _emit(images_dir, "three_tailhole_shared_byte", data)


# ----------------------------------------------------------- slice-zero

def _sb_patch(data, field, fmt, value):
    return patch_field(data, SB_OFF[field], fmt, value)


def make_zero_variants(images_dir, selected=None):
    """Derives the forty bad_* images from base_noI_noD.sqfs."""
    base_path = os.path.join(images_dir, ZERO_BASE)
    with open(base_path, "rb") as handle:
        base = handle.read()
    img = Image(base_path)
    walk = img.walk()
    root = walk["/"]
    f_root = walk["/f_root.txt"]
    f_one = walk["/f_oneblock.bin"]
    require(None not in (root["abs"], f_root["abs"], f_one["abs"]),
            "zero base must be built with -noI")

    root_block = img.root_inode >> 16
    dir_hdr_abs = img.abs_of(img.directory_table_start + root["start_block"],
                             root["dir_offset"])
    first_entry_abs = dir_hdr_abs + DIR_HEADER_SIZE
    id_header_abs = img.id_block_starts()[0]

    def emit(name, data):
        if selected is not None and name + ".sqfs" not in selected:
            return
        _emit(images_dir, name, data)

    def super_variant(name, field, fmt, value):
        emit(name, _sb_patch(base, field, fmt, value))

    super_variant("bad_magic", "s_magic", "<I", 0x73717369)
    super_variant("bad_version_major_3", "s_major", "<H", 3)
    super_variant("bad_version_minor_1", "s_minor", "<H", 1)
    for comp in (0, 2, 3, 4, 5, 6, 7):
        super_variant("bad_compression_%d" % comp, "compression", "<H", comp)
    super_variant("bad_block_size_2m", "block_size", "<I", 0x200000)
    log21 = _sb_patch(base, "block_size", "<I", 0x100000)
    log21 = _sb_patch(log21, "block_log", "<H", 21)
    emit("bad_block_log_21", log21)
    data = _sb_patch(base, "block_size", "<I", 2048)
    data = _sb_patch(data, "block_log", "<H", 11)
    emit("bad_block_size_2048", data)
    super_variant("bad_block_size_log_mismatch", "block_log", "<H", 12)
    super_variant("bad_block_size_zero", "block_size", "<I", 0)
    super_variant("bad_root_offset_8193", "root_inode", "<Q",
                  (root_block << 16) | 8193)
    super_variant("bad_bytes_used_negative", "bytes_used", "<Q",
                  img.bytes_used | (1 << 63))
    super_variant("bad_bytes_used_beyond_device", "bytes_used", "<Q",
                  max(len(base), img.bytes_used) + 4096)
    super_variant("bad_inode_table_ge_directory_table", "inode_table_start",
                  "<Q", img.directory_table_start)
    super_variant("bad_directory_table_past_end", "directory_table_start",
                  "<Q", img.bytes_used + 1)
    super_variant("bad_no_ids_zero", "no_ids", "<H", 0)
    super_variant("bad_id_table_length", "id_table_start", "<Q",
                  img.id_table_start + 8)
    emit("bad_id_index_gap",
         patch_field(base, img.id_table_start, "<Q",
                     img.id_table_start - (META_SIZE + 3)))

    emit("bad_root_meta_block_beyond",
         patch_field(base, SB_OFF["root_inode"], "<Q",
                     ((img.bytes_used - img.inode_table_start) << 16) |
                     (img.root_inode & 0xFFFF)))
    emit("bad_root_meta_offset_8192",
         patch_field(base, SB_OFF["root_inode"], "<Q",
                     (img.root_inode & 0xFFFF0000) | 8192))
    root_meta_abs = img.inode_table_start + root_block
    root_header = u16(base, root_meta_abs)
    require(root_header & COMP_BIT,
            "root metadata block is stored uncompressed")
    emit("bad_root_meta_decompress",
         patch_field(base, root_meta_abs, "<H", root_header & ~COMP_BIT))
    emit("bad_root_type_0",
         patch_field(base, root["abs"] + INODE_TYPE_OFF, "<H", 0))
    emit("bad_root_type_15",
         patch_field(base, root["abs"] + INODE_TYPE_OFF, "<H", 15))
    emit("bad_root_inode_number_0",
         patch_field(base, root["abs"] + INODE_NUMBER_OFF, "<I", 0))
    emit("bad_root_mode_type_bits",
         patch_field(base, root["abs"] + INODE_MODE_OFF, "<H", 0o040755))

    emit("bad_file_uid_index",
         patch_field(base, f_root["abs"] + INODE_UID_OFF, "<H", img.no_ids))
    emit("bad_id_block_header",
         patch_field(base, id_header_abs, "<H", 0xFFFF))
    emit("bad_file_type_0",
         patch_field(base, f_root["abs"] + INODE_TYPE_OFF, "<H", 0))
    emit("bad_file_type_15",
         patch_field(base, f_root["abs"] + INODE_TYPE_OFF, "<H", 15))
    emit("bad_file_mode_type_bits",
         patch_field(base, f_root["abs"] + INODE_MODE_OFF, "<H", 0o100644))
    emit("bad_file_inode_number_0",
         patch_field(base, f_root["abs"] + INODE_NUMBER_OFF, "<I", 0))

    emit("bad_dir_count_256",
         patch_field(base, dir_hdr_abs, "<I", 256))
    emit("bad_dirent_size_256",
         patch_field(base, first_entry_abs + DIR_ENTRY_SIZE_OFF, "<H", 256))
    emit("bad_dir_start_block_beyond",
         patch_field(base, root["abs"] + DIR_START_BLOCK_OFF, "<I",
                     img.bytes_used - img.directory_table_start))
    emit("bad_file_data_block_beyond",
         patch_field(base, f_one["abs"] + REG_START_BLOCK_OFF, "<I",
                     img.bytes_used + 4096))


# ------------------------------------------------------------- slice-two

def ldir_index(img, inode):
    """Returns the LDIR index items of a type-8 inode, in order."""
    if inode["type"] != 8:
        return []
    block = inode["record_block"]
    offset = inode["record_offset"] + 40
    items = []
    for _index in range(inode["i_count"]):
        fixed, (block, offset) = img.meta_read(block, offset, 12)
        index, start_block, size = struct.unpack("<III", fixed)
        if size + 1 > 256:
            items.append({"index": index, "start_block": start_block,
                          "size": size, "name": None})
            break
        name, (block, offset) = img.meta_read(block, offset, size + 1)
        items.append({"index": index, "start_block": start_block,
                      "size": size, "name": name.decode("utf-8", "replace")})
    return items


def index_item_segments(img, inode):
    """Metadata-stream segments for every LDIR index item field."""
    if inode["type"] != 8:
        return []
    block = inode["record_block"]
    offset = inode["record_offset"] + 40
    items = []
    for _index in range(inode["i_count"]):
        fixed_segments = stream_segments(img, block, offset, 12)
        fixed, (block, offset) = img.meta_read(block, offset, 12)
        size = u32(fixed, 8)
        name_segments = stream_segments(img, block, offset, size + 1)
        _name, (block, offset) = img.meta_read(block, offset, size + 1)
        items.append({
            "fixed": fixed_segments,
            "name": name_segments,
            "index_segments": stream_segments(
                img, fixed_segments[0]["block"], fixed_segments[0]["offset"],
                4),
            "start_block_segments": stream_segments(
                img, fixed_segments[0]["block"],
                fixed_segments[0]["offset"] + 4, 4),
            "size_segments": stream_segments(
                img, fixed_segments[0]["block"],
                fixed_segments[0]["offset"] + 8, 4),
        })
    return items


def inode_metadata_blocks(img, inode):
    """Metadata blocks holding the fixed record and its block list."""
    if inode["type"] in (2, 9):
        count = len(block_items(img, inode))
    else:
        count = 0
    length = (inode["fixed_size"] or 0) + 4 * count
    segments = stream_segments(img, inode["record_block"],
                               inode["record_offset"], length)
    blocks = []
    for segment in segments:
        if not blocks or blocks[-1] != segment["block"]:
            blocks.append(segment["block"])
    return blocks


def make_two_variants(images_dir, selected=None):
    """Derives the twelve bad2_* images from the four slice-two bases."""
    with open(os.path.join(images_dir, TWO_BASIC), "rb") as handle:
        basic = handle.read()
    basic_img = Image(os.path.join(images_dir, TWO_BASIC))
    basic_walk = walk_all(basic_img)
    link = basic_walk["/f_link.txt"]
    require(link["type"] == 9 and link["file_size"] == 100 and
            link["nlink"] == 2, "f_link.txt is a 100-byte LREG with nlink 2")
    require(link["sparse"] == 0, "f_link.txt is not sparse")

    with open(os.path.join(images_dir, TWO_FRAG), "rb") as handle:
        frag = handle.read()
    frag_img = Image(os.path.join(images_dir, TWO_FRAG))
    frag_walk = walk_all(frag_img)
    tail = frag_walk["/tail.bin"]
    require(tail["type"] == 9, "tail.bin is an LREG")
    require(tail["fragment"] != INVALID_FRAG, "tail.bin carries a fragment")
    require(tail["file_size"] % frag_img.block_size != 0,
            "tail.bin has a partial tail block")
    frag_layout = fragment_layout(frag_img)

    with open(os.path.join(images_dir, TWO_LARGE), "rb") as handle:
        large = handle.read()
    large_img = Image(os.path.join(images_dir, TWO_LARGE))
    large_walk = walk_all(large_img)
    biglist = large_walk["/biglist.bin"]
    require(biglist["type"] == 9, "biglist.bin is an LREG")
    require(len(block_items(large_img, biglist)) >= 2049,
            "biglist.bin has at least 2049 block-list words")
    blocks = inode_metadata_blocks(large_img, biglist)
    require(len(blocks) >= 2, "biglist.bin's block list crosses blocks")
    require(large_walk["/"]["record_block"] not in blocks[1:],
            "root inode is outside the later block-list metadata blocks")
    candidate = blocks[1]
    require(u16(large, candidate) & COMP_BIT,
            "candidate metadata block is stored uncompressed")
    payload = large[candidate + 2:candidate + 2 + 4096]
    try:
        zlib.decompress(payload[:64])
    except zlib.error:
        pass
    else:
        raise SystemExit("precondition failed: candidate payload inflates")

    with open(os.path.join(images_dir, TWO_DIR), "rb") as handle:
        dir_data = handle.read()
    dir_img = Image(os.path.join(images_dir, TWO_DIR))
    dir_walk = walk_all(dir_img)
    bigdir = dir_walk["/bigdir"]
    require(bigdir["type"] == 8 and bigdir["i_count"] >= 3,
            "bigdir is an LDIR with at least three index items")
    items = ldir_index(dir_img, bigdir)
    require(len(items) == bigdir["i_count"], "index items parse")
    index_segments = index_item_segments(dir_img, bigdir)

    def patch_at(img, data, inode, relative, fmt, value):
        segments = field_at(img, inode, relative, struct.calcsize(fmt))
        return patch_stream(data, segments, struct.pack(fmt, value))

    def emit(name, data):
        if selected is not None and name + ".sqfs" not in selected:
            return
        _emit(images_dir, name, data)

    data = patch_at(basic_img, basic, link, LREG_SPARSE, "<Q", 1000)
    emit("bad2_sparse_wrap", data)
    data = patch_at(basic_img, basic, link, LREG_FILE_SIZE, "<Q", 1 << 63)
    emit("bad2_lreg_size_negative", data)

    data = patch_at(frag_img, frag, tail, LREG_FILE_SIZE, "<Q",
                    frag_img.block_size)
    emit("bad2_lreg_frag_blocksize", data)
    data = patch_at(frag_img, frag, tail, LREG_FILE_SIZE, "<Q", 0)
    emit("bad2_lreg_frag_zero_size", data)
    data = patch_at(frag_img, frag, tail, LREG_FRAGMENT, "<I",
                    frag_img.fragments)
    emit("bad2_lreg_frag_oob", data)

    header = u16(frag, frag_layout["meta_abs"])
    require(header & COMP_BIT,
            "fragment metadata block is stored uncompressed")
    data = patch_field(frag, frag_layout["meta_abs"], "<H",
                       header & 0x7FFF)
    emit("bad2_lreg_frag_meta", data)
    reserved = frag_layout["item_size"] | 0x02000000
    require((reserved & 0x01FFFFFF) ==
            (frag_layout["item_size"] & 0x01FFFFFF),
            "only fragment size bits 25-31 change")
    emit("bad2_lreg_frag_reserved",
         patch_field(frag, frag_layout["body_abs"] + 8, "<I", reserved))

    emit("bad2_biglist_meta_badgzip",
         patch_field(large, candidate, "<H", u16(large, candidate) & 0x7FFF))
    data = patch_at(large_img, large, biglist, LREG_START_BLOCK, "<Q",
                    large_img.bytes_used)
    emit("bad2_biglist_data_oob", data)

    late = items[-1]
    first_index = items[0]["index"]
    require(first_index != 0, "index[0] is non-zero")
    data = patch_stream(dir_data, index_segments[0]["size_segments"],
                        struct.pack("<I", 300))
    emit("bad2_dir_index_size", data)
    data = patch_stream(dir_data, index_segments[1]["index_segments"],
                        struct.pack("<I", first_index - 16))
    emit("bad2_dir_index_nonmono", data)
    data = patch_stream(dir_data, index_segments[0]["start_block_segments"],
                        struct.pack("<I", 0x7FFFF000))
    emit("bad2_dir_index_block_oob", data)
    require(late["index"] > first_index, "the index is ascending")


def main():
    if len(sys.argv) != 5:
        raise SystemExit("usage: mutate.py <source> <target> <offset> <hex>")
    offset = int(sys.argv[3], 0)
    payload = bytes.fromhex(sys.argv[4])
    patch_file(sys.argv[1], sys.argv[2], [(offset, payload)])


if __name__ == "__main__":
    main()
