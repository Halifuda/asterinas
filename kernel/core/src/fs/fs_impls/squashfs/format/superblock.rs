// SPDX-License-Identifier: MPL-2.0

//! The 96-byte superblock every reader of a mount takes its numbers from.
//!
//! The superblock is the only record a mount reads before it trusts anything else.
//! It states the magic word, the version, the block size and its logarithm,
//! the position and length of every table, and the reference to the root inode.
//! The root reference is counted from the inode table's image position, not from zero.
//! Those fields constrain each other:
//! the block size is a power of two that its own logarithm states,
//! no block may be smaller than a page, the tables must not overlap,
//! and the image may not claim more bytes than the device holds.
//!
//! [`SuperBlock`] is both that record and the geometry that results from reading it.
//! Decoding is the only place that validates the record,
//! so a value of the type is a record every later reader may rely on without
//! re-checking it.
//! The one relation the record cannot state about itself,
//! that the image claims no more bytes than the device holds,
//! is checked when the image is opened.
//!
//! The record is decoded field by field, and the root reference becomes two integers,
//! so this type carries no `repr(C)` or `Pod`.

#![short_vis_path::add(squashfs)]

use ostd::mm::PAGE_SIZE;

use super::{block::METADATA_BLOCK_SIZE, inode::InodeRef};

/// Users: Image, MetadataRef, StoredBlock, MetaEntry, IdTable.
pub(in squashfs) type ImageOffset = u64;

/// Users: read::xattr_id::XattrIdTable::load.
pub(in squashfs) const NO_TABLE_START: ImageOffset = ImageOffset::MAX;

/// Produced by: SuperBlock::decode. Users: Image, IdTable::load, InodeRecord::read.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct SuperBlock {
    /// Owner: SuperBlock. Users: decode.
    magic: u32,
    /// Owner: SuperBlock. Users: inodes.
    inodes: u32,
    /// Owner: SuperBlock. Users: none.
    mkfs_time: u32,
    /// Owner: SuperBlock. Users: block_size.
    block_size: u32,
    /// Owner: SuperBlock. Users: fragments.
    fragments: u32,
    /// Owner: SuperBlock. Users: compression_id.
    compression: u16,
    /// Owner: SuperBlock. Users: SuperBlock::decode.
    block_log: u16,
    /// Owner: SuperBlock. Users: none.
    flags: u16,
    /// Owner: SuperBlock. Users: no_ids.
    no_ids: u16,
    /// Owner: SuperBlock. Users: decode.
    major: u16,
    /// Owner: SuperBlock. Users: decode.
    minor: u16,
    /// Owner: SuperBlock. Users: root_inode.
    root_inode: InodeRef,
    /// Owner: SuperBlock. Users: stored_bytes.
    stored_bytes: u64,
    /// Owner: SuperBlock. Users: id_table_start.
    id_table_start: ImageOffset,
    /// Owner: SuperBlock. Users: xattr_id_table_start.
    xattr_id_table_start: ImageOffset,
    /// Owner: SuperBlock. Users: inode_table_start.
    inode_table_start: ImageOffset,
    /// Owner: SuperBlock. Users: directory_table_start.
    directory_table_start: ImageOffset,
    /// Owner: SuperBlock. Users: fragment_table_start.
    fragment_table_start: ImageOffset,
    /// Owner: SuperBlock. Users: lookup_table_start.
    lookup_table_start: ImageOffset,
}

impl SuperBlock {
    /// Users: read::image::Image::open.
    pub(in squashfs) const SIZE: usize = 96;

    /// Users: SuperBlock::decode.
    const MAGIC: u32 = 0x7371_7368;

    /// Cap the block log at the largest value the format allows.
    const BLOCK_LOG_MAX: u16 = 20;

    /// Cap the block size at one mebibyte.
    const BLOCK_SIZE_MAX: u32 = 1 << Self::BLOCK_LOG_MAX;

    /// Start the record with the magic word.
    const MAGIC_POS: usize = 0x00;
    /// Reserve four bytes for the magic word.
    const MAGIC_WIDTH: usize = 4;
    /// Place the inode count right after the magic word.
    const INODES_POS: usize = 0x04;
    /// Reserve four bytes for the inode count.
    const INODES_WIDTH: usize = 4;
    /// Place the creation time after the inode count.
    const MKFS_TIME_POS: usize = 0x08;
    /// Reserve four bytes for the creation time.
    const MKFS_TIME_WIDTH: usize = 4;
    /// Place the block size after the creation time.
    const BLOCK_SIZE_POS: usize = 0x0C;
    /// Reserve four bytes for the block size.
    const BLOCK_SIZE_WIDTH: usize = 4;
    /// Place the fragment count after the block size.
    const FRAGMENTS_POS: usize = 0x10;
    /// Reserve four bytes for the fragment count.
    const FRAGMENTS_WIDTH: usize = 4;
    /// Place the compression id after the fragment count.
    const COMPRESSION_POS: usize = 0x14;
    /// Reserve two bytes for the compression id.
    const COMPRESSION_WIDTH: usize = 2;
    /// Place the block size logarithm after the compression id.
    const BLOCK_LOG_POS: usize = 0x16;
    /// Reserve two bytes for the block size logarithm.
    const BLOCK_LOG_WIDTH: usize = 2;
    /// Place the flag word after the block size logarithm.
    const FLAGS_POS: usize = 0x18;
    /// Reserve two bytes for the flag word.
    const FLAGS_WIDTH: usize = 2;
    /// Place the id table's entry count after the flag word.
    const NO_IDS_POS: usize = 0x1A;
    /// Reserve two bytes for the id table's entry count.
    const NO_IDS_WIDTH: usize = 2;
    /// Place the major version after the id table's entry count.
    const MAJOR_POS: usize = 0x1C;
    /// Reserve two bytes for the major version.
    const MAJOR_WIDTH: usize = 2;
    /// Place the minor version after the major version.
    const MINOR_POS: usize = 0x1E;
    /// Reserve two bytes for the minor version.
    const MINOR_WIDTH: usize = 2;
    /// Place the root inode reference after the minor version.
    const ROOT_INODE_POS: usize = 0x20;
    /// Reserve the reference's full width for the root inode.
    const ROOT_INODE_WIDTH: usize = InodeRef::SIZE;
    /// Place the image's byte count after the root inode reference.
    const STORED_BYTES_POS: usize = 0x28;
    /// Reserve eight bytes for the image's byte count.
    const STORED_BYTES_WIDTH: usize = 8;
    /// Place the id table's image position after the byte count.
    const ID_TABLE_START_POS: usize = 0x30;
    /// Reserve eight bytes for the id table's image position.
    const ID_TABLE_START_WIDTH: usize = 8;
    /// Place the xattr id table's image position after the id table.
    const XATTR_ID_TABLE_START_POS: usize = 0x38;
    /// Reserve eight bytes for the xattr id table's image position.
    const XATTR_ID_TABLE_START_WIDTH: usize = 8;
    /// Place the inode table's image position after the xattr id table.
    const INODE_TABLE_START_POS: usize = 0x40;
    /// Reserve eight bytes for the inode table's image position.
    const INODE_TABLE_START_WIDTH: usize = 8;
    /// Place the directory table's image position after the inode table.
    const DIRECTORY_TABLE_START_POS: usize = 0x48;
    /// Reserve eight bytes for the directory table's image position.
    const DIRECTORY_TABLE_START_WIDTH: usize = 8;
    /// Place the fragment table's image position after the directory table.
    const FRAGMENT_TABLE_START_POS: usize = 0x50;
    /// Reserve eight bytes for the fragment table's image position.
    const FRAGMENT_TABLE_START_WIDTH: usize = 8;
    /// Place the lookup table's image position after the fragment table.
    const LOOKUP_TABLE_START_POS: usize = 0x58;
    /// Reserve eight bytes for the lookup table's image position.
    const LOOKUP_TABLE_START_WIDTH: usize = 8;

    /// Read a two-byte little-endian field at `pos`.
    fn read_u16(bytes: &[u8], pos: usize) -> u16 {
        u16::from_le_bytes(
            bytes[pos..pos + 2]
                .try_into()
                .expect("the length is checked"),
        )
    }

    /// Read a four-byte little-endian field at `pos`.
    fn read_u32(bytes: &[u8], pos: usize) -> u32 {
        u32::from_le_bytes(
            bytes[pos..pos + 4]
                .try_into()
                .expect("the length is checked"),
        )
    }

    /// Read an eight-byte little-endian field at `pos`.
    fn read_u64(bytes: &[u8], pos: usize) -> u64 {
        u64::from_le_bytes(
            bytes[pos..pos + 8]
                .try_into()
                .expect("the length is checked"),
        )
    }

    /// Caller: read::image::Image::open. Callee: InodeRef::decode.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }

        let magic = Self::read_u32(bytes, Self::MAGIC_POS);
        if magic != Self::MAGIC {
            return None;
        }

        let major = Self::read_u16(bytes, Self::MAJOR_POS);
        let minor = Self::read_u16(bytes, Self::MINOR_POS);
        if major != 4 || minor != 0 {
            return None;
        }

        let block_size = Self::read_u32(bytes, Self::BLOCK_SIZE_POS);
        let block_log = Self::read_u16(bytes, Self::BLOCK_LOG_POS);
        if block_size > Self::BLOCK_SIZE_MAX {
            return None;
        }
        if block_log > Self::BLOCK_LOG_MAX {
            return None;
        }
        if block_size != 1 << block_log {
            return None;
        }
        if block_size < PAGE_SIZE as u32 {
            return None;
        }

        let no_ids = Self::read_u16(bytes, Self::NO_IDS_POS);
        if no_ids == 0 {
            return None;
        }

        let stored_bytes = Self::read_u64(bytes, Self::STORED_BYTES_POS);
        if stored_bytes & (1u64 << 63) != 0 {
            return None;
        }

        let root_inode = InodeRef::decode(
            &bytes[Self::ROOT_INODE_POS..Self::ROOT_INODE_POS + Self::ROOT_INODE_WIDTH],
        )?;
        if usize::from(root_inode.in_block_offset()) > METADATA_BLOCK_SIZE {
            return None;
        }

        let inode_table_start = Self::read_u64(bytes, Self::INODE_TABLE_START_POS);
        let directory_table_start = Self::read_u64(bytes, Self::DIRECTORY_TABLE_START_POS);
        if inode_table_start >= directory_table_start {
            return None;
        }

        let fragments = Self::read_u32(bytes, Self::FRAGMENTS_POS);
        let fragment_table_start = Self::read_u64(bytes, Self::FRAGMENT_TABLE_START_POS);
        let lookup_table_start = Self::read_u64(bytes, Self::LOOKUP_TABLE_START_POS);
        let id_table_start = Self::read_u64(bytes, Self::ID_TABLE_START_POS);
        let xattr_id_table_start = Self::read_u64(bytes, Self::XATTR_ID_TABLE_START_POS);

        // A fragment table start means something only when the fragment count is nonzero.
        let mut next_table = stored_bytes;
        if fragments != 0 {
            next_table = next_table.min(fragment_table_start);
        }
        next_table = next_table
            .min(lookup_table_start)
            .min(id_table_start)
            .min(xattr_id_table_start);
        if directory_table_start > next_table {
            return None;
        }

        Some(Self {
            magic,
            inodes: Self::read_u32(bytes, Self::INODES_POS),
            mkfs_time: Self::read_u32(bytes, Self::MKFS_TIME_POS),
            block_size,
            fragments,
            compression: Self::read_u16(bytes, Self::COMPRESSION_POS),
            block_log,
            flags: Self::read_u16(bytes, Self::FLAGS_POS),
            no_ids,
            major,
            minor,
            root_inode,
            stored_bytes,
            id_table_start,
            xattr_id_table_start,
            inode_table_start,
            directory_table_start,
            fragment_table_start,
            lookup_table_start,
        })
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn inodes(&self) -> u32 {
        self.inodes
    }

    /// Caller: fs::Squashfs::open, BlockListCursor::new. Callee: none.
    pub(in squashfs) fn block_size(&self) -> usize {
        self.block_size as usize
    }

    /// Caller: read::image::Image::read_exact_at. Callee: none.
    pub(in squashfs) fn stored_bytes(&self) -> u64 {
        self.stored_bytes
    }

    /// Caller: fs::Squashfs::open. Callee: none.
    pub(in squashfs) fn inode_table_start(&self) -> ImageOffset {
        self.inode_table_start
    }

    /// Caller: read::dir::DirCursor::new. Callee: none.
    pub(in squashfs) fn directory_table_start(&self) -> ImageOffset {
        self.directory_table_start
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn fragment_table_start(&self) -> ImageOffset {
        self.fragment_table_start
    }

    /// Caller: read::id::IdTable::load. Callee: none.
    pub(in squashfs) fn id_table_start(&self) -> ImageOffset {
        self.id_table_start
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn xattr_id_table_start(&self) -> ImageOffset {
        self.xattr_id_table_start
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn lookup_table_start(&self) -> ImageOffset {
        self.lookup_table_start
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn fragments(&self) -> u32 {
        self.fragments
    }

    /// Caller: read::id::IdTable::load, InodeRecord::read. Callee: none.
    pub(in squashfs) fn no_ids(&self) -> u16 {
        self.no_ids
    }

    /// Caller: fs::Squashfs::open. Callee: none.
    pub(in squashfs) fn compression_id(&self) -> u16 {
        self.compression
    }

    /// Caller: fs::Squashfs::open. Callee: none.
    pub(in squashfs) fn root_inode(&self) -> &InodeRef {
        &self.root_inode
    }
}

// Tiling: the fields start where the previous one ends and fill the record exactly.
const _: () = {
    assert!(SuperBlock::MAGIC_POS == 0);
    assert!(SuperBlock::MAGIC_POS + SuperBlock::MAGIC_WIDTH == SuperBlock::INODES_POS);
    assert!(SuperBlock::INODES_POS + SuperBlock::INODES_WIDTH == SuperBlock::MKFS_TIME_POS);
    assert!(SuperBlock::MKFS_TIME_POS + SuperBlock::MKFS_TIME_WIDTH == SuperBlock::BLOCK_SIZE_POS);
    assert!(SuperBlock::BLOCK_SIZE_POS + SuperBlock::BLOCK_SIZE_WIDTH == SuperBlock::FRAGMENTS_POS);
    assert!(SuperBlock::FRAGMENTS_POS + SuperBlock::FRAGMENTS_WIDTH == SuperBlock::COMPRESSION_POS);
    assert!(
        SuperBlock::COMPRESSION_POS + SuperBlock::COMPRESSION_WIDTH == SuperBlock::BLOCK_LOG_POS
    );
    assert!(SuperBlock::BLOCK_LOG_POS + SuperBlock::BLOCK_LOG_WIDTH == SuperBlock::FLAGS_POS);
    assert!(SuperBlock::FLAGS_POS + SuperBlock::FLAGS_WIDTH == SuperBlock::NO_IDS_POS);
    assert!(SuperBlock::NO_IDS_POS + SuperBlock::NO_IDS_WIDTH == SuperBlock::MAJOR_POS);
    assert!(SuperBlock::MAJOR_POS + SuperBlock::MAJOR_WIDTH == SuperBlock::MINOR_POS);
    assert!(SuperBlock::MINOR_POS + SuperBlock::MINOR_WIDTH == SuperBlock::ROOT_INODE_POS);
    assert!(
        SuperBlock::ROOT_INODE_POS + SuperBlock::ROOT_INODE_WIDTH == SuperBlock::STORED_BYTES_POS
    );
    assert!(
        SuperBlock::STORED_BYTES_POS + SuperBlock::STORED_BYTES_WIDTH
            == SuperBlock::ID_TABLE_START_POS
    );
    assert!(
        SuperBlock::ID_TABLE_START_POS + SuperBlock::ID_TABLE_START_WIDTH
            == SuperBlock::XATTR_ID_TABLE_START_POS
    );
    assert!(
        SuperBlock::XATTR_ID_TABLE_START_POS + SuperBlock::XATTR_ID_TABLE_START_WIDTH
            == SuperBlock::INODE_TABLE_START_POS
    );
    assert!(
        SuperBlock::INODE_TABLE_START_POS + SuperBlock::INODE_TABLE_START_WIDTH
            == SuperBlock::DIRECTORY_TABLE_START_POS
    );
    assert!(
        SuperBlock::DIRECTORY_TABLE_START_POS + SuperBlock::DIRECTORY_TABLE_START_WIDTH
            == SuperBlock::FRAGMENT_TABLE_START_POS
    );
    assert!(
        SuperBlock::FRAGMENT_TABLE_START_POS + SuperBlock::FRAGMENT_TABLE_START_WIDTH
            == SuperBlock::LOOKUP_TABLE_START_POS
    );
    assert!(
        SuperBlock::LOOKUP_TABLE_START_POS + SuperBlock::LOOKUP_TABLE_START_WIDTH
            == SuperBlock::SIZE
    );
};
