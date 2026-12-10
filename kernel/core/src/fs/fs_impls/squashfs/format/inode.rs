// SPDX-License-Identifier: MPL-2.0

//! The inode reference and the inode record bodies as the image states them.
//!
//! An inode is named by a 48-bit byte offset relative to the inode table plus a 16-bit
//! offset inside the decompressed metadata block that holds it; [`InodeRef`] is that
//! pair in the image's own shape, table-relative and unresolved. A record starts with a
//! 16-byte header whose type word selects one of the fixed-width bodies decoded here.
//! Assembling a record out of the stream, and checking it against the mount, happens in
//! the readers built on these bytes.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;

use super::{
    superblock::ImageOffset,
    table_ref::{TableRef, TableRefEncoding},
};
use crate::prelude::Pod;

/// The image's no-attribute marker in an inode's xattr index field.
pub(in squashfs) const NO_XATTR_INDEX: u32 = 0xffff_ffff;

/// List the kinds a directory entry's type word names, in 1-based order.
const DIR_ENTRY_KINDS: [InodeKind; 7] = [
    InodeKind::Dir,
    InodeKind::File,
    InodeKind::Symlink,
    InodeKind::BlockDevice,
    InodeKind::CharDevice,
    InodeKind::Fifo,
    InodeKind::Socket,
];

/// Bound the entry types the directory table defines, zero meaning unknown.
pub(in squashfs) const MAX_DIR_ENTRY_TYPE: u16 = DIR_ENTRY_KINDS.len() as u16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in squashfs) enum InodeKind {
    Dir,
    File,
    Symlink,
    BlockDevice,
    CharDevice,
    Fifo,
    Socket,
    ExtendedDir,
    ExtendedFile,
    ExtendedSymlink,
    ExtendedBlockDevice,
    ExtendedCharDevice,
    ExtendedFifo,
    ExtendedSocket,
}

impl InodeKind {
    pub(in squashfs) fn from_inode_type(word: u16) -> Option<Self> {
        match word {
            1 => Some(Self::Dir),
            2 => Some(Self::File),
            3 => Some(Self::Symlink),
            4 => Some(Self::BlockDevice),
            5 => Some(Self::CharDevice),
            6 => Some(Self::Fifo),
            7 => Some(Self::Socket),
            8 => Some(Self::ExtendedDir),
            9 => Some(Self::ExtendedFile),
            10 => Some(Self::ExtendedSymlink),
            11 => Some(Self::ExtendedBlockDevice),
            12 => Some(Self::ExtendedCharDevice),
            13 => Some(Self::ExtendedFifo),
            14 => Some(Self::ExtendedSocket),
            _ => None,
        }
    }

    pub(in squashfs) fn from_dir_entry_type(word: u16) -> Option<Self> {
        let index = usize::from(word.checked_sub(1)?);
        DIR_ENTRY_KINDS.get(index).copied()
    }
}

#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct InodeRef(TableRef);

impl InodeRef {
    pub(in squashfs) const SIZE: usize = TableRef::SIZE;

    /// Bound the table-relative offset to the 48 bits the image stores.
    const INODE_TABLE_OFFSET_LIMIT: u64 = 1u64 << (8 * TableRefEncoding::TABLE_OFFSET_WIDTH);

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let reference = TableRef::decode(bytes)?;
        Self::from_parts(reference.table_offset(), reference.in_block_offset())
    }

    pub(in squashfs) fn from_parts(inode_table_offset: u64, in_block_offset: u16) -> Option<Self> {
        if inode_table_offset >= Self::INODE_TABLE_OFFSET_LIMIT {
            return None;
        }
        Some(Self(TableRef::from_parts(
            inode_table_offset,
            in_block_offset,
        )))
    }

    pub(in squashfs) fn inode_table_offset(&self) -> u64 {
        self.0.table_offset()
    }

    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.0.in_block_offset()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct InodeHeader {
    inode_type: u16,
    mode: u16,
    uid_index: u16,
    gid_index: u16,
    mtime: u32,
    inode_number: u32,
}

impl InodeHeader {
    pub(in squashfs) const SIZE: usize = size_of::<InodeHeader>();

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    pub(in squashfs) fn inode_type(&self) -> u16 {
        self.inode_type
    }

    pub(in squashfs) fn mode(&self) -> u16 {
        self.mode
    }

    pub(in squashfs) fn uid_index(&self) -> u16 {
        self.uid_index
    }

    pub(in squashfs) fn gid_index(&self) -> u16 {
        self.gid_index
    }

    pub(in squashfs) fn mtime(&self) -> u32 {
        self.mtime
    }

    pub(in squashfs) fn inode_number(&self) -> u32 {
        self.inode_number
    }
}

const_assert!(size_of::<InodeHeader>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct RegInode {
    data_block_start: u32,
    fragment_index: u32,
    fragment_in_block_offset: u32,
    file_size: u32,
}

impl RegInode {
    pub(in squashfs) const SIZE: usize = size_of::<RegInode>();

    pub(in squashfs) const NO_FRAGMENT_MARKER: u32 = 0xffff_ffff;

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        u64::from(self.data_block_start)
    }

    pub(in squashfs) fn fragment_index(&self) -> u32 {
        self.fragment_index
    }

    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        self.fragment_in_block_offset
    }

    pub(in squashfs) fn file_size(&self) -> u32 {
        self.file_size
    }

    /// Report whether the file keeps its tail in a fragment block.
    fn has_fragment(&self) -> bool {
        self.fragment_index() != Self::NO_FRAGMENT_MARKER
    }

    pub(in squashfs) fn data_block_count(&self, block_size: usize) -> usize {
        let file_size = self.file_size() as usize;
        if self.has_fragment() {
            file_size / block_size
        } else {
            file_size.div_ceil(block_size)
        }
    }

    pub(in squashfs) fn last_block_expected_len(&self, block_size: usize) -> usize {
        if self.has_fragment() {
            return block_size;
        }
        let file_size = self.file_size() as usize;
        match file_size % block_size {
            0 if file_size != 0 => block_size,
            remainder => remainder,
        }
    }
}

const_assert!(size_of::<RegInode>() == 16);

/// Hold the LREG body's fixed-width fields in the image's order.
///
/// The body is forty bytes: three 8-byte values, then four 4-byte values.
/// With the shared 16-byte header the whole fixed part is 56 bytes,
/// and the block list follows it with no padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LRegInode {
    /// Hold the first data block's absolute image position.
    data_block_start: u64,
    /// Hold the file's length in bytes.
    file_size: u64,
    /// Hold the number of sparse bytes the file states.
    sparse: u64,
    /// Hold the hard link count the image states.
    nlink: u32,
    /// Hold the fragment index, or `RegInode::NO_FRAGMENT_MARKER` when the file has no fragment.
    fragment_index: u32,
    /// Hold the tail's byte offset inside the fragment block.
    fragment_in_block_offset: u32,
    /// Hold the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: u32,
}

impl LRegInode {
    /// Give the LREG body its forty bytes.
    pub(in squashfs) const SIZE: usize = size_of::<LRegInode>();

    /// Decodes the body from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the first data block's absolute image position.
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }

    /// Returns the file's length in bytes.
    pub(in squashfs) fn file_size(&self) -> u64 {
        self.file_size
    }

    /// Returns the number of sparse bytes the file states.
    pub(in squashfs) fn sparse(&self) -> u64 {
        self.sparse
    }

    /// Returns the hard link count the image states.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Returns the fragment index, or `RegInode::NO_FRAGMENT_MARKER` when the file has no fragment.
    pub(in squashfs) fn fragment_index(&self) -> u32 {
        self.fragment_index
    }

    /// Returns the tail's byte offset inside the fragment block.
    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        self.fragment_in_block_offset
    }

    /// Returns the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const_assert!(size_of::<LRegInode>() == 40);

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirInode {
    directory_table_offset: u32,
    nlink: u32,
    stored_size_plus_dot_entries: u16,
    in_block_offset: u16,
    parent_inode: u32,
}

impl DirInode {
    pub(in squashfs) const SIZE: usize = size_of::<DirInode>();

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    pub(in squashfs) fn directory_table_offset(&self) -> u32 {
        self.directory_table_offset
    }

    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    pub(in squashfs) fn stored_size_plus_dot_entries(&self) -> u16 {
        self.stored_size_plus_dot_entries
    }

    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }

    pub(in squashfs) fn parent_inode(&self) -> u32 {
        self.parent_inode
    }
}

const_assert!(size_of::<DirInode>() == 16);

/// Hold the LDIR body's fixed-width fields in the image's order.
///
/// The body is twenty-four bytes: four 4-byte values, two 2-byte values, then
/// the 4-byte xattr id. With the shared 16-byte header the whole fixed part is
/// 40 bytes, and the index array follows it with no padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LDirInode {
    /// Hold the hard link count the image states.
    nlink: u32,
    /// Hold the directory data's byte count plus the three synthesized bytes.
    stored_size_plus_dot_entries: u32,
    /// Hold the directory metadata block's table-relative offset.
    directory_table_offset: u32,
    /// Hold the parent directory's inode number.
    parent_inode: u32,
    /// Hold the number of index entries that follow the body.
    index_count: u16,
    /// Hold the directory data's offset inside the first metadata block.
    in_block_offset: u16,
    /// Hold the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: u32,
}

impl LDirInode {
    /// Give the LDIR body its twenty-four bytes.
    pub(in squashfs) const SIZE: usize = size_of::<LDirInode>();

    /// Decodes the body from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the hard link count the image states.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Returns the directory data's byte count plus the three synthesized bytes.
    pub(in squashfs) fn stored_size_plus_dot_entries(&self) -> u32 {
        self.stored_size_plus_dot_entries
    }

    /// Returns the directory metadata block's table-relative offset.
    pub(in squashfs) fn directory_table_offset(&self) -> u32 {
        self.directory_table_offset
    }

    /// Returns the parent directory's inode number.
    pub(in squashfs) fn parent_inode(&self) -> u32 {
        self.parent_inode
    }

    /// Returns the number of index entries that follow the body.
    pub(in squashfs) fn index_count(&self) -> u16 {
        self.index_count
    }

    /// Returns the directory data's offset inside the first metadata block.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }

    /// Returns the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const_assert!(size_of::<LDirInode>() == 24);

/// Hold the fixed part of a symbolic link's body, before its target bytes.
///
/// The fixed part is eight bytes: the hard link count and the target's length.
/// Those two values are shared by the basic link (type 3) and the extended link
/// (type 10); the extended form's xattr id follows the target bytes rather than
/// the fixed part, so the same record states both layouts.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct SymlinkInode {
    /// Hold the hard link count the image states.
    nlink: u32,
    /// Hold the target's length in bytes.
    symlink_size: u32,
}

impl SymlinkInode {
    /// Give the symlink body its eight bytes.
    pub(in squashfs) const SIZE: usize = size_of::<SymlinkInode>();

    /// Decodes the body from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the hard link count the image states.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Returns the target's length in bytes.
    pub(in squashfs) fn symlink_size(&self) -> u32 {
        self.symlink_size
    }
}

const_assert!(size_of::<SymlinkInode>() == 8);

/// Hold the fixed part of a block or character device's body.
///
/// The fixed part is eight bytes: the hard link count and the encoded device number.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DeviceInode {
    /// Hold the hard link count the image states.
    nlink: u32,
    /// Hold the encoded device number.
    rdev: u32,
}

impl DeviceInode {
    /// Give the device body its eight bytes.
    pub(in squashfs) const SIZE: usize = size_of::<DeviceInode>();

    /// Decodes the body from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the hard link count the image states.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Returns the encoded device number.
    pub(in squashfs) fn rdev(&self) -> u32 {
        self.rdev
    }
}

const_assert!(size_of::<DeviceInode>() == 8);

/// Hold the fixed part of an extended block or character device's body.
///
/// The fixed part is twelve bytes: the device's two fields and the xattr id.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LDeviceInode {
    /// Hold the hard link count the image states.
    nlink: u32,
    /// Hold the encoded device number.
    rdev: u32,
    /// Hold the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: u32,
}

impl LDeviceInode {
    /// Give the extended device body its twelve bytes.
    pub(in squashfs) const SIZE: usize = size_of::<LDeviceInode>();

    /// Decodes the body from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the hard link count the image states.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Returns the encoded device number.
    pub(in squashfs) fn rdev(&self) -> u32 {
        self.rdev
    }

    /// Returns the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const_assert!(size_of::<LDeviceInode>() == 12);

/// Hold the fixed part of a FIFO or socket's body.
///
/// The fixed part is four bytes: the hard link count. Both kinds keep a zero
/// device number, so the image states none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct IpcInode {
    /// Hold the hard link count the image states.
    nlink: u32,
}

impl IpcInode {
    /// Give the IPC body its four bytes.
    pub(in squashfs) const SIZE: usize = size_of::<IpcInode>();

    /// Decodes the body from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the hard link count the image states.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }
}

const_assert!(size_of::<IpcInode>() == 4);

/// Hold the fixed part of an extended FIFO or socket's body.
///
/// The fixed part is eight bytes: the hard link count and the xattr id.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LIpcInode {
    /// Hold the hard link count the image states.
    nlink: u32,
    /// Hold the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: u32,
}

impl LIpcInode {
    /// Give the extended IPC body its eight bytes.
    pub(in squashfs) const SIZE: usize = size_of::<LIpcInode>();

    /// Decodes the body from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the hard link count the image states.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Returns the xattr id, or `NO_XATTR_INDEX` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const_assert!(size_of::<LIpcInode>() == 8);
