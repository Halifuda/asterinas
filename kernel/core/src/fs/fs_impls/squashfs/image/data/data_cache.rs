// SPDX-License-Identifier: MPL-2.0

//! The mount's bounded cache of decompressed data and fragment blocks.
//!
//! A data block and a fragment block are one thing to a reader: an image position, a
//! stored length, and the length the stored bytes decode to, so one table serves both
//! under one key space and a shared block is decoded once while its entry is resident.
//! Eight entries at most, hence at most eight block sizes; a block the cache cannot keep
//! is neither an error nor a wait, it is simply read and decompressed again.

#![short_vis_path::add(squashfs)]

use alloc::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    vec::Vec,
};

use ostd::sync::WaitQueue;

use super::super::{super::format::superblock::ImageOffset, Image, decompress::Decompressor};
use crate::prelude::*;

/// Eight entries, the same budget and the same CLOCK scan the metadata cache spends.
const CACHED_BLOCK_LIMIT: usize = 8;

/// The key of one cached block: its image position and expected decoded length.
///
/// `expected_len` is part of the key, so a short fragment entry cannot satisfy an
/// exact-length request.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct BlockKey {
    block_position: ImageOffset,
    expected_len: usize,
}

impl BlockKey {
    pub(super) fn new(block_position: ImageOffset, expected_len: usize) -> Self {
        debug_assert!(expected_len > 0, "every block states a length of its own");
        Self {
            block_position,
            expected_len,
        }
    }

    fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    fn expected_len(&self) -> usize {
        self.expected_len
    }
}

struct CachedBlock {
    key: BlockKey,
    decoded_bytes: Vec<u8>,
}

impl CachedBlock {
    fn key(&self) -> BlockKey {
        self.key
    }

    fn decoded_bytes(&self) -> &[u8] {
        &self.decoded_bytes
    }
}

/// A hold that pins one cached block until it is dropped.
///
/// It keeps the cached block's `Arc` alive, and `Drop` releases the cache's pin.
pub(in squashfs) struct BlockHold<'a> {
    cache: &'a DataCache,
    block: Arc<CachedBlock>,
}

impl BlockHold<'_> {
    pub(in squashfs) fn decoded_bytes(&self) -> &[u8] {
        self.block.decoded_bytes()
    }
}

impl Drop for BlockHold<'_> {
    fn drop(&mut self) {
        self.cache.release(self.block.key());
    }
}

/// The mount's cache of decoded data and fragment blocks.
///
/// `is_uncompressed` on the fetch methods is the image's stored block flag, not a call
/// mode the caller derives.
/// A `BlockHold` pins an entry until it is dropped; the cache keeps at most
/// `CACHED_BLOCK_LIMIT` entries and evicts unpinned ones with a CLOCK scan.
pub(in squashfs) struct DataCache {
    block_size: usize,
    inner: Mutex<CacheInner>,
}

struct CacheInner {
    entries: BTreeMap<BlockKey, CacheEntry>,
    ring: VecDeque<BlockKey>,
}

enum CacheEntry {
    Filling(Arc<WaitQueue>),
    Ready {
        block: Arc<CachedBlock>,
        pins: usize,
        referenced: bool,
    },
}

struct FillGuard<'a> {
    cache: &'a DataCache,
    key: BlockKey,
    published: bool,
}

impl Drop for FillGuard<'_> {
    fn drop(&mut self) {
        if self.published {
            return;
        }

        let removed = {
            let mut inner = self.cache.inner.lock();
            let removed = inner.entries.remove(&self.key);
            inner.ring.retain(|key| *key != self.key);
            removed
        };
        // Wake after the entry is gone, so a woken caller takes the fill slot afresh.
        if let Some(CacheEntry::Filling(wait_queue)) = removed {
            wait_queue.wake_all();
        }
    }
}

/// The decoded-length rule a cache fill and a cache hit enforce.
#[derive(Clone, Copy, Debug)]
enum ExpectedLength {
    /// A block decoded to exactly the key's expected length.
    Exact,
    /// A block not decoded past the key's expected length.
    AtMost,
}

impl DataCache {
    pub(in squashfs) fn new(block_size: usize) -> Self {
        Self {
            block_size,
            inner: Mutex::new(CacheInner {
                entries: BTreeMap::new(),
                ring: VecDeque::new(),
            }),
        }
    }

    pub(super) fn fetch(
        &self,
        image: &Image,
        decompressor: &Decompressor,
        key: BlockKey,
        stored_len: usize,
        is_uncompressed: bool,
    ) -> Result<BlockHold<'_>> {
        debug_assert!(stored_len > 0, "a sparse block has no stored bytes");
        debug_assert!(
            key.expected_len() <= self.block_size,
            "no block decodes to more than the mount's block size"
        );

        self.fetch_decoded(
            image,
            decompressor,
            key,
            stored_len,
            is_uncompressed,
            ExpectedLength::Exact,
        )
    }

    /// Fetches a fragment block, whose decoded length may be shorter than the block size.
    ///
    /// The whole block is read and decompressed, and the entry keeps whatever length it
    /// decoded to; only the decoded-length rule differs from `fetch`.
    pub(in squashfs) fn fetch_fragment(
        &self,
        image: &Image,
        decompressor: &Decompressor,
        block_position: ImageOffset,
        stored_len: usize,
        is_uncompressed: bool,
    ) -> Result<BlockHold<'_>> {
        let key = BlockKey::new(block_position, self.block_size);
        self.fetch_decoded(
            image,
            decompressor,
            key,
            stored_len,
            is_uncompressed,
            ExpectedLength::AtMost,
        )
    }

    /// Fills one key, or returns the block already cached under it, following the
    /// decoded-length rule its caller states.
    ///
    /// Returns a hold that pins the decoded bytes until it is dropped.
    /// The hit branch checks the rule too, so a short entry published for a fragment block can
    /// never satisfy an exact-length request.
    fn fetch_decoded(
        &self,
        image: &Image,
        decompressor: &Decompressor,
        key: BlockKey,
        stored_len: usize,
        is_uncompressed: bool,
        expected: ExpectedLength,
    ) -> Result<BlockHold<'_>> {
        debug_assert!(stored_len > 0, "a sparse block has no stored bytes");
        if stored_len > self.block_size {
            return Err(errno!(
                EIO,
                "the stored block holds more bytes than the mount's block size"
            ));
        }

        let wait_queue = loop {
            let mut inner = self.inner.lock();
            if let Some(CacheEntry::Ready {
                block,
                pins,
                referenced,
            }) = inner.entries.get_mut(&key)
            {
                if matches!(expected, ExpectedLength::Exact)
                    && block.decoded_bytes().len() != key.expected_len()
                {
                    return Err(errno!(
                        EIO,
                        "the cached block was decoded to a length other than its expected length"
                    ));
                }
                *pins += 1;
                *referenced = true;
                return Ok(BlockHold {
                    cache: self,
                    block: Arc::clone(block),
                });
            }

            let filling_queue = match inner.entries.get(&key) {
                Some(CacheEntry::Filling(wait_queue)) => Some(Arc::clone(wait_queue)),
                _ => None,
            };
            if let Some(wait_queue) = filling_queue {
                drop(inner);
                // The loop reattempts after this fill ends or another filler takes the key;
                // waiting here again would sleep on a queue the new filler never wakes.
                wait_queue.wait_until(|| {
                    let inner = self.inner.lock();
                    match inner.entries.get(&key) {
                        Some(CacheEntry::Filling(current)) if Arc::ptr_eq(current, &wait_queue) => {
                            None
                        }
                        _ => Some(()),
                    }
                });
                continue;
            }

            let wait_queue = Arc::new(WaitQueue::new());
            inner
                .entries
                .insert(key, CacheEntry::Filling(Arc::clone(&wait_queue)));
            inner.ring.push_back(key);
            break wait_queue;
        };

        // This call now owns the key's fill; a failure below must remove the
        // entry and wake waiters.
        let mut guard = FillGuard {
            cache: self,
            key,
            published: false,
        };

        let decoded_bytes = read_decoded_block(
            image,
            decompressor,
            key,
            stored_len,
            is_uncompressed,
            expected,
        )?;

        let block = Arc::new(CachedBlock { key, decoded_bytes });
        {
            let mut inner = self.inner.lock();
            inner.entries.insert(
                key,
                CacheEntry::Ready {
                    block: Arc::clone(&block),
                    pins: 1,
                    referenced: true,
                },
            );

            // A hit marks the entry referenced; a publication then reclaims by clearing
            // the marks it walks past and taking the first entry neither marked nor pinned.
            if inner.ring.len() > CACHED_BLOCK_LIMIT {
                // Walk each key at most once so pinned entries cannot keep the walk turning.
                let walk = inner.ring.len();
                for _ in 0..walk {
                    let Some(candidate) = inner.ring.pop_front() else {
                        break;
                    };
                    let evict = match inner.entries.get_mut(&candidate) {
                        Some(CacheEntry::Ready {
                            pins, referenced, ..
                        }) if *pins == 0 => {
                            if *referenced {
                                *referenced = false;
                                false
                            } else {
                                true
                            }
                        }
                        Some(_) => false,
                        None => continue,
                    };
                    if evict {
                        inner.entries.remove(&candidate);
                        break;
                    }
                    inner.ring.push_back(candidate);
                }
            }
            guard.published = true;
        }
        // Wake after releasing the lock, so a woken caller rechecks and sees the ready entry.
        wait_queue.wake_all();

        Ok(BlockHold { cache: self, block })
    }

    fn release(&self, key: BlockKey) {
        let mut inner = self.inner.lock();
        // A pinned entry is never reclaimed, so the key is still ready here.
        let Some(CacheEntry::Ready { pins, .. }) = inner.entries.get_mut(&key) else {
            unreachable!("a pinned entry stays ready until released");
        };
        debug_assert!(*pins > 0, "a hold goes back at most once");
        *pins -= 1;
    }
}

/// Validates that an uncompressed block matches its expected length and image bounds.
pub(super) fn validate_uncompressed_exact(
    image: &Image,
    block_position: ImageOffset,
    stored_len: usize,
    expected_len: usize,
) -> Result<()> {
    if stored_len != expected_len {
        return Err(errno!(
            EIO,
            "the uncompressed block's length differs from its expected length"
        ));
    }
    image.check_range(block_position, stored_len)?;
    Ok(())
}

/// Reads and decodes one stored block whose decoded length must match its key's expected length.
pub(super) fn read_decoded_exact(
    image: &Image,
    decompressor: &Decompressor,
    key: BlockKey,
    stored_len: usize,
    is_uncompressed: bool,
) -> Result<Vec<u8>> {
    read_decoded_block(
        image,
        decompressor,
        key,
        stored_len,
        is_uncompressed,
        ExpectedLength::Exact,
    )
}

/// Reads and decodes one stored block outside the cache lock.
fn read_decoded_block(
    image: &Image,
    decompressor: &Decompressor,
    key: BlockKey,
    stored_len: usize,
    is_uncompressed: bool,
    expected: ExpectedLength,
) -> Result<Vec<u8>> {
    debug_assert!(stored_len > 0, "a sparse block has no stored bytes");
    debug_assert!(
        stored_len <= image.super_block().block_size(),
        "a stored block holds no more bytes than the mount's block size"
    );

    if is_uncompressed {
        if matches!(expected, ExpectedLength::Exact) {
            validate_uncompressed_exact(
                image,
                key.block_position(),
                stored_len,
                key.expected_len(),
            )?;
            let mut decoded = vec![0u8; stored_len];
            image.read_exact_at(key.block_position(), &mut decoded)?;
            return Ok(decoded);
        }

        debug_assert!(
            stored_len <= key.expected_len(),
            "an at-most block is no longer than its key's expected length"
        );
        let mut stored = vec![0u8; stored_len];
        image.read_exact_at(key.block_position(), &mut stored)?;
        return Ok(stored);
    }

    // Read into a storage buffer, then decode into an output buffer of the key's
    // expected length; the two must not overlap, so they are separate buffers.
    let mut stored = vec![0u8; stored_len];
    image.read_exact_at(key.block_position(), &mut stored)?;

    let mut decoded = vec![0u8; key.expected_len()];
    let decoded_len = decompressor.decompress(&stored, &mut decoded)?;
    if matches!(expected, ExpectedLength::Exact) {
        if decoded_len != key.expected_len() {
            return Err(errno!(
                EIO,
                "the decompressed block's length differs from its expected length"
            ));
        }
        Ok(decoded)
    } else {
        debug_assert!(
            decoded_len <= key.expected_len(),
            "a block never decodes past its key's expected length"
        );
        // Publish exactly `decoded_len` bytes: the rest of the buffer is zero
        // padding, which a fragment reader would otherwise take for block bytes.
        decoded.truncate(decoded_len);
        Ok(decoded)
    }
}
