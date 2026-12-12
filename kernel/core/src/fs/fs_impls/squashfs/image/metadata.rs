// SPDX-License-Identifier: MPL-2.0

//! The reads that cross a metadata stream.
//!
//! A reader starts at one [`MetadataRef`] and keeps the ref it advanced to; a block that
//! runs out continues at the next stored block, with no padding in between.

#![short_vis_path::add(squashfs)]

use super::{super::format::metadata_ref::MetadataRef, context::ReadContext};
use crate::prelude::*;

/// A reader over a metadata stream: it starts at one ref and keeps the ref it advanced to.
pub(in squashfs) struct MetadataReader<'a> {
    context: ReadContext<'a>,
    position: MetadataRef,
}

impl<'a> MetadataReader<'a> {
    pub(in squashfs) fn new(context: ReadContext<'a>, position: MetadataRef) -> Self {
        Self { context, position }
    }

    pub(super) fn position(&self) -> MetadataRef {
        self.position
    }

    pub(super) fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        // A block that runs out continues at the next stored block; there is no padding.
        let mut remaining = out;
        while !remaining.is_empty() {
            let block = self.context.metadata_cache().fetch(
                self.context.image(),
                self.position.block_position(),
                self.context.decompressor(),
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
