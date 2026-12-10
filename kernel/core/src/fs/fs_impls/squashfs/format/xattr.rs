// SPDX-License-Identifier: MPL-2.0

//! The xattr records: the id table header and id entry, the attribute entry, and its value.
//!
//! An inode carries an index into the xattr id table rather than its attributes; the
//! 16-byte header states the data area's position and the id entry count, and the 8-byte
//! index entry names the metadata block that holds one 16-byte id entry.
//! A group is a 4-byte entry header whose type word holds the prefix and an out-of-line
//! bit, then the bare name, then a 4-byte stored length and that many bytes: the value, or
//! in the out-of-line form an `XattrRef` counted from the data area's position.

#![short_vis_path::add(squashfs)]

use super::{superblock::ImageOffset, table_ref::TableRefEncoding};
use crate::prelude::Pod;

const XATTR_PREFIX_MASK: u16 = 0x00ff;

const XATTR_OUT_OF_LINE_BIT: u16 = 1 << 8;

const XATTR_USER_PREFIX: &str = "user.";

pub(in squashfs) const XATTR_TRUSTED_PREFIX: &str = "trusted.";

const XATTR_SECURITY_PREFIX: &str = "security.";

#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct XattrRef {
    xattr_table_offset: u64,
    in_block_offset: u16,
}

impl XattrRef {
    pub(in squashfs) const SIZE: usize = TableRefEncoding::SIZE;

    /// Count the bits the reference spends on the in-block offset.
    const IN_BLOCK_OFFSET_BITS: u32 = 8 * TableRefEncoding::IN_BLOCK_OFFSET_WIDTH as u32;

    /// Count the bits the reference spends on the table offset.
    const TABLE_OFFSET_BITS: u32 = 8 * TableRefEncoding::TABLE_OFFSET_WIDTH as u32;

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let encoding = TableRefEncoding::decode(bytes)?;
        Some(Self {
            xattr_table_offset: encoding.table_offset(),
            in_block_offset: encoding.in_block_offset(),
        })
    }

    pub(in squashfs) fn xattr_table_offset(&self) -> u64 {
        self.xattr_table_offset
    }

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

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrIdTableHeader {
    xattr_table_start: ImageOffset,
    xattr_ids: u32,
    unused: u32,
}

impl XattrIdTableHeader {
    pub(in squashfs) const SIZE: usize = 16;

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

    pub(in squashfs) fn xattr_table_start(&self) -> ImageOffset {
        self.xattr_table_start
    }

    pub(in squashfs) fn xattr_ids(&self) -> u32 {
        self.xattr_ids
    }
}

const _: () = assert!(size_of::<XattrIdTableHeader>() == XattrIdTableHeader::SIZE);

#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct XattrIdEntry {
    xattr: XattrRef,
    entry_count: u32,
    stored_xattr_len: u32,
}

impl XattrIdEntry {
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

    pub(in squashfs) fn xattr(&self) -> &XattrRef {
        &self.xattr
    }

    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.entry_count
    }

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

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrEntryHeader {
    xattr_type: u16,
    stored_name_len: u16,
}

impl XattrEntryHeader {
    pub(in squashfs) const SIZE: usize = 4;

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    fn prefix(&self) -> u8 {
        (self.xattr_type & XATTR_PREFIX_MASK) as u8
    }

    pub(in squashfs) fn prefix_name(&self) -> Option<&'static str> {
        match self.prefix() {
            0 => Some(XATTR_USER_PREFIX),
            1 => Some(XATTR_TRUSTED_PREFIX),
            2 => Some(XATTR_SECURITY_PREFIX),
            _ => None,
        }
    }

    pub(in squashfs) fn is_out_of_line(&self) -> bool {
        self.xattr_type & XATTR_OUT_OF_LINE_BIT != 0
    }

    pub(in squashfs) fn has_reserved_bits(&self) -> bool {
        self.xattr_type & !(XATTR_PREFIX_MASK | XATTR_OUT_OF_LINE_BIT) != 0
    }

    pub(in squashfs) fn stored_name_len(&self) -> usize {
        usize::from(self.stored_name_len)
    }
}

const _: () = assert!(size_of::<XattrEntryHeader>() == XattrEntryHeader::SIZE);

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrValueHeader {
    stored_value_len: u32,
}

impl XattrValueHeader {
    pub(in squashfs) const SIZE: usize = 4;

    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        Some(Self::from_bytes(bytes))
    }

    pub(in squashfs) fn stored_value_len(&self) -> usize {
        self.stored_value_len as usize
    }
}

const _: () = assert!(size_of::<XattrValueHeader>() == XattrValueHeader::SIZE);
