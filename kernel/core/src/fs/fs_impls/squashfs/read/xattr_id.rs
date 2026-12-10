// SPDX-License-Identifier: MPL-2.0

//! The xattr id table: where each inode's group of extended attributes begins.
//!
//! An inode names its attributes by an index into this table. A 16-byte header states the
//! xattr data area's position and the entry count, then an array of 8-byte absolute
//! positions names the metadata blocks that hold the `XattrIdEntry::SIZE`-byte id entries,
//! `METADATA_BLOCK_SIZE / XattrIdEntry::SIZE` to a block.
//! A superblock position of `NO_TABLE_START` means no table. Loading checks the header and
//! index against each other and the image's stored length before any entry is read.

#![short_vis_path::add(squashfs)]

use alloc::vec::Vec;

use super::{
    super::format::{
        block::METADATA_BLOCK_SIZE,
        superblock::{ImageOffset, NO_TABLE_START},
        xattr::{XattrIdEntry, XattrIdTableHeader},
    },
    decompress::Decompressor,
    image::Image,
    metadata::{MetadataReader, MetadataRef},
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

const XATTR_INDEX_ENTRY_SIZE: usize = 8;

const XATTR_ID_ENTRIES_PER_BLOCK: usize = METADATA_BLOCK_SIZE / XattrIdEntry::SIZE;

pub(in squashfs) struct XattrIdTable {
    index: Vec<ImageOffset>,
    /// Always `index[0]`: cached at load so `lookup` needs no `expect`, and it
    /// bounds the xattr data area.
    first_block: ImageOffset,
    xattr_table_start: ImageOffset,
    xattr_ids: u32,
}

impl XattrIdTable {
    pub(in squashfs) fn load(image: &Image) -> Result<Option<Self>> {
        let super_block = image.super_block();
        let table_start = super_block.xattr_id_table_start();
        if table_start == NO_TABLE_START {
            return Ok(None);
        }

        let mut header_bytes = vec![0u8; XattrIdTableHeader::SIZE];
        image.read_exact_at(table_start, &mut header_bytes)?;
        let header = XattrIdTableHeader::decode(&header_bytes).ok_or_else(|| {
            Error::with_message(
                Errno::EINVAL,
                "the xattr id table header states no id entry",
            )
        })?;
        let xattr_table_start = header.xattr_table_start();
        let xattr_ids = header.xattr_ids();

        // One index position per block of 16-byte id entries; the multiplication is 64-bit
        // so a large id count cannot wrap before the length is checked.
        let id_entry_size = u64::try_from(XattrIdEntry::SIZE)
            .expect("an id entry's size in bytes fits the image's offset type");
        let metadata_block_size = u64::try_from(METADATA_BLOCK_SIZE)
            .expect("a metadata block's size in bytes fits the image's offset type");
        let id_bytes = u64::from(xattr_ids) * id_entry_size;
        let block_count = usize::try_from(id_bytes.div_ceil(metadata_block_size))
            .expect("one index position per 8192 id bytes fits usize");
        let index_len = block_count * XATTR_INDEX_ENTRY_SIZE;

        let index_start = table_start
            .checked_add(
                u64::try_from(XattrIdTableHeader::SIZE)
                    .expect("the header's size in bytes fits the image's offset type"),
            )
            .expect("the header read leaves the index inside the image");
        let index_len_u64 = u64::try_from(index_len)
            .expect("the index length in bytes fits the image's offset type");
        if index_start.checked_add(index_len_u64) != Some(super_block.stored_bytes()) {
            return_errno_with_message!(
                Errno::EINVAL,
                "the xattr id index does not reach the image's stored length"
            );
        }

        let mut bytes = vec![0u8; index_len];
        image.read_exact_at(index_start, &mut bytes)?;

        let mut index = Vec::with_capacity(block_count);
        for entry in bytes.as_chunks::<XATTR_INDEX_ENTRY_SIZE>().0 {
            index.push(u64::from_le_bytes(*entry));
        }

        let mut previous = None;
        for &position in &index {
            if position >= table_start {
                return_errno_with_message!(
                    Errno::EINVAL,
                    "an xattr id block starts at or after the xattr id table"
                );
            }
            if let Some(previous) = previous
                && (position <= previous || position - previous > metadata_block_size + 2)
            {
                return_errno_with_message!(
                    Errno::EINVAL,
                    "the xattr id block positions are out of order"
                );
            }
            previous = Some(position);
        }
        let first_block = *index
            .first()
            .expect("a table with id entries has at least one index position");
        if let Some(&last) = index.last()
            && table_start - last > metadata_block_size + 2
        {
            return_errno_with_message!(
                Errno::EINVAL,
                "the last xattr id block is too far from the xattr id table"
            );
        }
        if xattr_table_start >= first_block {
            return_errno_with_message!(
                Errno::EINVAL,
                "the xattr data area does not start before the first id block"
            );
        }

        Ok(Some(Self {
            index,
            first_block,
            xattr_table_start,
            xattr_ids,
        }))
    }

    pub(in squashfs) fn lookup(
        &self,
        xattr_index: u32,
        image: &Image,
        cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<XattrGroup> {
        if xattr_index >= self.xattr_ids {
            return_errno_with_message!(
                Errno::EINVAL,
                "the xattr index is past the id table's count"
            );
        }

        let id_index = usize::try_from(xattr_index).expect("an xattr index fits usize");
        let block_position = *self
            .index
            .get(id_index / XATTR_ID_ENTRIES_PER_BLOCK)
            .expect("an xattr index below the count names a loaded block");
        let in_block_offset = (id_index % XATTR_ID_ENTRIES_PER_BLOCK) * XattrIdEntry::SIZE;
        let entry_position = MetadataRef::new(block_position, in_block_offset)
            .expect("an id entry offset is below the decoded block");

        let mut reader = MetadataReader::new(image, cache, decompressor, entry_position);
        let mut entry_bytes = [0u8; XattrIdEntry::SIZE];
        reader.read_exact(&mut entry_bytes)?;
        let entry = XattrIdEntry::decode(&entry_bytes).expect("an id entry is sixteen bytes");

        let entry_list_position =
            MetadataRef::from_xattr_ref(entry.xattr(), self.xattr_table_start).ok_or_else(
                || Error::with_message(Errno::EIO, "the xattr reference does not resolve"),
            )?;
        if entry_list_position.block_position() < self.xattr_table_start
            || entry_list_position.block_position() >= self.first_block
        {
            return_errno_with_message!(
                Errno::EINVAL,
                "the xattr reference does not point into the xattr data area"
            );
        }

        Ok(XattrGroup {
            entry_list_position,
            xattr_table_start: self.xattr_table_start,
            entry_count: entry.entry_count(),
            stored_xattr_len: entry.stored_xattr_len(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct XattrGroup {
    entry_list_position: MetadataRef,
    /// Holds the xattr data area's absolute start, which out-of-line references count from.
    xattr_table_start: ImageOffset,
    entry_count: u32,
    stored_xattr_len: u32,
}

impl XattrGroup {
    pub(in squashfs) fn entry_list_position(&self) -> MetadataRef {
        self.entry_list_position
    }

    /// Returns the xattr data area's absolute start.
    pub(in squashfs) fn xattr_table_start(&self) -> ImageOffset {
        self.xattr_table_start
    }

    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.entry_count
    }

    pub(in squashfs) fn stored_xattr_len(&self) -> u32 {
        self.stored_xattr_len
    }
}
