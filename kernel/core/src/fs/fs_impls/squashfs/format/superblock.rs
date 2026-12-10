// SPDX-License-Identifier: MPL-2.0

//! The 96-byte superblock every reader of a mount takes its numbers from.
//!
//! The superblock is the only record a mount reads before it trusts anything else:
//! magic, version, block size and its logarithm, the position and length of every
//! table, and the reference to the root inode, counted from the inode table.
//! [`SuperBlock`] is both that record and the geometry reading it produces, so a value
//! of the type is a record every later reader may rely on without re-checking.

#![short_vis_path::add(squashfs)]

use ostd::{const_assert, mm::PAGE_SIZE};

use super::{block::METADATA_BLOCK_SIZE, inode::InodeRef};

pub(in squashfs) type ImageOffset = u64;

pub(in squashfs) const NO_TABLE_START: ImageOffset = ImageOffset::MAX;

#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct SuperBlock {
    inodes: u32,
    /// Decode for the layout only; the record tiles through this field.
    #[expect(
        dead_code,
        reason = "decoded to tile the 96-byte record; not read by this driver"
    )]
    mkfs_time: u32,
    block_size: u32,
    fragments: u32,
    compression: u16,
    /// Decode for the layout only; the record tiles through this field.
    #[expect(
        dead_code,
        reason = "decoded to tile the 96-byte record; not read by this driver"
    )]
    flags: u16,
    no_ids: u16,
    root_inode: InodeRef,
    stored_bytes: u64,
    id_table_start: ImageOffset,
    xattr_id_table_start: ImageOffset,
    inode_table_start: ImageOffset,
    directory_table_start: ImageOffset,
    fragment_table_start: ImageOffset,
    lookup_table_start: ImageOffset,
}

impl SuperBlock {
    pub(in squashfs) const SIZE: usize = 96;

    pub(in squashfs) const MAGIC: u32 = 0x7371_7368;

    /// Cap the block log at the largest value the format allows.
    const BLOCK_LOG_MAX: u16 = 20;

    /// Cap the block size at one mebibyte.
    const BLOCK_SIZE_MAX: u32 = 1 << Self::BLOCK_LOG_MAX;

    /// Name the major version this driver reads.
    const VERSION_MAJOR: u16 = 4;

    /// Name the minor version this driver reads.
    const VERSION_MINOR: u16 = 0;

    /// Name the high bit a stored length must leave clear.
    const STORED_BYTES_HIGH_BIT: u64 = 1 << 63;

    // The fields below tile the record in order; the const block after decode asserts it.
    pub(in squashfs) const MAGIC_POS: usize = 0x00;
    const MAGIC_WIDTH: usize = 4;
    pub(in squashfs) const INODES_POS: usize = 0x04;
    const INODES_WIDTH: usize = 4;
    pub(in squashfs) const MKFS_TIME_POS: usize = 0x08;
    const MKFS_TIME_WIDTH: usize = 4;
    pub(in squashfs) const BLOCK_SIZE_POS: usize = 0x0C;
    const BLOCK_SIZE_WIDTH: usize = 4;
    pub(in squashfs) const FRAGMENTS_POS: usize = 0x10;
    const FRAGMENTS_WIDTH: usize = 4;
    pub(in squashfs) const COMPRESSION_POS: usize = 0x14;
    const COMPRESSION_WIDTH: usize = 2;
    pub(in squashfs) const BLOCK_LOG_POS: usize = 0x16;
    const BLOCK_LOG_WIDTH: usize = 2;
    pub(in squashfs) const FLAGS_POS: usize = 0x18;
    const FLAGS_WIDTH: usize = 2;
    pub(in squashfs) const NO_IDS_POS: usize = 0x1A;
    const NO_IDS_WIDTH: usize = 2;
    pub(in squashfs) const MAJOR_POS: usize = 0x1C;
    const MAJOR_WIDTH: usize = 2;
    pub(in squashfs) const MINOR_POS: usize = 0x1E;
    const MINOR_WIDTH: usize = 2;
    pub(in squashfs) const ROOT_INODE_POS: usize = 0x20;
    const ROOT_INODE_WIDTH: usize = InodeRef::SIZE;
    pub(in squashfs) const STORED_BYTES_POS: usize = 0x28;
    const STORED_BYTES_WIDTH: usize = 8;
    pub(in squashfs) const ID_TABLE_START_POS: usize = 0x30;
    const ID_TABLE_START_WIDTH: usize = 8;
    pub(in squashfs) const XATTR_ID_TABLE_START_POS: usize = 0x38;
    const XATTR_ID_TABLE_START_WIDTH: usize = 8;
    pub(in squashfs) const INODE_TABLE_START_POS: usize = 0x40;
    const INODE_TABLE_START_WIDTH: usize = 8;
    pub(in squashfs) const DIRECTORY_TABLE_START_POS: usize = 0x48;
    const DIRECTORY_TABLE_START_WIDTH: usize = 8;
    pub(in squashfs) const FRAGMENT_TABLE_START_POS: usize = 0x50;
    const FRAGMENT_TABLE_START_WIDTH: usize = 8;
    pub(in squashfs) const LOOKUP_TABLE_START_POS: usize = 0x58;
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
        if major != Self::VERSION_MAJOR || minor != Self::VERSION_MINOR {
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
        if stored_bytes & Self::STORED_BYTES_HIGH_BIT != 0 {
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
            inodes: Self::read_u32(bytes, Self::INODES_POS),
            mkfs_time: Self::read_u32(bytes, Self::MKFS_TIME_POS),
            block_size,
            fragments,
            compression: Self::read_u16(bytes, Self::COMPRESSION_POS),
            flags: Self::read_u16(bytes, Self::FLAGS_POS),
            no_ids,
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

    pub(in squashfs) fn inodes(&self) -> u32 {
        self.inodes
    }

    pub(in squashfs) fn block_size(&self) -> usize {
        self.block_size as usize
    }

    pub(in squashfs) fn stored_bytes(&self) -> u64 {
        self.stored_bytes
    }

    pub(in squashfs) fn inode_table_start(&self) -> ImageOffset {
        self.inode_table_start
    }

    pub(in squashfs) fn directory_table_start(&self) -> ImageOffset {
        self.directory_table_start
    }

    pub(in squashfs) fn fragment_table_start(&self) -> ImageOffset {
        self.fragment_table_start
    }

    pub(in squashfs) fn id_table_start(&self) -> ImageOffset {
        self.id_table_start
    }

    pub(in squashfs) fn xattr_id_table_start(&self) -> ImageOffset {
        self.xattr_id_table_start
    }

    pub(in squashfs) fn lookup_table_start(&self) -> ImageOffset {
        self.lookup_table_start
    }

    pub(in squashfs) fn fragments(&self) -> u32 {
        self.fragments
    }

    pub(in squashfs) fn no_ids(&self) -> u16 {
        self.no_ids
    }

    pub(in squashfs) fn compression_id(&self) -> u16 {
        self.compression
    }

    pub(in squashfs) fn root_inode(&self) -> InodeRef {
        self.root_inode
    }
}

// Tiling: the fields start where the previous one ends and fill the record exactly.
const_assert!(SuperBlock::MAGIC_POS == 0);
const_assert!(SuperBlock::MAGIC_POS + SuperBlock::MAGIC_WIDTH == SuperBlock::INODES_POS);
const_assert!(SuperBlock::INODES_POS + SuperBlock::INODES_WIDTH == SuperBlock::MKFS_TIME_POS);
const_assert!(
    SuperBlock::MKFS_TIME_POS + SuperBlock::MKFS_TIME_WIDTH == SuperBlock::BLOCK_SIZE_POS
);
const_assert!(
    SuperBlock::BLOCK_SIZE_POS + SuperBlock::BLOCK_SIZE_WIDTH == SuperBlock::FRAGMENTS_POS
);
const_assert!(
    SuperBlock::FRAGMENTS_POS + SuperBlock::FRAGMENTS_WIDTH == SuperBlock::COMPRESSION_POS
);
const_assert!(
    SuperBlock::COMPRESSION_POS + SuperBlock::COMPRESSION_WIDTH == SuperBlock::BLOCK_LOG_POS
);
const_assert!(SuperBlock::BLOCK_LOG_POS + SuperBlock::BLOCK_LOG_WIDTH == SuperBlock::FLAGS_POS);
const_assert!(SuperBlock::FLAGS_POS + SuperBlock::FLAGS_WIDTH == SuperBlock::NO_IDS_POS);
const_assert!(SuperBlock::NO_IDS_POS + SuperBlock::NO_IDS_WIDTH == SuperBlock::MAJOR_POS);
const_assert!(SuperBlock::MAJOR_POS + SuperBlock::MAJOR_WIDTH == SuperBlock::MINOR_POS);
const_assert!(SuperBlock::MINOR_POS + SuperBlock::MINOR_WIDTH == SuperBlock::ROOT_INODE_POS);
const_assert!(
    SuperBlock::ROOT_INODE_POS + SuperBlock::ROOT_INODE_WIDTH == SuperBlock::STORED_BYTES_POS
);
const_assert!(
    SuperBlock::STORED_BYTES_POS + SuperBlock::STORED_BYTES_WIDTH == SuperBlock::ID_TABLE_START_POS
);
const_assert!(
    SuperBlock::ID_TABLE_START_POS + SuperBlock::ID_TABLE_START_WIDTH
        == SuperBlock::XATTR_ID_TABLE_START_POS
);
const_assert!(
    SuperBlock::XATTR_ID_TABLE_START_POS + SuperBlock::XATTR_ID_TABLE_START_WIDTH
        == SuperBlock::INODE_TABLE_START_POS
);
const_assert!(
    SuperBlock::INODE_TABLE_START_POS + SuperBlock::INODE_TABLE_START_WIDTH
        == SuperBlock::DIRECTORY_TABLE_START_POS
);
const_assert!(
    SuperBlock::DIRECTORY_TABLE_START_POS + SuperBlock::DIRECTORY_TABLE_START_WIDTH
        == SuperBlock::FRAGMENT_TABLE_START_POS
);
const_assert!(
    SuperBlock::FRAGMENT_TABLE_START_POS + SuperBlock::FRAGMENT_TABLE_START_WIDTH
        == SuperBlock::LOOKUP_TABLE_START_POS
);
const_assert!(
    SuperBlock::LOOKUP_TABLE_START_POS + SuperBlock::LOOKUP_TABLE_START_WIDTH == SuperBlock::SIZE
);
