// SPDX-License-Identifier: MPL-2.0

//! The id table: the owners and groups an image names.
//!
//! An inode record states an index into this table rather than a numerical owner. An index
//! table of 8-byte entries names, in increasing order, the metadata blocks that hold the
//! 4-byte values; a uid and a gid share one table and one index space. The index is read
//! once at mount and kept; the blocks it points at are read on demand.

#![short_vis_path::add(squashfs)]

use alloc::vec::Vec;

use super::super::{
    super::format::{
        block::{METADATA_BLOCK_SIZE, MetadataBlockHeader},
        superblock::{ImageOffset, NO_TABLE_START},
    },
    context::ReadContext,
    image::Image,
};
use crate::prelude::*;

/// The bytes one id value occupies.
const ID_VALUE_SIZE: usize = 4;

/// The bytes one id index entry occupies.
const ID_INDEX_ENTRY_SIZE: usize = 8;

/// The id table: where the blocks of id values start, and how many values exist.
pub(in squashfs) struct IdTable {
    index: Vec<ImageOffset>,
    count: u16,
}

impl IdTable {
    /// Reads the id table at mount: the index, then the block positions it names.
    pub(in squashfs) fn load(image: &Image) -> Result<Self> {
        let super_block = image.super_block();
        let count = super_block.no_ids();
        let index_bytes = usize::from(count) * ID_VALUE_SIZE;
        // The index holds one 8-byte position per 8192-byte block of id values.
        let index_len = index_bytes.div_ceil(METADATA_BLOCK_SIZE) * ID_INDEX_ENTRY_SIZE;

        let next_table = match super_block.xattr_id_table_start() {
            NO_TABLE_START => super_block.stored_bytes(),
            start => {
                // The id index table is followed by the xattr data area; the xattr id
                // table header at the image's end records where that area begins.
                let mut header = [0u8; 8];
                image.read_exact_at(start, &mut header)?;
                // A table start is a bare position, so the eight bytes are one number
                // rather than a record's fields.
                let xattr_data_start = u64::from_le_bytes(header);
                if xattr_data_start > super_block.stored_bytes() {
                    return_errno_with_message!(
                        Errno::EIO,
                        "the xattr data area starts past the image"
                    );
                }
                xattr_data_start
            }
        };
        if next_table.checked_sub(super_block.id_table_start()) != Some(index_len as u64) {
            return_errno_with_message!(
                Errno::EINVAL,
                "the id index table length does not match the tables it lies between"
            );
        }

        let mut bytes = vec![0u8; index_len];
        image.read_exact_at(super_block.id_table_start(), &mut bytes)?;

        let mut index = Vec::with_capacity(index_len / ID_INDEX_ENTRY_SIZE);
        for entry in bytes.as_chunks::<ID_INDEX_ENTRY_SIZE>().0 {
            index.push(u64::from_le_bytes(*entry));
        }

        let mut previous = None;
        for &position in &index {
            if position >= super_block.id_table_start() {
                return_errno_with_message!(
                    Errno::EINVAL,
                    "an id block starts at or after the id index table"
                );
            }
            // Consecutive id blocks lie at most one stored metadata block apart: a 2-byte
            // header plus a payload of at most `METADATA_BLOCK_SIZE` bytes.
            if let Some(previous) = previous
                && (position <= previous
                    || position - previous
                        > METADATA_BLOCK_SIZE as u64 + MetadataBlockHeader::SIZE as u64)
            {
                return_errno_with_message!(
                    Errno::EINVAL,
                    "the id block positions are out of order"
                );
            }
            previous = Some(position);
        }
        if let Some(&last) = index.last()
            && super_block.id_table_start() - last
                > METADATA_BLOCK_SIZE as u64 + MetadataBlockHeader::SIZE as u64
        {
            return_errno_with_message!(
                Errno::EINVAL,
                "the last id block is too far from the id index table"
            );
        }

        Ok(Self { index, count })
    }

    /// Returns the id value that an inode's id index names.
    pub(in squashfs) fn value(&self, index: u16, context: ReadContext<'_>) -> Result<u32> {
        debug_assert!(
            index < self.count,
            "the record's id index was bounded at read"
        );

        let byte_offset = usize::from(index) * ID_VALUE_SIZE;
        let block_index = byte_offset / METADATA_BLOCK_SIZE;
        let in_block_offset = byte_offset % METADATA_BLOCK_SIZE;
        let block_position = *self
            .index
            .get(block_index)
            .expect("an id index below the count names a loaded block");

        let block = context.metadata_cache().fetch(
            context.image(),
            block_position,
            context.decompressor(),
        )?;
        let value_bytes = block
            .decoded_bytes()
            .get(in_block_offset..in_block_offset + ID_VALUE_SIZE)
            .ok_or_else(|| {
                Error::with_message(Errno::EIO, "the id lies past its metadata block")
            })?;

        Ok(u32::from_le_bytes(
            value_bytes.try_into().expect("an id is four bytes"),
        ))
    }
}
