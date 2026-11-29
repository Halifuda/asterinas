#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Length-preserving patches and the fragment malformed-image recipes.

Usage: python3 -I -B mutate.py <source> <target> <offset> <hex-bytes>

The single-field CLI is for ad-hoc probes. make_fragment_variants() derives the
eleven bad1_frag_* images from one_frag_noID.sqfs and base_noI_noD.sqfs; every
variant patches exactly one field and keeps the image length, so the table
offsets and block lengths stay valid.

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
REG_FRAGMENT_OFF = 20
REG_FRAG_OFFSET_OFF = 24
REG_FILE_SIZE_OFF = 28
DIR_INODE_SIZE = 32
DIR_START_BLOCK_OFF = 16
DIR_FILE_SIZE_OFF = 24
DIR_OFFSET_OFF = 26
DIR_HEADER_SIZE = 12
DIR_ENTRY_SIZE = 8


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


def main():
    if len(sys.argv) != 5:
        raise SystemExit("usage: mutate.py <source> <target> <offset> <hex>")
    offset = int(sys.argv[3], 0)
    payload = bytes.fromhex(sys.argv[4])
    patch_file(sys.argv[1], sys.argv[2], [(offset, payload)])


if __name__ == "__main__":
    main()
