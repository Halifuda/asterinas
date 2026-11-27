// SPDX-License-Identifier: MPL-2.0

//! The metadata ref and the reads that cross a metadata stream.
//!
//! The inode table, the directory table, and the index tables are separate streams,
//! each a chain of metadata blocks laid end to end.
//! A [`MetadataRef`] is the pair the format uses everywhere:
//! the image position of a block plus a byte offset inside its decompressed payload.
//! Because blocks differ in stored length,
//! a byte offset in the stream cannot be turned into a position by arithmetic;
//! a reader walks block by block, and this module owns that walk.
//!
//! Every offset the image states relative to a table is resolved here,
//! against that table's image position: the 32-bit ones through
//! [`MetadataRef::from_table_offset`], the 48-bit inode reference through
//! [`MetadataRef::from_inode_ref`].
//! The 48-bit xattr reference resolves the same way through
//! [`MetadataRef::from_xattr_ref`], against the xattr data area's position.
//! All three add the table's position once and leave the block-offset bound to
//! [`MetadataRef::new`].

#![short_vis_path::add(squashfs)]

use super::{
    super::format::{
        block::METADATA_BLOCK_SIZE, inode::InodeRef, superblock::ImageOffset, xattr::XattrRef,
    },
    decompress::Decompressor,
    image::Image,
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

/// Produced by: MetadataRef::new, from_inode_ref, from_table_offset, from_xattr_ref.
/// Users: MetadataReader, BlockListStart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in squashfs) struct MetadataRef {
    block_position: ImageOffset,
    in_block_offset: usize,
}

impl MetadataRef {
    /// Caller: MetadataRef::from_relative, XattrIdTable::lookup. Callee: none.
    pub(super) fn new(block_position: ImageOffset, in_block_offset: usize) -> Option<Self> {
        if in_block_offset >= METADATA_BLOCK_SIZE {
            return None;
        }

        Some(Self {
            block_position,
            in_block_offset,
        })
    }

    /// Caller: MetadataRef::from_inode_ref, from_table_offset, from_xattr_ref.
    /// Callee: MetadataRef::new.
    fn from_relative(
        relative_offset: u64,
        in_block_offset: u16,
        table_start: ImageOffset,
    ) -> Option<Self> {
        let block_position = table_start.checked_add(relative_offset)?;
        Self::new(block_position, usize::from(in_block_offset))
    }

    /// Caller: fs::Squashfs::open, SquashfsInode::lookup_impl.
    /// Callee: MetadataRef::from_relative.
    pub(in squashfs) fn from_inode_ref(
        reference: &InodeRef,
        inode_table_start: ImageOffset,
    ) -> Option<Self> {
        Self::from_relative(
            reference.inode_table_offset(),
            reference.in_block_offset(),
            inode_table_start,
        )
    }

    /// Caller: DirCursor::new, MetaEntry::position. Callee: MetadataRef::from_relative.
    pub(super) fn from_table_offset(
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

    /// Caller: XattrIdTable::lookup. Callee: MetadataRef::from_relative.
    pub(super) fn from_xattr_ref(
        reference: &XattrRef,
        xattr_table_start: ImageOffset,
    ) -> Option<Self> {
        Self::from_relative(
            reference.xattr_table_offset(),
            reference.in_block_offset(),
            xattr_table_start,
        )
    }

    /// Caller: MetadataReader::read_exact, MetaEntry::record. Callee: none.
    pub(super) fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    /// Caller: MetadataReader::read_exact, MetaEntry::record. Callee: none.
    pub(super) fn in_block_offset(&self) -> usize {
        self.in_block_offset
    }
}

/// Produced by: MetadataReader::new. Users: InodeRecord::read, DirCursor, BlockListCursor.
pub(in squashfs) struct MetadataReader<'a> {
    image: &'a Image,
    cache: &'a MetadataCache,
    decompressor: &'a Decompressor,
    position: MetadataRef,
}

impl<'a> MetadataReader<'a> {
    /// Caller: InodeRecord::read, DirCursor::new, BlockListCursor::new. Callee: none.
    pub(in squashfs) fn new(
        image: &'a Image,
        cache: &'a MetadataCache,
        decompressor: &'a Decompressor,
        position: MetadataRef,
    ) -> Self {
        Self {
            image,
            cache,
            decompressor,
            position,
        }
    }

    /// Caller: DirCursor::position, BlockListCursor::new. Callee: none.
    pub(super) fn position(&self) -> MetadataRef {
        self.position
    }

    /// Caller: InodeRecord::read, DirCursor::next_entry, MetaIndexClaim::fill.
    /// Callee: MetadataCache::fetch.
    pub(super) fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        // A block that runs out continues at the next stored block; there is no padding.
        let mut remaining = out;
        while !remaining.is_empty() {
            let block = self.cache.fetch(
                self.image,
                self.position.block_position(),
                self.decompressor,
            )?;
            let offset = self.position.in_block_offset();
            if !block.contains_offset(offset) {
                return_errno_with_message!(Errno::EIO, "the metadata offset is past its block");
            }

            let decoded = block.decoded_bytes();
            let take = (decoded.len() - offset).min(remaining.len());
            let (head, tail) = remaining.split_at_mut(take);
            head.copy_from_slice(&decoded[offset..offset + take]);
            remaining = tail;

            self.position = if offset + take == decoded.len() {
                MetadataRef::new(block.next_block_position(), 0)
                    .expect("a metadata block starts at offset zero")
            } else {
                MetadataRef::new(block.block_position(), offset + take)
                    .expect("an offset below the decoded length is below 8192")
            };
        }

        Ok(())
    }
}
