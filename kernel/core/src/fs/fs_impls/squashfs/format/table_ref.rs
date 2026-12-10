// SPDX-License-Identifier: MPL-2.0

//! The eight-byte reference that table-relative records share.
//!
//! The image stores a reference into one of its tables as two fields packed into
//! eight little-endian bytes: a 16-bit offset inside the decompressed metadata block
//! in the low bits, and a 48-bit offset inside the table in the high bits.
//! This module performs that split once, for the records that decode a reference of
//! this shape; resolving the table-relative offset belongs to the reader, which is
//! the only layer that knows the table's image position.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;

use crate::prelude::Pod;

/// An eight-byte reference: a 48-bit table offset in the high six bytes, a 16-bit
/// in-block offset in the low two.
///
/// The bytes are the format's own, so `size_of::<TableRef>()` is the record's width
/// and the type can be read straight out of the image. The packed word is the table
/// offset shifted above the in-block offset; the split point is derived from
/// `size_of::<u16>()`, not written down.
///
/// # Invariants
///
/// A value returned by [`TableRef::decode`] or built by [`TableRef::from_parts`] holds
/// a table offset that fits the 48 bits the image gives it. A value built by
/// `Pod::from_bytes` does not.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct TableRef {
    packed: u64,
}

const_assert!(size_of::<TableRef>() == 8);

impl TableRef {
    /// Give the reference its eight bytes.
    pub(in squashfs) const SIZE: usize = size_of::<Self>();

    /// The bits the packed word gives the in-block offset; the rest is the table offset.
    const IN_BLOCK_OFFSET_BITS: u32 = u16::BITS;

    /// Read the pair from exactly its eight image bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != size_of::<Self>() {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Build the pair from its two parts.
    ///
    /// Returns `None` when the table offset does not fit the 48 bits the format
    /// gives it, so a caller cannot silently truncate an image position.
    pub(in squashfs) fn from_parts(table_offset: u64, in_block_offset: u16) -> Option<Self> {
        if table_offset >> (u64::BITS - Self::IN_BLOCK_OFFSET_BITS) != 0 {
            return None;
        }
        Some(Self {
            packed: (table_offset << Self::IN_BLOCK_OFFSET_BITS) | u64::from(in_block_offset),
        })
    }

    /// Return the offset inside the reference's table.
    pub(in squashfs) fn table_offset(&self) -> u64 {
        self.packed >> Self::IN_BLOCK_OFFSET_BITS
    }

    /// Return the offset inside the decoded metadata block.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.packed as u16
    }
}
