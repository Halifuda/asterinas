// SPDX-License-Identifier: MPL-2.0

//! The length-and-compression word in front of every stored block.
//!
//! Squashfs frames both metadata blocks and file data blocks the same way:
//! a length word whose top meaningful bit says whether the payload is stored compressed.
//! Metadata blocks use a 16-bit word and a fixed decompressed size;
//! a file's block list and a fragment entry use the same 32-bit word and a size
//! the reader derives per block.
//! Both decode that word through [`SizeWord`].
//! This module decodes those words and nothing else:
//! the payload belongs to the layer that fetches it.
//!
//! A decoded value holds the two facts the word names, already separated,
//! so no reader masks a length or tests a flag for itself.
//! The `SIZE` of each type is still the width the record occupies on the image.

#![short_vis_path::add(squashfs)]

/// Users: MetadataCache::fetch, MetaIndexClaim::fill, MetadataBlockHeader::decode,
/// MetadataRef::new.
pub(in squashfs) const METADATA_BLOCK_SIZE: usize = 8192;

/// Users: MetadataBlockHeader::decode.
const METADATA_UNCOMPRESSED_BIT: u16 = 1 << 15;

/// Users: MetadataBlockHeader::decode.
const METADATA_STORED_LEN_MASK: u16 = !METADATA_UNCOMPRESSED_BIT;

/// Produced by: MetadataBlockHeader::decode, which rejects a stored length of 0 or above
/// METADATA_BLOCK_SIZE. Users: MetadataCache::fetch, MetaIndexClaim::fill.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct MetadataBlockHeader {
    /// Owner: MetadataBlockHeader. Users: stored_len.
    stored_len: usize,
    /// Owner: MetadataBlockHeader. Users: is_uncompressed.
    is_uncompressed: bool,
}

impl MetadataBlockHeader {
    /// Users: MetadataCache::fetch, MetaIndexClaim::fill.
    pub(in squashfs) const SIZE: usize = 2;

    /// Caller: MetadataCache::fetch, MetaIndexClaim::fill. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let word = u16::from_le_bytes([bytes[0], bytes[1]]);
        let stored_len = usize::from(word & METADATA_STORED_LEN_MASK);
        // A zero length is the format's shorthand for a full block, not a stored one.
        if stored_len == 0 || stored_len > METADATA_BLOCK_SIZE {
            return None;
        }
        Some(Self {
            stored_len,
            is_uncompressed: word & METADATA_UNCOMPRESSED_BIT != 0,
        })
    }

    /// Caller: MetadataCache::fetch. Callee: none.
    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    /// Caller: MetadataCache::fetch. Callee: none.
    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }
}

/// Hold the stored length and the compression flag of a 24/bit24 size word.
///
/// A block list entry and a fragment entry state their block the same way:
/// the low 24 bits are the stored byte count, bit 24 marks the bytes uncompressed,
/// and the seven bits above it are reserved.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct SizeWord {
    /// Hold the stored byte count.
    stored_len: usize,
    /// Say whether the bytes are stored uncompressed.
    is_uncompressed: bool,
}

impl SizeWord {
    /// Count the stored length in the low 24 bits of the word.
    const STORED_LEN_BITS: u32 = 24;
    /// Select those 24 bits.
    const STORED_LEN_MASK: u32 = (1 << Self::STORED_LEN_BITS) - 1;
    /// Read the uncompressed flag from the bit just above the length.
    const UNCOMPRESSED_BIT: u32 = 1 << Self::STORED_LEN_BITS;

    /// Read one size word, rejecting the reserved bits above the flag.
    pub(in squashfs) fn decode(word: u32) -> Option<Self> {
        if word & !(Self::UNCOMPRESSED_BIT | Self::STORED_LEN_MASK) != 0 {
            return None;
        }
        Some(Self {
            stored_len: (word & Self::STORED_LEN_MASK) as usize,
            is_uncompressed: word & Self::UNCOMPRESSED_BIT != 0,
        })
    }

    /// Return the stored byte count.
    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    /// Return whether the bytes are stored uncompressed.
    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }
}

/// Produced by: BlockListEntry::decode. Users: BlockListCursor::next_block,
/// MetaIndexClaim::fill.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct BlockListEntry {
    /// Owner: BlockListEntry. Users: stored_len.
    stored_len: usize,
    /// Owner: BlockListEntry. Users: is_uncompressed.
    is_uncompressed: bool,
}

impl BlockListEntry {
    /// Users: MetaIndexClaim::fill.
    pub(in squashfs) const SIZE: usize = 4;

    /// Caller: BlockListCursor::next_block, MetaIndexClaim::fill. Callee: none.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let size = SizeWord::decode(word)?;
        Some(Self {
            stored_len: size.stored_len(),
            is_uncompressed: size.is_uncompressed(),
        })
    }

    /// Caller: BlockListCursor::next_block. Callee: none.
    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    /// Caller: BlockListCursor::next_block. Callee: none.
    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }
}
