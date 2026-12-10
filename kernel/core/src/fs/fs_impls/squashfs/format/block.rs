// SPDX-License-Identifier: MPL-2.0

//! The length-and-compression word in front of every stored block.
//!
//! Metadata blocks and file data blocks share one framing: a length word whose top
//! bit says whether the payload is stored compressed, and whose low bits are the
//! stored length. Metadata blocks use a 16-bit word and a fixed decoded size; a
//! file's block list and a fragment entry use a 32-bit word and a per-block size.
//! Both decode through [`SizeWord`]; the payload belongs to the layer that fetches it.

#![short_vis_path::add(squashfs)]

pub(in squashfs) const METADATA_BLOCK_SIZE: usize = 8192;

const METADATA_UNCOMPRESSED_BIT: u16 = 1 << 15;

const METADATA_STORED_LEN_MASK: u16 = !METADATA_UNCOMPRESSED_BIT;

/// Hold the header word of a metadata block.
///
/// A decoded header's stored length lies in `1..=METADATA_BLOCK_SIZE`; the format's
/// zero, which stands for an uncompressed full block, decodes to `None`.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct MetadataBlockHeader {
    stored_len: usize,
    is_uncompressed: bool,
}

impl MetadataBlockHeader {
    pub(in squashfs) const SIZE: usize = size_of::<u16>();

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

    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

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
pub(super) struct SizeWord {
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
    pub(super) fn decode(word: u32) -> Option<Self> {
        if word & !(Self::UNCOMPRESSED_BIT | Self::STORED_LEN_MASK) != 0 {
            return None;
        }
        Some(Self {
            stored_len: (word & Self::STORED_LEN_MASK) as usize,
            is_uncompressed: word & Self::UNCOMPRESSED_BIT != 0,
        })
    }

    /// Return the stored byte count.
    pub(super) fn stored_len(&self) -> usize {
        self.stored_len
    }

    /// Return whether the bytes are stored uncompressed.
    pub(super) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }
}

#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct BlockListEntry {
    stored_len: usize,
    is_uncompressed: bool,
}

impl BlockListEntry {
    pub(in squashfs) const SIZE: usize = size_of::<u32>();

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

    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }
}
