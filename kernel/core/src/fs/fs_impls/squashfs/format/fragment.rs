// SPDX-License-Identifier: MPL-2.0

//! The fragment entry that describes a fragment block, and the index entry that names it.
//!
//! A regular file's tail, the bytes past its last full data block, is not stored in
//! the data area: the inode names a fragment index instead,
//! and the image's fragment table maps that index to a 16-byte entry.
//! The entry states the fragment block's absolute image position and its size word,
//! whose low 24 bits are the stored byte count and whose bit 24 marks the bytes
//! uncompressed.
//! The table's own index is an array of 8-byte absolute image positions,
//! each naming a metadata block that holds fragment entries back to back,
//! 512 to a block and never across a block boundary.
//!
//! Neither record here checks where it points:
//! the table's bounds belong to the mount,
//! and a block's byte range is checked when the block is read.

#![short_vis_path::add(squashfs)]

use super::{block::SizeWord, superblock::ImageOffset};

/// Describe one fragment block as the image states it.
///
/// The position is absolute in the image, and the size word is already split into
/// the stored byte count and the compression flag.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct FragmentEntry {
    /// Hold the absolute image position of the fragment block.
    block_start: ImageOffset,
    /// Hold the number of bytes the fragment block occupies on the image.
    stored_len: usize,
    /// Say whether the stored bytes of the fragment block are uncompressed.
    is_uncompressed: bool,
}

impl FragmentEntry {
    /// State the width of one fragment entry on the image.
    pub(in squashfs) const SIZE: usize = 16;

    // Tiling: the constants start where the previous one ends and fill the record exactly.
    const BLOCK_START_POS: usize = 0x00;
    const BLOCK_START_WIDTH: usize = 8;
    const SIZE_WORD_POS: usize = 0x08;
    const SIZE_WORD_WIDTH: usize = 4;
    const UNUSED_POS: usize = 0x0c;
    const UNUSED_WIDTH: usize = 4;

    /// Read one fragment entry from its 16 image bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let block_start = u64::from_le_bytes(
            bytes[Self::BLOCK_START_POS..Self::BLOCK_START_POS + Self::BLOCK_START_WIDTH]
                .try_into()
                .expect("the block position width is checked"),
        );
        let word = u32::from_le_bytes(
            bytes[Self::SIZE_WORD_POS..Self::SIZE_WORD_POS + Self::SIZE_WORD_WIDTH]
                .try_into()
                .expect("the size word width is checked"),
        );
        let size = SizeWord::decode(word)?;
        // Zero stored bytes names no fragment block: a fragment entry has no sparse form.
        if size.stored_len() == 0 {
            return None;
        }
        Some(Self {
            block_start,
            stored_len: size.stored_len(),
            is_uncompressed: size.is_uncompressed(),
        })
    }

    /// Return the fragment block's absolute image position.
    pub(in squashfs) fn block_start(&self) -> ImageOffset {
        self.block_start
    }

    /// Return the number of bytes the fragment block occupies on the image.
    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    /// Return whether the fragment block is stored uncompressed.
    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }
}

const _: () = {
    assert!(FragmentEntry::BLOCK_START_POS == 0);
    assert!(
        FragmentEntry::BLOCK_START_POS + FragmentEntry::BLOCK_START_WIDTH
            == FragmentEntry::SIZE_WORD_POS
    );
    assert!(
        FragmentEntry::SIZE_WORD_POS + FragmentEntry::SIZE_WORD_WIDTH == FragmentEntry::UNUSED_POS
    );
    assert!(FragmentEntry::UNUSED_POS + FragmentEntry::UNUSED_WIDTH == FragmentEntry::SIZE);
};

/// Name one metadata block of the fragment table.
///
/// The index entry is an absolute image position, not one relative to the table,
/// so reading it here keeps the two apart.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct FragmentIndexEntry {
    /// Hold the absolute image position of the metadata block.
    block_position: ImageOffset,
}

impl FragmentIndexEntry {
    /// State the width of one fragment index entry on the image.
    pub(in squashfs) const SIZE: usize = 8;

    /// Read one fragment index entry from its eight image bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let block_position =
            u64::from_le_bytes(bytes.try_into().expect("the index entry width is checked"));
        Some(Self { block_position })
    }

    /// Return the metadata block's absolute image position.
    pub(in squashfs) fn block_position(&self) -> ImageOffset {
        self.block_position
    }
}
