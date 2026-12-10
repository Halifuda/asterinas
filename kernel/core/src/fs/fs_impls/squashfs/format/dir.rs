// SPDX-License-Identifier: MPL-2.0

//! Directory headers, directory entries, and directory index entries.
//!
//! A directory is a sequence of runs: a header naming at most
//! [`MAX_ENTRIES_PER_HEADER`] entries and the inode each entry's number is counted
//! from, then entries back to back, each a fixed prefix plus a name of its own
//! length, with no padding and no terminator. A header above that entry count or a
//! name above [`MAX_NAME_LEN`] is reported to the reader, which turns it into EIO
//! for a lookup or ends a listing.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;

use crate::prelude::Pod;

/// The largest number of entries one directory header may name.
pub(in squashfs) const MAX_ENTRIES_PER_HEADER: u32 = 256;

/// The longest name a directory entry may carry.
pub(in squashfs) const MAX_NAME_LEN: usize = 256;

/// The header that opens one run of directory entries.
///
/// The entry count is stored minus one, so a header always names at least one
/// entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirHeader {
    /// The entry count minus one.
    count_minus_one: u32,
    /// The table-relative position of the metadata block holding the entries' inodes.
    inode_table_offset: u32,
    /// The inode number the first entry's delta is counted from.
    first_entry_inode_number: u32,
}

impl DirHeader {
    /// Decodes the header from exactly `size_of::<Self>()` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != size_of::<Self>() {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the entry count.
    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.count_minus_one.saturating_add(1)
    }

    /// Returns the table-relative position of the entries' inode metadata block.
    pub(in squashfs) fn inode_table_offset(&self) -> u32 {
        self.inode_table_offset
    }

    /// Returns the inode number the first entry's delta is counted from.
    pub(in squashfs) fn first_entry_inode_number(&self) -> u32 {
        self.first_entry_inode_number
    }
}

const_assert!(size_of::<DirHeader>() == 12);

/// The fixed prefix of one directory entry, which the entry's name follows.
///
/// The name length is stored minus one, and the inode number is a signed delta from
/// the previous entry's number, the first entry counting from the header's
/// `first_entry_inode_number`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirEntryHeader {
    /// The inode's offset inside its metadata block.
    in_block_offset: u16,
    /// The inode number's delta from the previous entry's number.
    inode_number_delta: i16,
    /// The entry's file type.
    entry_type: u16,
    /// The name's byte count minus one.
    name_len_minus_one: u16,
}

impl DirEntryHeader {
    /// Decodes the header from exactly `size_of::<Self>()` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != size_of::<Self>() {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the name's byte count.
    pub(in squashfs) fn name_len(&self) -> usize {
        usize::from(self.name_len_minus_one) + 1
    }

    /// Returns the inode's offset inside its metadata block.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }

    /// Returns the inode number's delta from the previous entry's number.
    pub(in squashfs) fn inode_number_delta(&self) -> i16 {
        self.inode_number_delta
    }

    /// Returns the entry's file type.
    pub(in squashfs) fn entry_type(&self) -> u16 {
        self.entry_type
    }
}

const_assert!(size_of::<DirEntryHeader>() == 8);

/// The fixed part of one directory index entry.
///
/// The name's bytes follow the header with no padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirIndexEntryHeader {
    /// The byte offset in the directory data that this index names.
    index: u32,
    /// The table-relative position of the metadata block it points at.
    start_block: u32,
    /// The name's length minus one.
    name_len_minus_one: u32,
}

impl DirIndexEntryHeader {
    /// Decodes the header from exactly `size_of::<Self>()` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != size_of::<Self>() {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Returns the byte offset in the directory data that this index names.
    pub(in squashfs) fn index(&self) -> u32 {
        self.index
    }

    /// Returns the table-relative position of the metadata block it points at.
    pub(in squashfs) fn start_block(&self) -> u32 {
        self.start_block
    }

    /// Returns the name's length, which the record stores minus one.
    pub(in squashfs) fn name_len(&self) -> usize {
        self.name_len_minus_one as usize + 1
    }
}

const_assert!(size_of::<DirIndexEntryHeader>() == 12);
