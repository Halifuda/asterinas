// SPDX-License-Identifier: MPL-2.0

//! The inode reference and the inode record bodies as the image states them.
//!
//! An inode is named by a 48-bit byte offset relative to the inode table,
//! plus a 16-bit offset inside the decompressed metadata block that holds it.
//! [`InodeRef`] is that pair in the image's own shape: table-relative and unresolved.
//! A reader adds the table's image position before it addresses a block.
//! The record starts with a 16-byte header common to every inode,
//! followed by a body whose layout the header's type word selects.
//!
//! Every type here decodes the bytes of one record and no more:
//! assembling a record out of the metadata stream,
//! and checking it against the mount,
//! happens in the readers built on these bytes.
//! This layer decodes the fixed-width bodies a mount needs:
//! the basic and the extended bodies of a directory and of a regular file,
//! and the fixed parts of the special bodies —
//! a symbolic link's target length, a device's `rdev`, and the IPC types' link count.
//! A variable-length tail (a block list, a directory index, or a symbolic link's
//! target bytes) begins where the fixed part ends and is read by the reader built
//! on these bytes.

#![short_vis_path::add(squashfs)]

use super::{superblock::ImageOffset, table_ref::TableRefEncoding};
use crate::prelude::Pod;

/// Produced by: InodeKind::from_inode_type, from_dir_entry_type. Users: read::inode_record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in squashfs) enum InodeKind {
    /// Owner: InodeKind. Users: from_inode_type, from_dir_entry_type.
    Dir,
    /// Owner: InodeKind. Users: from_inode_type, from_dir_entry_type.
    File,
    /// Owner: InodeKind. Users: from_inode_type, from_dir_entry_type.
    Symlink,
    /// Owner: InodeKind. Users: from_inode_type, from_dir_entry_type.
    BlockDevice,
    /// Owner: InodeKind. Users: from_inode_type, from_dir_entry_type.
    CharDevice,
    /// Owner: InodeKind. Users: from_inode_type, from_dir_entry_type.
    Fifo,
    /// Owner: InodeKind. Users: from_inode_type, from_dir_entry_type.
    Socket,
    /// Owner: InodeKind. Users: from_inode_type.
    ExtendedDir,
    /// Owner: InodeKind. Users: from_inode_type.
    ExtendedFile,
    /// Owner: InodeKind. Users: from_inode_type.
    ExtendedSymlink,
    /// Owner: InodeKind. Users: from_inode_type.
    ExtendedBlockDevice,
    /// Owner: InodeKind. Users: from_inode_type.
    ExtendedCharDevice,
    /// Owner: InodeKind. Users: from_inode_type.
    ExtendedFifo,
    /// Owner: InodeKind. Users: from_inode_type.
    ExtendedSocket,
}

impl InodeKind {
    /// Caller: read::inode_record::InodeRecord::read. Callee: none.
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

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn from_dir_entry_type(word: u16) -> Option<Self> {
        match word {
            1 => Some(Self::Dir),
            2 => Some(Self::File),
            3 => Some(Self::Symlink),
            4 => Some(Self::BlockDevice),
            5 => Some(Self::CharDevice),
            6 => Some(Self::Fifo),
            7 => Some(Self::Socket),
            _ => None,
        }
    }
}

/// Produced by: InodeRef::decode, from_parts. Users: SuperBlock, DirEntry.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct InodeRef {
    /// Owner: InodeRef. Users: inode_table_offset.
    inode_table_offset: u64,
    /// Owner: InodeRef. Users: in_block_offset.
    in_block_offset: u16,
}

impl InodeRef {
    /// Users: read::inode_record::InodeRecord::read.
    pub(in squashfs) const SIZE: usize = TableRefEncoding::SIZE;

    /// Bound the table-relative offset to the 48 bits the image stores.
    const INODE_TABLE_OFFSET_LIMIT: u64 = 1u64 << (8 * TableRefEncoding::TABLE_OFFSET_WIDTH);

    /// Caller: SuperBlock::decode. Callee: TableRefEncoding::decode, from_parts.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let encoding = TableRefEncoding::decode(bytes)?;
        Self::from_parts(encoding.table_offset(), encoding.in_block_offset())
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn from_parts(inode_table_offset: u64, in_block_offset: u16) -> Option<Self> {
        if inode_table_offset >= Self::INODE_TABLE_OFFSET_LIMIT {
            return None;
        }
        Some(Self {
            inode_table_offset,
            in_block_offset,
        })
    }

    /// Caller: MetadataRef::from_inode_ref. Callee: none.
    pub(in squashfs) fn inode_table_offset(&self) -> u64 {
        self.inode_table_offset
    }

    /// Caller: MetadataRef::from_inode_ref. Callee: none.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }
}

/// Produced by: InodeHeader::decode. Users: read::inode_record::InodeRecord.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct InodeHeader {
    /// Owner: InodeHeader. Users: inode_type.
    inode_type: u16,
    /// Owner: InodeHeader. Users: mode.
    mode: u16,
    /// Owner: InodeHeader. Users: uid_index.
    uid_index: u16,
    /// Owner: InodeHeader. Users: gid_index.
    gid_index: u16,
    /// Owner: InodeHeader. Users: mtime.
    mtime: u32,
    /// Owner: InodeHeader. Users: inode_number.
    inode_number: u32,
}

impl InodeHeader {
    /// Users: read::inode_record::InodeRecord::read.
    pub(in squashfs) const SIZE: usize = 16;

    /// Caller: read::inode_record::InodeRecord::read. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Caller: read::inode_record::InodeRecord::kind. Callee: none.
    pub(in squashfs) fn inode_type(&self) -> u16 {
        self.inode_type
    }

    /// Caller: inode::SquashfsInode::mode_impl. Callee: none.
    pub(in squashfs) fn mode(&self) -> u16 {
        self.mode
    }

    /// Caller: inode::SquashfsInode::owner_impl. Callee: none.
    pub(in squashfs) fn uid_index(&self) -> u16 {
        self.uid_index
    }

    /// Caller: inode::SquashfsInode::group_impl. Callee: none.
    pub(in squashfs) fn gid_index(&self) -> u16 {
        self.gid_index
    }

    /// Caller: inode::SquashfsInode::metadata_impl. Callee: none.
    pub(in squashfs) fn mtime(&self) -> u32 {
        self.mtime
    }

    /// Caller: read::inode_record::InodeRecord::inode_number. Callee: none.
    pub(in squashfs) fn inode_number(&self) -> u32 {
        self.inode_number
    }
}

const _: () = assert!(size_of::<InodeHeader>() == InodeHeader::SIZE);

/// Produced by: RegInode::decode. Users: read::inode_record, read::block_list.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct RegInode {
    /// Owner: RegInode. Users: data_block_start.
    data_block_start: u32,
    /// Owner: RegInode. Users: fragment_index.
    fragment_index: u32,
    /// Owner: RegInode. Users: fragment_in_block_offset.
    fragment_in_block_offset: u32,
    /// Owner: RegInode. Users: file_size.
    file_size: u32,
}

impl RegInode {
    /// Users: read::inode_record::InodeRecord::read.
    pub(in squashfs) const SIZE: usize = 16;

    /// Users: RegInode::data_block_count, inode::read_page_async.
    pub(in squashfs) const NO_FRAGMENT_MARKER: u32 = 0xffff_ffff;

    /// Caller: read::inode_record::InodeRecord::read. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Caller: read::block_list::BlockListCursor::new. Callee: none.
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        u64::from(self.data_block_start)
    }

    /// Caller: RegInode::data_block_count, last_block_expected_len,
    /// inode::read_page_async. Callee: none.
    pub(in squashfs) fn fragment_index(&self) -> u32 {
        self.fragment_index
    }

    /// Caller: read::block_list::BlockListCursor::new. Callee: none.
    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        self.fragment_in_block_offset
    }

    /// Caller: RegInode::data_block_count, last_block_expected_len. Callee: none.
    pub(in squashfs) fn file_size(&self) -> u32 {
        self.file_size
    }

    /// Caller: read::block_list::BlockListCursor::new. Callee: file_size, fragment_index.
    pub(in squashfs) fn data_block_count(&self, block_size: usize) -> usize {
        let file_size = self.file_size() as usize;
        if self.fragment_index() == Self::NO_FRAGMENT_MARKER {
            file_size.div_ceil(block_size)
        } else {
            file_size / block_size
        }
    }

    /// Caller: read::block_list::BlockListCursor::new. Callee: file_size, fragment_index.
    pub(in squashfs) fn last_block_expected_len(&self, block_size: usize) -> usize {
        if self.fragment_index() != Self::NO_FRAGMENT_MARKER {
            return block_size;
        }
        let file_size = self.file_size() as usize;
        match file_size % block_size {
            0 if file_size != 0 => block_size,
            remainder => remainder,
        }
    }
}

const _: () = assert!(size_of::<RegInode>() == RegInode::SIZE);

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
    /// Hold the fragment index, or `0xffff_ffff` when the file has no fragment.
    fragment_index: u32,
    /// Hold the tail's byte offset inside the fragment block.
    fragment_in_block_offset: u32,
    /// Hold the xattr id, or `0xffff_ffff` when the inode has none.
    xattr_index: u32,
}

impl LRegInode {
    /// Give the LREG body its forty bytes.
    pub(in squashfs) const SIZE: usize = 40;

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

    /// Returns the fragment index, or `0xffff_ffff` when the file has no fragment.
    pub(in squashfs) fn fragment_index(&self) -> u32 {
        self.fragment_index
    }

    /// Returns the tail's byte offset inside the fragment block.
    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        self.fragment_in_block_offset
    }

    /// Returns the xattr id, or `0xffff_ffff` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const _: () = assert!(size_of::<LRegInode>() == LRegInode::SIZE);

/// Produced by: DirInode::decode. Users: read::dir::DirCursor::new, inode::metadata_impl.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirInode {
    /// Owner: DirInode. Users: directory_table_offset.
    directory_table_offset: u32,
    /// Owner: DirInode. Users: nlink.
    nlink: u32,
    /// Owner: DirInode. Users: stored_size_plus_dot_entries.
    stored_size_plus_dot_entries: u16,
    /// Owner: DirInode. Users: in_block_offset.
    in_block_offset: u16,
    /// Owner: DirInode. Users: parent_inode.
    parent_inode: u32,
}

impl DirInode {
    /// Users: read::inode_record::InodeRecord::read.
    pub(in squashfs) const SIZE: usize = 16;

    /// Caller: read::inode_record::InodeRecord::read. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Caller: read::dir::DirCursor::new. Callee: none.
    pub(in squashfs) fn directory_table_offset(&self) -> u32 {
        self.directory_table_offset
    }

    /// Caller: inode::SquashfsInode::metadata_impl. Callee: none.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Caller: read::dir::DirCursor::new. Callee: none.
    pub(in squashfs) fn stored_size_plus_dot_entries(&self) -> u16 {
        self.stored_size_plus_dot_entries
    }

    /// Caller: read::dir::DirCursor::new. Callee: none.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }

    /// Caller: inode::SquashfsInode::lookup_impl. Callee: none.
    pub(in squashfs) fn parent_inode(&self) -> u32 {
        self.parent_inode
    }
}

const _: () = assert!(size_of::<DirInode>() == DirInode::SIZE);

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
    /// Hold the xattr id, or `0xffff_ffff` when the inode has none.
    xattr_index: u32,
}

impl LDirInode {
    /// Give the LDIR body its twenty-four bytes.
    pub(in squashfs) const SIZE: usize = 24;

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

    /// Returns the xattr id, or `0xffff_ffff` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const _: () = assert!(size_of::<LDirInode>() == LDirInode::SIZE);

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
    pub(in squashfs) const SIZE: usize = 8;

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

const _: () = assert!(size_of::<SymlinkInode>() == SymlinkInode::SIZE);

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
    pub(in squashfs) const SIZE: usize = 8;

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

const _: () = assert!(size_of::<DeviceInode>() == DeviceInode::SIZE);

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
    /// Hold the xattr id, or `0xffff_ffff` when the inode has none.
    xattr_index: u32,
}

impl LDeviceInode {
    /// Give the extended device body its twelve bytes.
    pub(in squashfs) const SIZE: usize = 12;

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

    /// Returns the xattr id, or `0xffff_ffff` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const _: () = assert!(size_of::<LDeviceInode>() == LDeviceInode::SIZE);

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
    pub(in squashfs) const SIZE: usize = 4;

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

const _: () = assert!(size_of::<IpcInode>() == IpcInode::SIZE);

/// Hold the fixed part of an extended FIFO or socket's body.
///
/// The fixed part is eight bytes: the hard link count and the xattr id.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LIpcInode {
    /// Hold the hard link count the image states.
    nlink: u32,
    /// Hold the xattr id, or `0xffff_ffff` when the inode has none.
    xattr_index: u32,
}

impl LIpcInode {
    /// Give the extended IPC body its eight bytes.
    pub(in squashfs) const SIZE: usize = 8;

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

    /// Returns the xattr id, or `0xffff_ffff` when the inode has none.
    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index
    }
}

const _: () = assert!(size_of::<LIpcInode>() == LIpcInode::SIZE);
