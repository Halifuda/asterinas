// SPDX-License-Identifier: MPL-2.0

//! The metadata ref and the reads that cross a metadata stream.
//!
//! A [`MetadataRef`] is an image position of a block plus a byte offset inside its
//! decompressed payload. Because blocks differ in stored length, an offset in the stream
//! cannot be turned into a position by arithmetic, so a reader walks block by block.
//! Offsets the image states relative to a table are resolved here against that table's
//! image position; the stream walk itself lives in [`MetadataReader`].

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// An image position: the position of a metadata block plus a byte offset inside that block's
/// decompressed payload.
pub(in squashfs) struct MetadataRef {
    block_position: ImageOffset,
    in_block_offset: usize,
}

impl MetadataRef {
    pub(super) fn new(block_position: ImageOffset, in_block_offset: usize) -> Option<Self> {
        if in_block_offset >= METADATA_BLOCK_SIZE {
            return None;
        }

        Some(Self {
            block_position,
            in_block_offset,
        })
    }

    fn from_relative(
        relative_offset: u64,
        in_block_offset: u16,
        table_start: ImageOffset,
    ) -> Option<Self> {
        let block_position = table_start.checked_add(relative_offset)?;
        Self::new(block_position, usize::from(in_block_offset))
    }

    pub(in squashfs) fn from_inode_ref(
        reference: InodeRef,
        inode_table_start: ImageOffset,
    ) -> Option<Self> {
        Self::from_relative(
            reference.inode_table_offset(),
            reference.in_block_offset(),
            inode_table_start,
        )
    }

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

    pub(super) fn from_xattr_ref(
        reference: XattrRef,
        xattr_table_start: ImageOffset,
    ) -> Option<Self> {
        Self::from_relative(
            reference.xattr_table_offset(),
            reference.in_block_offset(),
            xattr_table_start,
        )
    }

    pub(super) fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    pub(super) fn in_block_offset(&self) -> usize {
        self.in_block_offset
    }
}

/// A reader over a metadata stream: it starts at one ref and keeps the ref it advanced to.
pub(in squashfs) struct MetadataReader<'a> {
    image: &'a Image,
    cache: &'a MetadataCache,
    decompressor: &'a Decompressor,
    position: MetadataRef,
}

impl<'a> MetadataReader<'a> {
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

    pub(super) fn position(&self) -> MetadataRef {
        self.position
    }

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
