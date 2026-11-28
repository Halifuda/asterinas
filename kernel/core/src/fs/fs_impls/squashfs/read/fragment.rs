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
        let super_block = image.super_block();
        let count = super_block.fragments();
        if count == 0 {
            return Ok(Self {
                index: Vec::new(),
                count: 0,
            });
        }

        // The index holds one 8-byte position per metadata block of fragment entries.
        let fragment_entry_bytes = u64::from(count) * FragmentEntry::SIZE as u64;
        let index_entries = fragment_entry_bytes.div_ceil(METADATA_BLOCK_SIZE as u64);
        let index_len = index_entries * FRAGMENT_INDEX_ENTRY_SIZE as u64;

        // A missing lookup or xattr table states `NO_TABLE_START`, past every position.
        let next_table = super_block
            .stored_bytes()
            .min(super_block.lookup_table_start())
            .min(super_block.id_table_start())
            .min(super_block.xattr_id_table_start());

        let fragment_table_start = super_block.fragment_table_start();
        let index_end = fragment_table_start.checked_add(index_len).ok_or_else(|| {
            Error::with_message(
                Errno::EINVAL,
                "the fragment index table end overflows the image",
            )
        })?;
        if index_end > next_table {
            return_errno_with_message!(
                Errno::EINVAL,
                "the fragment index table does not fit before the next table"
            );
        }

        let index_len = usize::try_from(index_len).map_err(|_| {
            Error::with_message(
                Errno::EINVAL,
                "the fragment index table does not fit in memory",
            )
        })?;
        let mut bytes = vec![0u8; index_len];
        image.read_exact_at(fragment_table_start, &mut bytes)?;

        let mut index = Vec::with_capacity(index_len / FRAGMENT_INDEX_ENTRY_SIZE);
        for entry_bytes in bytes.as_chunks::<FRAGMENT_INDEX_ENTRY_SIZE>().0 {
            let entry = FragmentIndexEntry::decode(entry_bytes)
                .expect("a fragment index entry is eight bytes");
            index.push(entry.block_position());
        }

        if let Some(&first) = index.first()
            && first >= fragment_table_start
        {
            return_errno_with_message!(
                Errno::EINVAL,
                "the first fragment block starts at or after the fragment index table"
            );
        }

        Ok(Self { index, count })
    }

    /// Return the number of fragment entries the image states.
    pub(in squashfs) fn count(&self) -> u32 {
        self.count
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
    ) -> Result<FragmentBlockDescriptor> {
        if fragment_index >= self.count {
            return_errno_with_message!(
                Errno::EIO,
                "the fragment index is past the fragment table's count"
            );
        }

        let entry_index = fragment_index as usize;
        let block_index = entry_index / FRAGMENT_ENTRIES_PER_BLOCK;
        let in_block_offset = (entry_index % FRAGMENT_ENTRIES_PER_BLOCK) * FragmentEntry::SIZE;
        let block_position = *self
            .index
            .get(block_index)
            .expect("every fragment index below the count names a loaded block");

        let block = cache.fetch(image, block_position, decompressor)?;
        let entry_bytes = block
            .decoded_bytes()
            .get(in_block_offset..in_block_offset + FragmentEntry::SIZE)
            .ok_or_else(|| {
                Error::with_message(
                    Errno::EIO,
                    "the fragment entry lies past its metadata block",
                )
            })?;
        let entry = FragmentEntry::decode(entry_bytes)
            .ok_or_else(|| Error::with_message(Errno::EIO, "the fragment entry is invalid"))?;

        Ok(FragmentBlockDescriptor {
            block_position: entry.block_start(),
            stored_len: entry.stored_len(),
            is_uncompressed: entry.is_uncompressed(),
        })
    }
}

/// Describe the fragment block that one fragment entry names.
///
/// The position is absolute in the image, and the stored length is not the decoded
/// one: a fragment block decodes to at most the mount's block size.
pub(in squashfs) struct FragmentBlockDescriptor {
    /// Hold the absolute image position of the fragment block.
    block_position: ImageOffset,
    /// Hold the number of bytes the fragment block occupies on the image.
    stored_len: usize,
    /// Say whether the stored bytes of the fragment block are uncompressed.
    is_uncompressed: bool,
}

impl FragmentBlockDescriptor {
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
        cache.fetch_fragment(
            image,
            decompressor,
            self.block_position,
            self.stored_len,
            self.is_uncompressed,
        )
    }
}
