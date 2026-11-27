// SPDX-License-Identifier: MPL-2.0

//! The fragment table a mount reads once, and the fragment blocks it names.
//!
//! A regular file whose size is not a multiple of the block size keeps its last,
//! partial block at the end of a fragment block instead of in the data area,
//! and several files' tails may share one fragment block.
//! The fragment table maps the index an inode states to the fragment block itself:
//! an array of 8-byte absolute image positions names the metadata blocks that hold
//! the 16-byte entries, and each entry states the block's position, stored length,
//! and compression flag.
//!
//! The index is read whole at mount, because every fragment lookup depends on it;
//! an image that states no fragments yields an empty table and is not read at all.
//! The entries are read on demand through the metadata cache.
//! A fragment block is then fetched through the data cache under the mount's block
//! size rather than its stored length, because a fragment block decodes to at most
//! one block and may decode to less.

#![expect(unused_variables, reason = "every body here is still `todo!()`")]
#![short_vis_path::add(squashfs)]

use alloc::vec::Vec;

use super::{
    super::format::{
        block::METADATA_BLOCK_SIZE,
        fragment::{FragmentEntry, FragmentIndexEntry},
        superblock::ImageOffset,
    },
    data_cache::{BlockHold, DataCache},
    decompress::Decompressor,
    image::Image,
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

/// State how many bytes one fragment index entry occupies on the image.
const FRAGMENT_INDEX_ENTRY_SIZE: usize = FragmentIndexEntry::SIZE;

/// State how many fragment entries one metadata block holds.
const FRAGMENT_ENTRIES_PER_BLOCK: usize = METADATA_BLOCK_SIZE / FragmentEntry::SIZE;

/// Hold the fragment index a mount reads once and the fragment count it covers.
///
/// The index names the metadata blocks that hold the fragment entries;
/// the count bounds the fragment indexes an inode may state.
pub(in squashfs) struct FragmentTable {
    /// Hold the absolute image position of each fragment metadata block.
    index: Vec<ImageOffset>,
    /// Hold the number of fragment entries the image states.
    count: u32,
}

impl FragmentTable {
    /// Read the fragment index at mount.
    ///
    /// An image that states no fragments yields an empty table and reads nothing.
    pub(in squashfs) fn load(image: &Image) -> Result<Self> {
        todo!()
    }

    /// Return the number of fragment entries the image states.
    pub(in squashfs) fn count(&self) -> u32 {
        todo!()
    }

    /// Find the fragment block that one fragment index names.
    ///
    /// The entry is read from the metadata block the index names,
    /// and its stored length and compression flag travel with the result.
    pub(in squashfs) fn lookup(
        &self,
        fragment_index: u32,
        image: &Image,
        cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<FragmentBlock> {
        todo!()
    }
}

/// Describe the fragment block that one fragment entry names.
///
/// The position is absolute in the image, and the stored length is not the decoded
/// one: a fragment block decodes to at most the mount's block size.
pub(in squashfs) struct FragmentBlock {
    /// Hold the absolute image position of the fragment block.
    block_position: ImageOffset,
    /// Hold the number of bytes the fragment block occupies on the image.
    stored_len: usize,
    /// Say whether the stored bytes of the fragment block are uncompressed.
    is_uncompressed: bool,
}

impl FragmentBlock {
    /// Load the block's decoded bytes into the mount's data cache.
    ///
    /// The whole fragment block is decompressed (or copied whole) and cached, and the
    /// caller slices it at `fragment_in_block_offset` plus the page's offset.
    /// The cache key's expected length is the mount's block size, so a block that
    /// decodes to less still fills; the caller checks the slice it reads against
    /// the decoded length.
    pub(in squashfs) fn load<'c>(
        &self,
        cache: &'c DataCache,
        image: &Image,
        decompressor: &Decompressor,
    ) -> Result<BlockHold<'c>> {
        todo!()
    }
}
