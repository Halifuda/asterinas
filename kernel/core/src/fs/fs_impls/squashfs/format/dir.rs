// SPDX-License-Identifier: MPL-2.0

//! Directory headers and directory entries.
//!
//! A directory's content is a sequence of runs.
//! Each run opens with a header that names at most 256 entries,
//! the inode each entry's number is counted from,
//! and the inode table offset of the block that holds that first inode.
//! The entries follow the header back to back,
//! each a fixed prefix plus a name of its own length, with no padding and no terminator.
//!
//! The two bounds that a malformed image can break,
//! a header covering more than 256 entries and a name longer than 256 bytes,
//! are reported to the reader rather than rejected here:
//! readdir ends the listing quietly while lookup fails,
//! so the decision needs a caller that knows which of the two it is serving.

#![short_vis_path::add(squashfs)]

use crate::prelude::Pod;

/// Users: read::dir::DirCursor::next_entry.
pub(in squashfs) const MAX_ENTRIES_PER_HEADER: u32 = 256;

/// Users: read::dir::DirCursor::next_entry.
pub(in squashfs) const MAX_NAME_LEN: usize = 256;

/// Produced by: DirHeader::decode. Users: read::dir::DirCursor::new, next_entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirHeader {
    /// Owner: DirHeader. Users: entry_count.
    count_minus_one: u32,
    /// Owner: DirHeader. Users: inode_table_offset.
    inode_table_offset: u32,
    /// Owner: DirHeader. Users: first_entry_inode_number.
    first_entry_inode_number: u32,
}

impl DirHeader {
    /// Users: read::dir::DirCursor::new.
    pub(in squashfs) const SIZE: usize = 12;

    /// Caller: read::dir::DirCursor::new, next_entry. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.count_minus_one.saturating_add(1)
    }

    /// Caller: read::dir::DirCursor::new, next_entry. Callee: none.
    pub(in squashfs) fn inode_table_offset(&self) -> u32 {
        self.inode_table_offset
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn first_entry_inode_number(&self) -> u32 {
        self.first_entry_inode_number
    }
}

const _: () = assert!(size_of::<DirHeader>() == DirHeader::SIZE);

/// Produced by: DirEntryHeader::decode. Users: read::dir::DirCursor::next_entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirEntryHeader {
    /// Owner: DirEntryHeader. Users: in_block_offset.
    in_block_offset: u16,
    /// Owner: DirEntryHeader. Users: inode_number_delta.
    inode_number_delta: i16,
    /// Owner: DirEntryHeader. Users: entry_type.
    entry_type: u16,
    /// Owner: DirEntryHeader. Users: name_len.
    name_len_minus_one: u16,
}

impl DirEntryHeader {
    /// Users: read::dir::DirCursor::next_entry.
    pub(in squashfs) const SIZE: usize = 8;

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn name_len(&self) -> usize {
        usize::from(self.name_len_minus_one) + 1
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn inode_number_delta(&self) -> i16 {
        self.inode_number_delta
    }

    /// Caller: read::dir::DirCursor::next_entry. Callee: none.
    pub(in squashfs) fn entry_type(&self) -> u16 {
        self.entry_type
    }
}

const _: () = assert!(size_of::<DirEntryHeader>() == DirEntryHeader::SIZE);
