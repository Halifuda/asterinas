// SPDX-License-Identifier: MPL-2.0

//! The position of a byte inside a metadata stream.
//!
//! A [`MetadataRef`] is an image position of a block plus a byte offset inside its
//! decompressed payload.
//! Because blocks differ in stored length, an offset in the stream
//! cannot be turned into a position by arithmetic, so a reader walks block by block.
//! Offsets the image states relative to a table are resolved here against that table's
//! image position.

#![short_vis_path::add(squashfs)]

use super::{block::METADATA_BLOCK_SIZE, superblock::ImageOffset};

/// An image position: the position of a metadata block plus a byte offset inside that block's
/// decompressed payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in squashfs) struct MetadataRef {
    block_position: ImageOffset,
    in_block_offset: usize,
}

impl MetadataRef {
    /// Builds the position from its two parts, rejecting an offset past a metadata block.
    pub(in squashfs) fn new(block_position: ImageOffset, in_block_offset: usize) -> Option<Self> {
        if in_block_offset >= METADATA_BLOCK_SIZE {
            return None;
        }

        Some(Self {
            block_position,
            in_block_offset,
        })
    }

    /// Resolves a 32-bit table-relative offset against the table's image position.
    pub(in squashfs) fn from_table_offset(
        table_relative_offset: u32,
        in_block_offset: u16,
        table_start: ImageOffset,
    ) -> Option<Self> {
        Self::from_relative(
            u64::from(table_relative_offset),
            in_block_offset,
            table_start,
        )
    }

    /// Returns the image position of the metadata block.
    pub(in squashfs) fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    /// Returns the byte offset inside the block's decompressed payload.
    pub(in squashfs) fn in_block_offset(&self) -> usize {
        self.in_block_offset
    }

    /// Resolves a table-relative offset against the table's image position.
    pub(super) fn from_relative(
        relative_offset: u64,
        in_block_offset: u16,
        table_start: ImageOffset,
    ) -> Option<Self> {
        let block_position = table_start.checked_add(relative_offset)?;
        Self::new(block_position, usize::from(in_block_offset))
    }
}
