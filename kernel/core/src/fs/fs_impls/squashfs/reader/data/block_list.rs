// SPDX-License-Identifier: MPL-2.0

//! A regular file's block list and the data blocks it refers to.
//!
//! The list holds one 4-byte length per block, following the inode record and possibly
//! spanning metadata blocks. The first data block sits at the record's stated position and
//! each later one right after the previous; an all-zero entry is sparse, and a zero length
//! with the uncompressed bit set is malformed (see [`DataBlockKind::ZeroLength`]).
//! Blocks are read through [`DataBlockDescriptor::load`], never from the image directly.

#![short_vis_path::add(squashfs)]

use super::{
    super::{
        super::format::{block::BlockListEntry, superblock::ImageOffset},
        context::ReadContext,
        metadata::MetadataReader,
    },
    data_cache::{BlockHold, BlockKey},
    meta_index::{BlockListStart, MetaIndexPosition},
};
use crate::prelude::*;

/// One data block: where its bytes start and how many bytes a read expects.
pub(in squashfs) struct DataBlockDescriptor {
    data_block_start: ImageOffset,
    stored_len: usize,
    expected_len: usize,
    is_uncompressed: bool,
}

/// How one block list entry's block reaches the page cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in squashfs) enum DataBlockKind {
    /// An all-zero entry: it reads as zeros and never reaches the cache.
    Sparse,
    /// A block that states stored bytes to fetch.
    Stored,
    /// A zero stored length with the uncompressed bit set: neither a stored block (it has
    /// no bytes) nor the all-zero sparse entry, so the block list is malformed.
    ZeroLength,
}

impl DataBlockDescriptor {
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }

    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    pub(in squashfs) fn expected_len(&self) -> usize {
        self.expected_len
    }

    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }

    /// Returns the kind the block's stored length and uncompressed flag indicate.
    ///
    /// A zero stored length is sparse only when the uncompressed bit is clear.
    pub(in squashfs) fn kind(&self) -> DataBlockKind {
        if self.stored_len > 0 {
            DataBlockKind::Stored
        } else if self.is_uncompressed {
            DataBlockKind::ZeroLength
        } else {
            DataBlockKind::Sparse
        }
    }

    pub(in squashfs) fn load<'c>(&self, context: ReadContext<'c>) -> Result<BlockHold<'c>> {
        let key = BlockKey::new(self.data_block_start(), self.expected_len());
        context.data_cache().fetch(
            context.image(),
            context.decompressor(),
            key,
            self.stored_len(),
            self.is_uncompressed(),
        )
    }
}

/// A cursor over one file's block list, one entry per block.
pub(in squashfs) struct BlockListCursor<'a> {
    reader: MetadataReader<'a>,
    data_block_position: ImageOffset,
    blocks_left: usize,
    block_size: usize,
    last_expected_len: usize,
}

impl<'a> BlockListCursor<'a> {
    pub(in squashfs) fn new(
        context: ReadContext<'a>,
        block_list: &BlockListStart,
        last_expected_len: usize,
        start: Option<MetaIndexPosition>,
    ) -> Self {
        let block_size = context.image().super_block().block_size();
        let block_count = block_list.block_count();
        let (blocks_left, block_list_position, data_block_position) = match start {
            Some(position) => {
                debug_assert!(position.data_block_index() <= block_count);
                (
                    block_count - position.data_block_index(),
                    position.block_list_position(),
                    position.data_block_start(),
                )
            }
            None => (
                block_count,
                block_list.block_list_position(),
                block_list.data_block_start(),
            ),
        };

        Self {
            reader: MetadataReader::new(context, block_list_position),
            data_block_position,
            blocks_left,
            block_size,
            last_expected_len,
        }
    }

    pub(in squashfs) fn next_block(&mut self) -> Result<Option<DataBlockDescriptor>> {
        if self.blocks_left == 0 {
            return Ok(None);
        }

        let mut bytes = vec![0u8; BlockListEntry::SIZE];
        self.reader.read_exact(&mut bytes)?;
        let entry = BlockListEntry::decode(&bytes)
            .ok_or_else(|| Error::with_message(Errno::EIO, "the block list entry is invalid"))?;

        // The last entry carries the file's tail; every earlier one is a whole block.
        let expected_len = if self.blocks_left == 1 {
            self.last_expected_len
        } else {
            self.block_size
        };
        let stored_len = entry.stored_len();
        if stored_len > self.block_size {
            return_errno_with_message!(
                Errno::EIO,
                "the block list entry states more bytes than a block holds"
            );
        }

        let data_block_start = self.data_block_position;
        // A zero-length entry states no image bytes, so the next block keeps this position.
        self.data_block_position = self
            .data_block_position
            .checked_add(stored_len as u64)
            .ok_or_else(|| {
                Error::with_message(Errno::EIO, "the data block position overflows the image")
            })?;
        self.blocks_left -= 1;

        Ok(Some(DataBlockDescriptor {
            data_block_start,
            stored_len,
            expected_len,
            is_uncompressed: entry.is_uncompressed(),
        }))
    }
}
