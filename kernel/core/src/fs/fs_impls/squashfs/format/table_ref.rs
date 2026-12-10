// SPDX-License-Identifier: MPL-2.0

//! The eight-byte encoding that table-relative references share.
//!
//! The image stores a reference into one of its tables as two fields packed into
//! eight little-endian bytes: a 16-bit offset inside the decompressed metadata block
//! in the low bits, and a 48-bit offset inside the table in the high bits.
//! This module performs that split once, for the records that decode a reference of
//! this shape; resolving the table-relative offset belongs to the reader, which is
//! the only layer that knows the table's image position.

#![short_vis_path::add(squashfs)]

use super::assert_tiles;

/// Splits an eight-byte table-relative reference into its table offset and in-block offset.
#[derive(Clone, Copy, Debug)]
pub(super) struct TableRefEncoding {
    /// Hold the offset inside the reference's table.
    table_offset: u64,
    /// Hold the offset inside the decoded metadata block.
    in_block_offset: u16,
}

impl TableRefEncoding {
    /// Give the encoding its eight bytes.
    pub(super) const SIZE: usize = size_of::<u64>();

    /// Start the in-block offset at the first byte.
    pub(super) const IN_BLOCK_OFFSET_POS: usize = 0;
    /// Give the in-block offset two bytes.
    pub(super) const IN_BLOCK_OFFSET_WIDTH: usize = 2;
    /// Mask the encoding down to its in-block offset.
    pub(super) const IN_BLOCK_OFFSET_MASK: u64 = (1 << (8 * Self::IN_BLOCK_OFFSET_WIDTH)) - 1;
    /// Start the table offset right after the in-block offset.
    pub(super) const TABLE_OFFSET_POS: usize = 2;
    /// Give the table offset its six-byte, 48-bit width.
    pub(super) const TABLE_OFFSET_WIDTH: usize = 6;

    /// Splits the eight bytes into the table offset and the in-block offset.
    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        // The low 16 bits are the in-block offset; the high 48 bits are the table offset.
        let value = u64::from_le_bytes(
            bytes[..Self::SIZE]
                .try_into()
                .expect("the reference width is checked"),
        );
        Some(Self {
            table_offset: value >> (8 * Self::IN_BLOCK_OFFSET_WIDTH),
            in_block_offset: (value & Self::IN_BLOCK_OFFSET_MASK) as u16,
        })
    }

    /// Returns the offset inside the reference's table.
    pub(super) fn table_offset(&self) -> u64 {
        self.table_offset
    }

    /// Returns the offset inside the decoded metadata block.
    pub(super) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }
}

/// Pair a table-relative offset with the offset inside its decoded metadata block.
///
/// This is the shared representation the distinct reference types wrap; a bound on the
/// table-relative offset belongs to the reference that needs one.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct TableRef {
    table_offset: u64,
    in_block_offset: u16,
}

impl TableRef {
    /// Give the pair its eight bytes.
    pub(in squashfs) const SIZE: usize = TableRefEncoding::SIZE;

    /// Decode the pair from exactly its eight image bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let encoding = TableRefEncoding::decode(bytes)?;
        Some(Self {
            table_offset: encoding.table_offset(),
            in_block_offset: encoding.in_block_offset(),
        })
    }

    /// Build the pair from its two parts without checking any bound.
    pub(in squashfs) fn from_parts(table_offset: u64, in_block_offset: u16) -> Self {
        Self {
            table_offset,
            in_block_offset,
        }
    }

    /// Return the offset inside the reference's table.
    pub(in squashfs) fn table_offset(&self) -> u64 {
        self.table_offset
    }

    /// Return the offset inside the decoded metadata block.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }
}

// Tiling: the encoded fields start where the previous one ends and fill the eight bytes.
assert_tiles!(
    TableRefEncoding,
    (
        TableRefEncoding::IN_BLOCK_OFFSET_POS,
        TableRefEncoding::IN_BLOCK_OFFSET_WIDTH
    ),
    (
        TableRefEncoding::TABLE_OFFSET_POS,
        TableRefEncoding::TABLE_OFFSET_WIDTH
    ),
);
