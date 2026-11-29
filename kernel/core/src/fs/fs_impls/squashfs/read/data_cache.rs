// SPDX-License-Identifier: MPL-2.0

//! The mount's bounded cache of decompressed data and fragment blocks.
//!
//! A regular file's data block and a fragment block, which carries the tails of
//! several files, are one thing to a reader: an image position, a stored length,
//! and a length the stored bytes decode to.
//! One table therefore serves both kinds under one key space, so a block that
//! several files share is read and decompressed once while its entry stays
//! resident.
//!
//! The image is read-only, so the bytes behind a key never change once they are
//! in hand; the cache decides nothing about correctness and only lowers how often
//! a block is read and decompressed.
//! Without it every page of a block pays for the whole block, and every file
//! whose tail sits in a fragment block pays for the whole fragment block.
//!
//! The cache is bounded and small: eight entries, hence at most eight block
//! sizes of bytes, because no entry holds more than the mount's block size.
//! A block the cache cannot keep is neither an error nor a wait; it is simply
//! read and decompressed again.
//!
//! # Locking
//!
//! One mutex protects the key table, the state of every entry, the pin counts,
//! the reference marks, and the order entries are reclaimed in.
//! It is held for a lookup, for publishing a fill, for taking and returning a
//! pin, and for one reclaim, all of which are short.
//! It is never held while the image is read, while a block is decompressed, or
//! while anything waits.
//!
//! A caller that finds a key being filled waits on the queue of that fill with no
//! lock held, and returns to the lookup each time it wakes, so it sees a publish,
//! a failure, or a newer filler that owns a different queue.
//! The filler changes the entry's state under the lock and wakes the queue after
//! releasing it, in that order, because waking first would let a woken caller see
//! the old state and wait again.
//! The order the mount allows is the block table index's lock, then this cache's
//! lock, then the decompressor's; this module borrows the image and the
//! decompressor only after it has released this lock, so it never holds two
//! locks at once and cannot close a cycle.
//!
//! A pin goes back to the cache when the reader is done with the bytes; that
//! return is the only place a pin count goes down, and it is what makes an entry
//! reclaimable again.

#![short_vis_path::add(squashfs)]

use alloc::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    vec::Vec,
};

use ostd::sync::WaitQueue;

use super::{super::format::superblock::ImageOffset, decompress::Decompressor, image::Image};
use crate::prelude::*;

/// Users: DataCache::fetch.
const CACHED_BLOCK_LIMIT: usize = 8;

/// Produced by: BlockKey::new. Users: DataCache::fetch, release.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(in squashfs) struct BlockKey {
    block_position: ImageOffset,
    expected_len: usize,
}

impl BlockKey {
    /// Caller: DataBlockDescriptor::load. Callee: none.
    pub(in squashfs) fn new(block_position: ImageOffset, expected_len: usize) -> Self {
        debug_assert!(expected_len > 0, "every block states a length of its own");
        Self {
            block_position,
            expected_len,
        }
    }

    /// Caller: DataCache::fetch. Callee: none.
    pub(in squashfs) fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    /// Caller: DataCache::fetch. Callee: none.
    pub(in squashfs) fn expected_len(&self) -> usize {
        self.expected_len
    }
}

/// Produced by: DataCache::fetch. Users: BlockHold::decoded_bytes.
struct CachedBlock {
    key: BlockKey,
    decoded_bytes: Vec<u8>,
}

impl CachedBlock {
    /// Caller: DataCache::fetch. Callee: none.
    fn key(&self) -> BlockKey {
        self.key
    }

    /// Caller: BlockHold::decoded_bytes. Callee: none.
    fn decoded_bytes(&self) -> &[u8] {
        &self.decoded_bytes
    }
}

/// Produced by: DataCache::fetch. Users: DataBlockDescriptor::load, inode::read_page_async.
pub(in squashfs) struct BlockHold<'a> {
    cache: &'a DataCache,
    block: Arc<CachedBlock>,
}

impl BlockHold<'_> {
    /// Caller: inode::read_page_async. Callee: CachedBlock::decoded_bytes.
    pub(in squashfs) fn decoded_bytes(&self) -> &[u8] {
        self.block.decoded_bytes()
    }
}

impl Drop for BlockHold<'_> {
    fn drop(&mut self) {
        self.cache.release(self.block.key());
    }
}

/// Owner: fs::Squashfs. Users: DataBlockDescriptor::load.
pub(in squashfs) struct DataCache {
    block_size: usize,
    inner: Mutex<CacheInner>,
}

/// Owner: DataCache. Users: DataCache::fetch, release.
struct CacheInner {
    entries: BTreeMap<BlockKey, CacheEntry>,
    ring: VecDeque<BlockKey>,
}

/// Owner: CacheInner. Users: DataCache::fetch, release.
enum CacheEntry {
    /// Owner: CacheEntry. Users: DataCache::fetch.
    Filling(Arc<WaitQueue>),
    /// Owner: CacheEntry. Users: DataCache::fetch, release.
    Ready {
        block: Arc<CachedBlock>,
        pins: usize,
        referenced: bool,
    },
}

/// Produced by: DataCache::fetch. Users: FillGuard::drop.
struct FillGuard<'a> {
    /// Owner: FillGuard. Users: Drop::drop.
    cache: &'a DataCache,
    /// Owner: FillGuard. Users: Drop::drop.
    key: BlockKey,
    /// Owner: FillGuard. Users: Drop::drop.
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

/// Select the decoded-length rule a cache fill and a cache hit enforce.
#[derive(Clone, Copy, Debug)]
enum ExpectedLength {
    /// Accept only a block decoded to exactly the key's expected length.
    Exact,
    /// Accept a block not decoded past the key's expected length.
    AtMost,
}

impl DataCache {
    /// Caller: fs::Squashfs::open. Callee: none.
    pub(in squashfs) fn new(block_size: usize) -> Self {
        Self {
            block_size,
            inner: Mutex::new(CacheInner {
                entries: BTreeMap::new(),
                ring: VecDeque::new(),
            }),
        }
    }

    /// Caller: DataBlockDescriptor::load. Callee: Image::read_exact_at, BlockKey::block_position,
    /// expected_len, CachedBlock::key, Decompressor::decompress.
    pub(in squashfs) fn fetch(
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

    /// Fetch a fragment block, whose decoded length may be shorter than the block size.
    ///
    /// The whole block is read and decompressed into a buffer of the mount's block size,
    /// or copied whole when it is stored uncompressed; Squashfs compresses block by block,
    /// so there is no partial decompression and only the decoded length may fall short.
    /// The key's expected length is the mount's block size, so the entry keeps
    /// whatever length the block decoded to; a reader checks its own slice against
    /// that length rather than against the block size.
    /// A zero stored length names no stored block: `fetch` asserts it away, and a
    /// fragment entry that carried one is rejected before it reaches `fetch_fragment`.
    /// Only the decoded-length rule differs from `fetch`; the fill and reclaim path is shared.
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

    /// Fill or hit one key under the decoded-length rule its caller states.
    ///
    /// The hit branch checks the rule too, so a short entry published for a fragment
    /// block can never satisfy an exact-length request.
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
            return_errno_with_message!(
                Errno::EIO,
                "the stored block holds more bytes than the mount's block size"
            );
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
                    return_errno_with_message!(
                        Errno::EIO,
                        "the cached block was decoded to a length other than its expected length"
                    );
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
                // Return to the loop when this fill ends or another filler takes the key;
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

        // Read into a storage buffer, then decode into an output buffer of the key's
        // expected length; the two must not overlap, so they are separate buffers.
        let mut stored = vec![0u8; stored_len];
        image.read_exact_at(key.block_position(), &mut stored)?;

        let decoded_bytes = if is_uncompressed {
            match expected {
                ExpectedLength::Exact => {
                    if stored.len() != key.expected_len() {
                        return_errno_with_message!(
                            Errno::EIO,
                            "the uncompressed block's length differs from its expected length"
                        );
                    }
                    stored
                }
                ExpectedLength::AtMost => {
                    debug_assert!(
                        stored.len() <= key.expected_len(),
                        "an at-most block is no longer than its key's expected length"
                    );
                    stored
                }
            }
        } else {
            let mut decoded = vec![0u8; key.expected_len()];
            let decoded_len = decompressor.decompress(&stored, &mut decoded)?;
            match expected {
                ExpectedLength::Exact => {
                    if decoded_len != key.expected_len() {
                        return_errno_with_message!(
                            Errno::EIO,
                            "the decompressed block's length differs from its expected length"
                        );
                    }
                    decoded
                }
                ExpectedLength::AtMost => {
                    debug_assert!(
                        decoded_len <= key.expected_len(),
                        "a block never decodes past its key's expected length"
                    );
                    // Publish exactly `decoded_len` bytes: the rest of the buffer is zero
                    // padding, which a fragment reader would otherwise take for block bytes.
                    decoded.truncate(decoded_len);
                    decoded
                }
            }
        };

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

    /// Caller: BlockHold::drop. Callee: none.
    fn release(&self, key: BlockKey) {
        let mut inner = self.inner.lock();
        // A pinned entry is never reclaimed, so the key is still ready here.
        if let Some(CacheEntry::Ready { pins, .. }) = inner.entries.get_mut(&key) {
            debug_assert!(*pins > 0, "a hold goes back at most once");
            *pins -= 1;
        }
    }
}
