// SPDX-License-Identifier: MPL-2.0

//! The mount's cache of decompressed metadata blocks.
//!
//! An inode record, a directory entry, and every index table are stored in metadata blocks:
//! a 2-byte length word, then a payload that decompresses to at most 8192 bytes.
//! Blocks are addressed by the image position they start at, and their stored lengths differ,
//! so a position cannot be computed from a block number; it has to be read.
//!
//! The image is read-only, so a block's decompressed payload never changes once it is in hand.
//! That is what makes a cache sound here: the cached bytes are the block,
//! not a snapshot that a writer could invalidate.
//!
//! The cache holds no image of its own.
//! A fetch is lent the image of the mount it is asked for and borrows it for that
//! call, so the opened image exists once per mount and lives with the filesystem
//! rather than with the cache.

#![short_vis_path::add(squashfs)]

use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};

use super::{
    super::format::{
        block::{METADATA_BLOCK_SIZE, MetadataBlockHeader},
        superblock::ImageOffset,
    },
    decompress::Decompressor,
    image::Image,
};
use crate::prelude::*;

/// Produced by: MetadataCache::fetch. Users: MetadataReader::read_exact.
pub(super) struct MetadataBlock {
    block_position: ImageOffset,
    decoded_bytes: Vec<u8>,
    /// Hold the image position where the next metadata block starts.
    ///
    /// It is this block's position plus its 2-byte header and its stored length,
    /// because consecutive blocks are stored back to back with no padding.
    next_block_position: ImageOffset,
}

impl MetadataBlock {
    /// Caller: MetadataReader::read_exact. Callee: none.
    pub(super) fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    /// Caller: MetadataReader::read_exact. Callee: none.
    pub(super) fn decoded_bytes(&self) -> &[u8] {
        &self.decoded_bytes
    }

    /// Caller: MetadataReader::read_exact. Callee: none.
    pub(super) fn contains_offset(&self, in_block_offset: usize) -> bool {
        in_block_offset < self.decoded_bytes.len()
    }

    /// Return the image position where the next metadata block starts.
    pub(super) fn next_block_position(&self) -> ImageOffset {
        self.next_block_position
    }
}

/// Owner: fs::Squashfs. Users: MetadataReader, DirCursor, BlockListCursor.
pub(in squashfs) struct MetadataCache {
    blocks: Mutex<BTreeMap<ImageOffset, Arc<MetadataBlock>>>,
}

impl MetadataCache {
    /// Caller: fs::Squashfs::open. Callee: none.
    pub(in squashfs) fn new() -> Self {
        Self {
            blocks: Mutex::new(BTreeMap::new()),
        }
    }

    /// Caller: MetadataReader::read_exact, IdTable::value. Callee: Decompressor::decompress,
    /// MetadataBlockHeader::decode.
    pub(super) fn fetch(
        &self,
        image: &Image,
        block_position: ImageOffset,
        decompressor: &Decompressor,
    ) -> Result<Arc<MetadataBlock>> {
        {
            let blocks = self.blocks.lock();
            if let Some(block) = blocks.get(&block_position) {
                return Ok(Arc::clone(block));
            }
        }

        let mut header_bytes = vec![0u8; MetadataBlockHeader::SIZE];
        image.read_exact_at(block_position, &mut header_bytes)?;
        let header = MetadataBlockHeader::decode(&header_bytes).ok_or_else(|| {
            Error::with_message(Errno::EIO, "the metadata block header is invalid")
        })?;

        // The payload follows the 2-byte header with no padding in between.
        let payload_position = block_position + MetadataBlockHeader::SIZE as u64;
        let mut stored = vec![0u8; header.stored_len()];
        image.read_exact_at(payload_position, &mut stored)?;

        let decoded_bytes = if header.is_uncompressed() {
            stored
        } else {
            let mut decoded = vec![0u8; METADATA_BLOCK_SIZE];
            let len = decompressor.decompress(&stored, &mut decoded)?;
            decoded.truncate(len);
            decoded
        };

        // Both reads above succeeded, so this sum stays within the image's stored bytes.
        let next_block_position = payload_position + header.stored_len() as u64;

        let block = Arc::new(MetadataBlock {
            block_position,
            decoded_bytes,
            next_block_position,
        });
        self.blocks
            .lock()
            .insert(block_position, Arc::clone(&block));

        Ok(block)
    }
}
