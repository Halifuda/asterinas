// SPDX-License-Identifier: MPL-2.0

//! A regular file's block list and the data blocks it names.
//!
//! A regular file's data is not described by a table of extents;
//! it is described by a list of per-block lengths that follows the inode record.
//! The list holds one 4-byte entry per block,
//! its length follows from the file size and the mount's block size,
//! and it can span more than one metadata block,
//! so the list is read forward from a position rather than indexed.
//!
//! The first data block sits at the record's stated image position;
//! each later block sits right after the previous one.
//! A block whose word is all zero bytes is sparse: it occupies no image bytes and reads
//! as zeros.
//! A zero stored length with the uncompressed bit set is not sparse;
//! it names a stored block of no bytes, which cannot be read.
//!
//! Reading one block is also where the image's two halves meet:
//! the entry says how many bytes to fetch,
//! and the block size says how many bytes are expected back.
//! Only a file's last data block may be expected to decode to less than the block
//! size; every block must decode to exactly its expected length.
//!
//! A reader never takes a block's bytes from the image directly:
//! [`DataBlockDescriptor::load`] takes the mount's hold on the block's decoded bytes from
//! the data cache, which reads and decodes a key once while its entry stays
//! resident.
//! A sparse block has no stored bytes, so it never reaches the cache and its pages
//! are zeroed instead; a zero-length stored block is refused before the cache.

#![short_vis_path::add(squashfs)]

use super::{
    super::format::{block::BlockListEntry, superblock::ImageOffset},
    data_cache::{BlockHold, BlockKey, DataCache},
    decompress::Decompressor,
    image::Image,
    meta_index::{BlockListStart, MetaIndexPosition},
    metadata::MetadataReader,
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

/// Produced by: BlockListCursor::next_block. Users: inode::read_page_async.
pub(in squashfs) struct DataBlockDescriptor {
    data_block_start: ImageOffset,
    stored_len: usize,
    expected_len: usize,
    is_uncompressed: bool,
}

/// Classify a block list entry by how its block reaches the page cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in squashfs) enum DataBlockKind {
    /// Hold a block whose entry is all zero bytes; it reads as zeros and never reaches the cache.
    Sparse,
    /// Hold a block that states stored bytes to fetch.
    Stored,
    /// Hold a block that states no stored bytes with the uncompressed bit set; it is malformed.
    ZeroLength,
}

impl DataBlockDescriptor {
    /// Caller: DataBlockDescriptor::load. Callee: none.
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }

    /// Caller: DataBlockDescriptor::load. Callee: none.
    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    /// Caller: DataBlockDescriptor::load. Callee: none.
    pub(in squashfs) fn expected_len(&self) -> usize {
        self.expected_len
    }

    /// Caller: DataBlockDescriptor::load. Callee: none.
    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }

    /// Classify the block from its stored length and uncompressed flag.
    ///
    /// A zero stored length alone is not sparse: a zero length with the uncompressed
    /// bit set states a stored block of no bytes.
    pub(in squashfs) fn kind(&self) -> DataBlockKind {
        if self.stored_len > 0 {
            DataBlockKind::Stored
        } else if self.is_uncompressed {
            DataBlockKind::ZeroLength
        } else {
            DataBlockKind::Sparse
        }
    }

    /// Caller: inode::read_page_async. Callee: DataCache::fetch.
    pub(in squashfs) fn load<'c>(
        &self,
        cache: &'c DataCache,
        image: &Image,
        decompressor: &Decompressor,
    ) -> Result<BlockHold<'c>> {
        let key = BlockKey::new(self.data_block_start(), self.expected_len());
        cache.fetch(
            image,
            decompressor,
            key,
            self.stored_len(),
            self.is_uncompressed(),
        )
    }
}

/// Produced by: BlockListCursor::new. Users: inode::read_page_async.
pub(in squashfs) struct BlockListCursor<'a> {
    reader: MetadataReader<'a>,
    data_block_position: ImageOffset,
    blocks_left: usize,
    block_size: usize,
    last_expected_len: usize,
}

impl<'a> BlockListCursor<'a> {
    /// Caller: inode::read_page_async. Callee: MetaIndexPosition::block_list_position,
    /// MetadataReader::new.
    pub(in squashfs) fn new(
        image: &'a Image,
        cache: &'a MetadataCache,
        decompressor: &'a Decompressor,
        block_list: &BlockListStart,
        last_expected_len: usize,
        start: Option<MetaIndexPosition>,
    ) -> Self {
        let block_size = image.super_block().block_size();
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
            reader: MetadataReader::new(image, cache, decompressor, block_list_position),
            data_block_position,
            blocks_left,
            block_size,
            last_expected_len,
        }
    }

    /// Caller: inode::read_page_async. Callee: BlockListEntry::decode.
    pub(in squashfs) fn next_block(&mut self) -> Result<Option<DataBlockDescriptor>> {
        // Advance `data_block_position` by the stored length; the last entry uses
        // the record's derived length, every earlier one the block size.
        if self.blocks_left == 0 {
            return Ok(None);
        }

        let mut bytes = vec![0u8; BlockListEntry::SIZE];
        self.reader.read_exact(&mut bytes)?;
        let entry = BlockListEntry::decode(&bytes)
            .ok_or_else(|| Error::with_message(Errno::EIO, "the block list entry is invalid"))?;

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
