// SPDX-License-Identifier: MPL-2.0

//! The xattr id table: where each inode's group of extended attributes begins.
//!
//! An inode names its extended attributes by an index into this table,
//! not by a position in the image.
//! The table is two levels deep.
//! A 16-byte header at the table's image position states the xattr data area's
//! position and the number of id entries;
//! then an array of 8-byte absolute image positions names the metadata blocks that
//! hold the id entries back to back, up to 512 to a block and never across a block
//! boundary.
//! The array occupies exactly the image bytes between the header and the image's
//! stored length, and the blocks it names end before the table's own position.
//! A superblock position of `NO_TABLE_START` means the image has no such table,
//! so a mount keeps none and every inode's xattr index is ignored.
//!
//! One id entry is 16 bytes: an xattr reference, the number of attribute entries in
//! its group, and the group's stored byte count.
//! The reference counts from the xattr data area's position,
//! and this module never adds that position to it:
//! the reader turns it into a `MetadataRef` through `MetadataRef::from_xattr_ref`,
//! and a group carries the data area's position so an out-of-line value can be
//! resolved against it later.
//!
//! # Validation
//!
//! Loading checks what the header and the index state about each other before any
//! id entry is read.
//! The header is 16 bytes at the table's image position, and it must state at least
//! one id entry.
//! The index holds one 8-byte position per 8192-byte block of id entries, so its
//! length must bring the table exactly to the image's stored length, and that
//! relation is checked before the index is allocated.
//! The positions must strictly increase, no gap between neighbouring positions may
//! exceed one decoded block plus its two-byte header, and the last position must lie
//! before the table's own position by no more than the same bound.
//! The xattr data area must also start before the first id block.
//! `XattrIdTableHeader::decode` returning `None` (zero id entries) and any state in
//! which the header and the index contradict each other fail with `EINVAL`;
//! a header or an index that lies past the image's stored length fails with `EIO`.
//!
//! # Lookup
//!
//! A lookup bounds the index first: one at or past the header's count fails with
//! `EINVAL` before any image read.
//! The id entry lies in the metadata block the index array names, at offset
//! `(xattr_index % 512) * 16`, which is a multiple of 16 and below the block's 8192
//! decoded bytes: a block holds at most 512 id entries and no entry crosses the
//! boundary, so the last block holds only the remainder and that offset cannot reach
//! the bound. `MetadataRef::new` therefore never returns `None` here; `EIO` covers
//! only a block read that fails.
//! The entry's reference is resolved with `MetadataRef::from_xattr_ref` against the
//! xattr data area's position; `None` (an overlong reference or an in-block offset
//! past the block) is bad image bytes and fails with `EIO`.
//! The entry's resolved position must land in `[xattr_table_start, index[0])`, or the
//! lookup fails with `EINVAL`; the out-of-line target is not range-checked, because
//! it is a separate record the image may place anywhere in the data area.
//! The resolved position and the data area's position travel together in the
//! returned group.
//!
//! The index array is read once and kept, because every later lookup depends on it.
//! The blocks it points at are read through the metadata cache on demand,
//! and the id entries inside them name attribute records that belong to the xattr reader.
//! A mount builds the table; the inode metadata path and the list and get paths ask
//! it for the same group.
//!
//! The table belongs to the mount (`fs::Squashfs`) and lives as long as it does;
//! this module holds the index and the two header facts, and no image of its own.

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

/// Users: XattrIdTable::load.
const XATTR_INDEX_ENTRY_SIZE: usize = 8;

/// Users: XattrIdTable::load, lookup.
const XATTR_ID_ENTRIES_PER_BLOCK: usize = METADATA_BLOCK_SIZE / XattrIdEntry::SIZE;

/// Owner: fs::Squashfs. Users: fs::Squashfs::xattrs.
pub(in squashfs) struct XattrIdTable {
    /// Owner: XattrIdTable. Users: lookup.
    index: Vec<ImageOffset>,
    /// Owner: XattrIdTable. Users: lookup.
    xattr_table_start: ImageOffset,
    /// Owner: XattrIdTable. Users: lookup.
    xattr_ids: u32,
}

impl XattrIdTable {
    /// Caller: fs::Squashfs::open. Callee: Image::read_exact_at, XattrIdTableHeader::decode.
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
        let id_bytes = u64::from(xattr_ids) * XattrIdEntry::SIZE as u64;
        let block_count = id_bytes.div_ceil(METADATA_BLOCK_SIZE as u64);
        let index_len = usize::try_from(block_count)
            .expect("one index position per 8192 id bytes fits usize")
            * XATTR_INDEX_ENTRY_SIZE;

        let index_start = table_start
            .checked_add(XattrIdTableHeader::SIZE as u64)
            .expect("the header read leaves the index inside the image");
        if index_start.checked_add(index_len as u64) != Some(super_block.stored_bytes()) {
            return_errno_with_message!(
                Errno::EINVAL,
                "the xattr id index does not reach the image's stored length"
            );
        }

        let mut bytes = vec![0u8; index_len];
        image.read_exact_at(index_start, &mut bytes)?;

        let mut index = Vec::with_capacity(block_count as usize);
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
                && (position <= previous || position - previous > METADATA_BLOCK_SIZE as u64 + 2)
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
            && table_start - last > METADATA_BLOCK_SIZE as u64 + 2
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
            xattr_table_start,
            xattr_ids,
        }))
    }

    /// Caller: inode::SquashfsInode::metadata_impl. Callee: MetadataRef::new, MetadataReader::new,
    /// read_exact, XattrIdEntry::decode, MetadataRef::from_xattr_ref.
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
        let first_block = *self
            .index
            .first()
            .expect("a table with id entries has at least one index position");
        if entry_list_position.block_position() < self.xattr_table_start
            || entry_list_position.block_position() >= first_block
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

/// Produced by: XattrIdTable::lookup. Users: read::xattr::XattrGroupReader::new.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct XattrGroup {
    /// Owner: XattrGroup. Users: entry_list_position.
    entry_list_position: MetadataRef,
    /// Holds the xattr data area's absolute start, which out-of-line references count from.
    xattr_table_start: ImageOffset,
    /// Owner: XattrGroup. Users: entry_count.
    entry_count: u32,
    /// Owner: XattrGroup. Users: stored_xattr_len.
    stored_xattr_len: u32,
}

impl XattrGroup {
    /// Caller: read::xattr::XattrGroupReader::list, get. Callee: none.
    pub(in squashfs) fn entry_list_position(&self) -> MetadataRef {
        self.entry_list_position
    }

    /// Returns the xattr data area's absolute start.
    pub(in squashfs) fn xattr_table_start(&self) -> ImageOffset {
        self.xattr_table_start
    }

    /// Caller: read::xattr::XattrGroupReader::list, get. Callee: none.
    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.entry_count
    }

    /// Caller: inode::SquashfsInode::metadata_impl. Callee: none.
    pub(in squashfs) fn stored_xattr_len(&self) -> u32 {
        self.stored_xattr_len
    }
}
