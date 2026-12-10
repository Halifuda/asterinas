// SPDX-License-Identifier: MPL-2.0

//! Directory headers, directory entries, and directory index entries.
//!
//! A directory is a sequence of runs: a header naming at most 256 entries and the
//! inode each entry's number is counted from, then entries back to back, each a
//! fixed prefix plus a name of its own length, with no padding and no terminator.
//! A header covering more than 256 entries or a name longer than 256 bytes is
//! reported to the reader, which turns it into EIO for a lookup or ends a listing.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;

use crate::prelude::Pod;

pub(in squashfs) const MAX_ENTRIES_PER_HEADER: u32 = 256;

pub(in squashfs) const MAX_NAME_LEN: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirHeader {
    count_minus_one: u32,
    inode_table_offset: u32,
    first_entry_inode_number: u32,
}

impl DirHeader {
    pub(in squashfs) const SIZE: usize = size_of::<DirHeader>();

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.count_minus_one.saturating_add(1)
    }

    pub(in squashfs) fn inode_table_offset(&self) -> u32 {
        self.inode_table_offset
    }

    pub(in squashfs) fn first_entry_inode_number(&self) -> u32 {
        self.first_entry_inode_number
    }
}

const_assert!(size_of::<DirHeader>() == 12);

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirEntryHeader {
    in_block_offset: u16,
    inode_number_delta: i16,
    entry_type: u16,
    name_len_minus_one: u16,
}

impl DirEntryHeader {
    pub(in squashfs) const SIZE: usize = size_of::<DirEntryHeader>();

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    pub(in squashfs) fn name_len(&self) -> usize {
        usize::from(self.name_len_minus_one) + 1
    }

    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }

    pub(in squashfs) fn inode_number_delta(&self) -> i16 {
        self.inode_number_delta
    }

    pub(in squashfs) fn entry_type(&self) -> u16 {
        self.entry_type
    }
}

const_assert!(size_of::<DirEntryHeader>() == 8);

/// Hold the fixed part of one directory index entry.
///
/// The twelve bytes state the entry's byte offset in the directory data, the
/// table-relative position of the metadata block it points at, and the name
/// length minus one. The name's bytes follow the header with no padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirIndexEntryHeader {
    /// Hold the byte offset in the directory data that this index names.
    index: u32,
    /// Hold the table-relative position of the metadata block it points at.
    start_block: u32,
    /// Hold the name's length minus one.
    name_len_minus_one: u32,
}

impl DirIndexEntryHeader {
    /// Give the header its twelve bytes.
    pub(in squashfs) const SIZE: usize = size_of::<DirIndexEntryHeader>();

    /// Decodes the header from exactly `SIZE` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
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
