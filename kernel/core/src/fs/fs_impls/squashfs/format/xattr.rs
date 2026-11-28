// SPDX-License-Identifier: MPL-2.0

//! The xattr records: the id table, its id entries, and the attribute entries and values.
//!
//! An inode does not carry its extended attributes; it carries an index into the image's
//! xattr id table, and one id entry names the group of attributes that index selects.
//! The id table is two levels deep.
//! A 16-byte header states the xattr data area's image position and the number of id
//! entries; an array of 8-byte image positions, held by the reader, names the metadata
//! blocks that store the id entries back to back.
//!
//! A group is a sequence of records in the xattr data area.
//! An entry opens with a 4-byte header whose type word carries the prefix and the
//! out-of-line bit, and the bare name follows with no padding and no terminator.
//! A value opens with a 4-byte stored length, and that many stored bytes follow;
//! in the out-of-line form those bytes are an [`XattrRef`] instead of the value.
//! The id entry's reference and the out-of-line reference are the same 48-bit-plus-16-bit
//! shape, both counted from the xattr data area's image position, not from zero.
//!
//! [`XattrRef`] is that shape in the image's own terms; `XattrRef::decode` delegates to
//! `TableRefEncoding`, which is the only place the 48-bit offset is separated from the
//! 16-bit in-block offset.
//! An out-of-line value's reader decodes this type and resolves it against the
//! data area's position the same way.
//! Resolving a reference against the data area's position belongs to the reader, so
//! this layer never depends on the read layer.
//! The id entry holds a reference, so it decodes field by field and carries no
//! `repr(C)` or `Pod`; the fixed-width headers that hold no reference do.
//!
//! Every `decode` here checks the record's width and the field range the record states
//! about itself: the id table's entry count is at least one.
//! Everything else belongs to the reader: a value length that overflows an `int` and a
//! name or value that runs past the metadata chain become I/O errors there, while an
//! unknown prefix or a reserved type bit makes the entry ignored rather than invalid.

#![short_vis_path::add(squashfs)]

use super::{superblock::ImageOffset, table_ref::TableRefEncoding};
use crate::prelude::Pod;

/// Users: XattrEntryHeader::prefix.
const XATTR_PREFIX_MASK: u16 = 0x00ff;

/// Users: XattrEntryHeader::is_out_of_line, has_reserved_bits.
const XATTR_OUT_OF_LINE_BIT: u16 = 1 << 8;

/// Users: XattrEntryHeader::prefix_name.
const XATTR_USER_PREFIX: &str = "user.";

/// Users: XattrEntryHeader::prefix_name, read::xattr::XattrGroupReader::list.
pub(in squashfs) const XATTR_TRUSTED_PREFIX: &str = "trusted.";

/// Users: XattrEntryHeader::prefix_name.
const XATTR_SECURITY_PREFIX: &str = "security.";

/// Produced by: XattrRef::decode. Users: XattrIdEntry::decode, MetadataRef::from_xattr_ref.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct XattrRef {
    /// Owner: XattrRef. Users: xattr_table_offset.
    xattr_table_offset: u64,
    /// Owner: XattrRef. Users: in_block_offset.
    in_block_offset: u16,
}

impl XattrRef {
    /// Users: XattrIdEntry::decode.
    pub(in squashfs) const SIZE: usize = TableRefEncoding::SIZE;

    /// Users: the tiling assertion below.
    const IN_BLOCK_OFFSET_BITS: u32 = 8 * TableRefEncoding::IN_BLOCK_OFFSET_WIDTH as u32;

    /// Users: XattrRef::decode, the tiling assertion below.
    const TABLE_OFFSET_BITS: u32 = 8 * TableRefEncoding::TABLE_OFFSET_WIDTH as u32;

    /// Users: XattrRef::decode.
    const TABLE_OFFSET_LIMIT: u64 = 1u64 << Self::TABLE_OFFSET_BITS;

    /// Caller: XattrIdEntry::decode. Callee: TableRefEncoding::decode.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let encoding = TableRefEncoding::decode(bytes)?;
        if encoding.table_offset() >= Self::TABLE_OFFSET_LIMIT {
            return None;
        }
        Some(Self {
            xattr_table_offset: encoding.table_offset(),
            in_block_offset: encoding.in_block_offset(),
        })
    }

    /// Caller: MetadataRef::from_xattr_ref. Callee: none.
    pub(in squashfs) fn xattr_table_offset(&self) -> u64 {
        self.xattr_table_offset
    }

    /// Caller: MetadataRef::from_xattr_ref. Callee: none.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset
    }
}

// Tiling: the two fields are the whole reference, sixteen bits and forty-eight bits.
const _: () = {
    assert!(XattrRef::IN_BLOCK_OFFSET_BITS == 16);
    assert!(XattrRef::TABLE_OFFSET_BITS == 48);
    assert!(XattrRef::IN_BLOCK_OFFSET_BITS + XattrRef::TABLE_OFFSET_BITS == 64);
};

/// Produced by: XattrIdTableHeader::decode. Users: read::xattr_id::XattrIdTable::load.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrIdTableHeader {
    /// Owner: XattrIdTableHeader. Users: xattr_table_start.
    xattr_table_start: ImageOffset,
    /// Owner: XattrIdTableHeader. Users: xattr_ids.
    xattr_ids: u32,
    /// Owner: XattrIdTableHeader. Users: none.
    unused: u32,
}

impl XattrIdTableHeader {
    /// Users: read::xattr_id::XattrIdTable::load.
    pub(in squashfs) const SIZE: usize = 16;

    /// Caller: read::xattr_id::XattrIdTable::load. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let header = Self::from_bytes(bytes);
        if header.xattr_ids == 0 {
            return None;
        }
        Some(header)
    }

    /// Caller: read::xattr_id::XattrIdTable::load. Callee: none.
    pub(in squashfs) fn xattr_table_start(&self) -> ImageOffset {
        self.xattr_table_start
    }

    /// Caller: read::xattr_id::XattrIdTable::load. Callee: none.
    pub(in squashfs) fn xattr_ids(&self) -> u32 {
        self.xattr_ids
    }
}

const _: () = assert!(size_of::<XattrIdTableHeader>() == XattrIdTableHeader::SIZE);

/// Produced by: XattrIdEntry::decode. Users: read::xattr_id::XattrIdTable::lookup.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct XattrIdEntry {
    /// Owner: XattrIdEntry. Users: xattr.
    xattr: XattrRef,
    /// Owner: XattrIdEntry. Users: entry_count.
    entry_count: u32,
    /// Owner: XattrIdEntry. Users: stored_xattr_len.
    stored_xattr_len: u32,
}

impl XattrIdEntry {
    /// Users: read::xattr_id::XattrIdTable::load, lookup.
    pub(in squashfs) const SIZE: usize = 16;

    /// Start the reference at the entry's first byte.
    const XATTR_POS: usize = 0;
    /// Give the reference its eight bytes.
    const XATTR_WIDTH: usize = XattrRef::SIZE;
    /// Start the entry count right after the reference.
    const ENTRY_COUNT_POS: usize = 8;
    /// Give the entry count four bytes.
    const ENTRY_COUNT_WIDTH: usize = 4;
    /// Start the stored byte count right after the entry count.
    const STORED_XATTR_LEN_POS: usize = 12;
    /// Give the stored byte count four bytes.
    const STORED_XATTR_LEN_WIDTH: usize = 4;

    /// Caller: read::xattr_id::XattrIdTable::lookup. Callee: XattrRef::decode.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }

        let xattr = XattrRef::decode(&bytes[Self::XATTR_POS..Self::XATTR_POS + Self::XATTR_WIDTH])?;
        let entry_count = u32::from_le_bytes(
            bytes[Self::ENTRY_COUNT_POS..Self::ENTRY_COUNT_POS + Self::ENTRY_COUNT_WIDTH]
                .try_into()
                .expect("the entry count is four bytes"),
        );
        let stored_xattr_len = u32::from_le_bytes(
            bytes[Self::STORED_XATTR_LEN_POS
                ..Self::STORED_XATTR_LEN_POS + Self::STORED_XATTR_LEN_WIDTH]
                .try_into()
                .expect("the stored length is four bytes"),
        );

        Some(Self {
            xattr,
            entry_count,
            stored_xattr_len,
        })
    }

    /// Caller: read::xattr_id::XattrIdTable::lookup. Callee: none.
    pub(in squashfs) fn xattr(&self) -> &XattrRef {
        &self.xattr
    }

    /// Caller: read::xattr_id::XattrIdTable::lookup. Callee: none.
    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.entry_count
    }

    /// Caller: read::xattr_id::XattrIdTable::lookup. Callee: none.
    pub(in squashfs) fn stored_xattr_len(&self) -> u32 {
        self.stored_xattr_len
    }
}

// Tiling: the entry's fields start where the previous one ends and fill the sixteen bytes.
const _: () = {
    assert!(XattrIdEntry::XATTR_POS == 0);
    assert!(XattrIdEntry::XATTR_POS + XattrIdEntry::XATTR_WIDTH == XattrIdEntry::ENTRY_COUNT_POS);
    assert!(
        XattrIdEntry::ENTRY_COUNT_POS + XattrIdEntry::ENTRY_COUNT_WIDTH
            == XattrIdEntry::STORED_XATTR_LEN_POS
    );
    assert!(
        XattrIdEntry::STORED_XATTR_LEN_POS + XattrIdEntry::STORED_XATTR_LEN_WIDTH
            == XattrIdEntry::SIZE
    );
};

/// Produced by: XattrEntryHeader::decode. Users: none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrEntryHeader {
    /// Owner: XattrEntryHeader. Users: prefix, is_out_of_line, has_reserved_bits.
    xattr_type: u16,
    /// Owner: XattrEntryHeader. Users: stored_name_len.
    stored_name_len: u16,
}

impl XattrEntryHeader {
    /// Users: none.
    pub(in squashfs) const SIZE: usize = 4;

    /// Caller: none. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Caller: XattrEntryHeader::prefix_name. Callee: none.
    fn prefix(&self) -> u8 {
        (self.xattr_type & XATTR_PREFIX_MASK) as u8
    }

    /// Caller: none. Callee: XattrEntryHeader::prefix.
    pub(in squashfs) fn prefix_name(&self) -> Option<&'static str> {
        match self.prefix() {
            0 => Some(XATTR_USER_PREFIX),
            1 => Some(XATTR_TRUSTED_PREFIX),
            2 => Some(XATTR_SECURITY_PREFIX),
            _ => None,
        }
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn is_out_of_line(&self) -> bool {
        self.xattr_type & XATTR_OUT_OF_LINE_BIT != 0
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn has_reserved_bits(&self) -> bool {
        self.xattr_type & !(XATTR_PREFIX_MASK | XATTR_OUT_OF_LINE_BIT) != 0
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn stored_name_len(&self) -> usize {
        usize::from(self.stored_name_len)
    }
}

const _: () = assert!(size_of::<XattrEntryHeader>() == XattrEntryHeader::SIZE);

/// Produced by: XattrValueHeader::decode. Users: none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrValueHeader {
    /// Owner: XattrValueHeader. Users: stored_value_len.
    stored_value_len: u32,
}

impl XattrValueHeader {
    /// Users: none.
    pub(in squashfs) const SIZE: usize = 4;

    /// Caller: none. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    /// Caller: none. Callee: none.
    pub(in squashfs) fn stored_value_len(&self) -> usize {
        self.stored_value_len as usize
    }
}

const _: () = assert!(size_of::<XattrValueHeader>() == XattrValueHeader::SIZE);
