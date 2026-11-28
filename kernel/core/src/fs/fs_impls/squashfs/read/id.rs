// SPDX-License-Identifier: MPL-2.0

//! The id table: the owners and groups an image names.
//!
//! An inode record does not state a numerical owner; it states an index into the image's id table.
//! The table is two levels deep.
//! An index table of 8-byte entries names, in increasing order,
//! the image positions of the metadata blocks that hold the values;
//! each block then holds 4-byte values back to back.
//! A uid and a gid share one table and one index space,
//! so the same number is stored once however many records cite it.
//!
//! The index table is read once at mount and kept,
//! because every inode record read afterwards depends on it;
//! the blocks it points at are read through the metadata cache on demand.

#![short_vis_path::add(squashfs)]

use alloc::vec::Vec;

use super::{
    super::format::{
        block::METADATA_BLOCK_SIZE,
        superblock::{ImageOffset, NO_TABLE_START},
    },
    decompress::Decompressor,
    image::Image,
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

/// Users: IdTable::value.
const ID_VALUE_SIZE: usize = 4;

/// Users: IdTable::load.
const ID_INDEX_ENTRY_SIZE: usize = 8;

/// Owner: fs::Squashfs. Users: SquashfsInode::owner_impl, group_impl, metadata_impl.
pub(in squashfs) struct IdTable {
    index: Vec<ImageOffset>,
    count: u16,
}

impl IdTable {
    /// Caller: fs::Squashfs::open. Callee: Image::read_exact_at.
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
            if let Some(previous) = previous
                && (position <= previous || position - previous > METADATA_BLOCK_SIZE as u64 + 2)
            {
                return_errno_with_message!(
                    Errno::EINVAL,
                    "the id block positions are out of order"
                );
            }
            previous = Some(position);
        }
        if let Some(&last) = index.last()
            && super_block.id_table_start() - last > METADATA_BLOCK_SIZE as u64 + 2
        {
            return_errno_with_message!(
                Errno::EINVAL,
                "the last id block is too far from the id index table"
            );
        }

        Ok(Self { index, count })
    }

    /// Caller: SquashfsInode::owner_impl, group_impl, metadata_impl.
    /// Callee: MetadataCache::fetch.
    pub(in squashfs) fn value(
        &self,
        index: u16,
        image: &Image,
        cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<u32> {
        if index >= self.count {
            return_errno_with_message!(Errno::EINVAL, "the id index is past the id table's count");
        }

        let byte_offset = usize::from(index) * ID_VALUE_SIZE;
        let block_index = byte_offset / METADATA_BLOCK_SIZE;
        let in_block_offset = byte_offset % METADATA_BLOCK_SIZE;
        let block_position = *self
            .index
            .get(block_index)
            .expect("an id index below the count names a loaded block");

        let block = cache.fetch(image, block_position, decompressor)?;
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
