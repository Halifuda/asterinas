// SPDX-License-Identifier: MPL-2.0

//! The mount's cache of decompressed metadata blocks.
//!
//! Metadata blocks are a 2-byte length word plus a payload that decompresses to at most
//! 8192 bytes, addressed by the image position they start at. The image is read-only, so a
//! cached payload never changes, and the cache holds no image of its own: each fetch
//! borrows the mount's. Eight entries at most; reclaim is CLOCK with a second chance, and a
//! pinned entry is skipped rather than waited for.

#![short_vis_path::add(squashfs)]

use alloc::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    vec::Vec,
};

use super::{
    super::format::{
        block::{METADATA_BLOCK_SIZE, MetadataBlockHeader},
        superblock::ImageOffset,
    },
    decompress::Decompressor,
    image::Image,
};
use crate::prelude::*;

/// Bound the cache at eight entries.
///
/// Eight entries of at most 8192 bytes each cap the decoded bytes at 64 KiB.
/// The bound is on entries rather than bytes because every entry is one decoded
/// metadata block; without it a mount would keep every block it ever reads.
const CACHED_BLOCK_LIMIT: usize = 8;

pub(super) struct MetadataBlock {
    block_position: ImageOffset,
    decoded_bytes: Vec<u8>,
    /// Hold the image position where the next metadata block starts.
    ///
    /// It is this block's position plus its 2-byte header and its stored length,
    /// because consecutive blocks are stored back to back with no padding.
    next_block_position: ImageOffset,
}

impl MetadataBlock {
    pub(super) fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    pub(super) fn decoded_bytes(&self) -> &[u8] {
        &self.decoded_bytes
    }

    pub(super) fn contains_offset(&self, in_block_offset: usize) -> bool {
        in_block_offset < self.decoded_bytes.len()
    }

    /// Return the image position where the next metadata block starts.
    pub(super) fn next_block_position(&self) -> ImageOffset {
        self.next_block_position
    }
}

/// Hold one published block and its CLOCK reference mark.
///
/// A true mark grants the entry one sweep of grace: a sweep that reaches it while
/// it is unpinned clears the mark, and only a later visit may drop the entry.
/// A reader holds its own `Arc`, so the sweep can drop an entry without freeing
/// bytes the reader still uses; the strong count keeps such an entry pinned.
/// This blocks two mistakes: dropping a block a reader is still reading, and
/// treating the reference mark as a pin, which would keep a hit entry resident
/// forever.
struct CacheEntry {
    /// Hold the decoded block.
    block: Arc<MetadataBlock>,
    /// Record the second chance granted by a hit or a publish.
    referenced: bool,
}

/// Hold the entries and the order a sweep visits them.
///
/// Every key in `clock` that is still in `blocks` names a published entry.
/// A key left in `clock` after its entry was dropped names no entry and is skipped.
/// This blocks two mistakes: dropping one key twice, and taking a stale ring key
/// for a live entry.
struct CacheInner {
    /// Hold the published entries by their image position.
    blocks: BTreeMap<ImageOffset, CacheEntry>,
    /// Hold the keys in the order a sweep reaches them, oldest first.
    clock: VecDeque<ImageOffset>,
}

pub(in squashfs) struct MetadataCache {
    inner: Mutex<CacheInner>,
}

impl MetadataCache {
    pub(in squashfs) fn new() -> Self {
        Self {
            inner: Mutex::new(CacheInner {
                blocks: BTreeMap::new(),
                clock: VecDeque::new(),
            }),
        }
    }

    pub(super) fn fetch(
        &self,
        image: &Image,
        block_position: ImageOffset,
        decompressor: &Decompressor,
    ) -> Result<Arc<MetadataBlock>> {
        {
            let mut inner = self.inner.lock();
            if let Some(entry) = inner.blocks.get_mut(&block_position) {
                // A hit earns the entry one more sweep before it can be dropped.
                entry.referenced = true;
                return Ok(Arc::clone(&entry.block));
            }
        }

        let mut header_bytes = vec![0u8; MetadataBlockHeader::SIZE];
        image.read_exact_at(block_position, &mut header_bytes)?;
        let header = MetadataBlockHeader::decode(&header_bytes).ok_or_else(|| {
            Error::with_message(Errno::EIO, "the metadata block header is invalid")
        })?;

        // The payload follows the 2-byte header with no padding in between.
        let payload_position = block_position + MetadataBlockHeader::SIZE as u64;
        let mut stored = vec![0u8; header.stored_len()];
        image.read_exact_at(payload_position, &mut stored)?;

        let decoded_bytes = if header.is_uncompressed() {
            stored
        } else {
            let mut decoded = vec![0u8; METADATA_BLOCK_SIZE];
            let len = decompressor.decompress(&stored, &mut decoded)?;
            decoded.truncate(len);
            decoded
        };

        // Both reads above succeeded, so this sum stays within the image's stored bytes.
        let next_block_position = payload_position + header.stored_len() as u64;

        let block = Arc::new(MetadataBlock {
            block_position,
            decoded_bytes,
            next_block_position,
        });
        {
            let mut inner = self.inner.lock();
            inner.blocks.insert(
                block_position,
                CacheEntry {
                    block: Arc::clone(&block),
                    referenced: true,
                },
            );
            // Publishing and reclaiming share one short section, so no reader sees
            // an entry that was published but never swept.
            inner.reclaim(block_position);
        }

        Ok(block)
    }
}

impl CacheInner {
    /// Reclaim entries after `published` was inserted, never waiting for one.
    ///
    /// `published` goes to the back of the sweep order.
    /// A sweep runs only while `blocks` holds more than `CACHED_BLOCK_LIMIT`
    /// entries, so a publish within the bound touches no mark.
    /// A sweep visits at most as many keys as `clock` holds, clears the mark of each
    /// unpinned entry it reaches, and drops the first entry that is neither marked
    /// nor pinned; a pinned entry is one whose block has more than one strong
    /// reference, the cache's own plus a reader's.
    /// A sweep that finds only pinned entries leaves the cache above the bound, and
    /// the next publish sweeps again.
    /// This blocks three mistakes: waiting on a reader, which would turn a cache
    /// miss into a sleep; reclaiming a pinned entry; and sweeping without progress,
    /// which would leave the next publish to loop.
    fn reclaim(&mut self, published: ImageOffset) {
        self.clock.push_back(published);
        if self.blocks.len() <= CACHED_BLOCK_LIMIT {
            return;
        }

        // A sweep walks each key at most once, so pinned entries cannot keep it turning.
        let walk = self.clock.len();
        for _ in 0..walk {
            let Some(candidate) = self.clock.pop_front() else {
                break;
            };
            let evict = match self.blocks.get_mut(&candidate) {
                // The cache's own `Arc` plus a reader's is the only second holder.
                Some(entry) if Arc::strong_count(&entry.block) == 1 => {
                    if entry.referenced {
                        entry.referenced = false;
                        false
                    } else {
                        true
                    }
                }
                Some(_) => false,
                None => continue,
            };
            if evict {
                self.blocks.remove(&candidate);
                break;
            }
            self.clock.push_back(candidate);
        }
    }
}
