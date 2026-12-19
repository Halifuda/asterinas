// SPDX-License-Identifier: MPL-2.0

//! The metadata stream: its cache of decompressed blocks and the reads across them.
//!
//! # The block cache
//!
//! A metadata block is a 2-byte length word plus a payload that decompresses to at most
//! [`METADATA_BLOCK_SIZE`] bytes, addressed by the image position it starts at.
//! The image is read-only, so a decoded block never changes; the cache holds at most eight
//! of them once a burst of concurrent fills has been trimmed back.
//!
//! Concurrent misses for one position share a single fill:
//! one caller reads and decompresses the block while the others wait on that fill's queue,
//! and every waiter wakes when the fill publishes or is abandoned.
//! A failed fill is not cached or shared, so its waiters retry;
//! a published block can still be reclaimed before a waiter resumes,
//! so a key is decoded at most once per fill generation, not once for the mount's lifetime.
//!
//! # The reader
//!
//! A reader starts at one [`MetadataRef`] and keeps the ref it advanced to; a block that
//! runs out continues at the next stored block, with no padding in between.
//! Only this file fetches a block from the cache, so every table reads one through
//! [`MetadataReader`].

#![short_vis_path::add(squashfs)]

use alloc::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    vec::Vec,
};

use ostd::sync::WaitQueue;

use super::{
    super::format::{
        block::{METADATA_BLOCK_SIZE, MetadataBlockHeader},
        metadata_ref::MetadataRef,
        superblock::ImageOffset,
    },
    Image,
    context::ReadContext,
    decompress::Decompressor,
};
use crate::prelude::*;

/// The cache's bound, counted in entries rather than bytes.
///
/// Eight entries of at most [`METADATA_BLOCK_SIZE`] bytes each hold at most 64 KiB, and an
/// entry is always one whole metadata block.
const CACHED_BLOCK_LIMIT: usize = 8;

struct MetadataBlock {
    block_position: ImageOffset,
    decoded_bytes: Vec<u8>,
    /// The image position where the next metadata block starts.
    ///
    /// The stored length is not part of the decoded block, so this position cannot be
    /// recovered after decompression and is recorded instead.
    next_block_position: ImageOffset,
}

impl MetadataBlock {
    /// Reads and decodes the metadata block at `block_position`.
    ///
    /// The constructor receives neither the cache nor a read context,
    /// so a fill cannot reenter metadata reads or the VFS while it reads and decompresses.
    fn load(
        image: &Image,
        block_position: ImageOffset,
        decompressor: &Decompressor,
    ) -> Result<MetadataBlock> {
        let mut header_bytes = [0u8; MetadataBlockHeader::SIZE];
        image.read_exact_at(block_position, &mut header_bytes)?;
        let header = MetadataBlockHeader::decode(&header_bytes)
            .ok_or_else(|| errno!(EIO, "the metadata block header is invalid"))?;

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

        Ok(MetadataBlock {
            block_position,
            decoded_bytes,
            next_block_position,
        })
    }

    fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    fn decoded_bytes(&self) -> &[u8] {
        &self.decoded_bytes
    }

    fn contains_offset(&self, in_block_offset: usize) -> bool {
        in_block_offset < self.decoded_bytes.len()
    }

    /// Returns the image position where the next metadata block starts.
    fn next_block_position(&self) -> ImageOffset {
        self.next_block_position
    }
}

/// One published block and its CLOCK reference mark.
///
/// A true mark grants the entry one sweep of grace: a sweep that reaches it while
/// it is unpinned clears the mark, and only a later visit may drop the entry.
/// A reader holds its own `Arc`, so the sweep drops the entry from the map without
/// freeing bytes the reader still uses.
struct CacheEntry {
    /// The decoded block.
    block: Arc<MetadataBlock>,
    /// The second chance granted by a hit or a publish.
    referenced: bool,
}

/// The published entries, the fills in flight, and the order a sweep visits published entries.
///
/// Every published entry appears in `clock` exactly once, and every key in `clock` maps to
/// a published entry: a publisher inserts and pushes under one lock, and a trim pops a key
/// before removing its entry.
///
/// The `inflight` table holds one fill queue per key and never enters `clock`;
/// a key has either a published block or a fill in flight, never both;
/// a trim ignores `inflight`.
struct CacheInner {
    /// The published entries, by image position.
    blocks: BTreeMap<ImageOffset, CacheEntry>,
    /// The keys in the order a sweep reaches them, oldest first.
    clock: VecDeque<ImageOffset>,
    /// The fill queues in flight, by image position.
    inflight: BTreeMap<ImageOffset, Arc<WaitQueue>>,
}

/// The next action a fetch takes after checking the cache for one key.
enum FetchStep {
    /// A published block, together with the blocks a trim reclaimed for it.
    Hit(Arc<MetadataBlock>, Vec<Arc<MetadataBlock>>),
    /// A fill already in flight for the key.
    Wait(Arc<WaitQueue>),
    /// A newly inserted fill queue the caller owns.
    Fill(Arc<WaitQueue>),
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
                inflight: BTreeMap::new(),
            }),
        }
    }

    /// Returns the block at `block_position`, sharing one fill with concurrent callers of the key.
    fn fetch(
        &self,
        image: &Image,
        block_position: ImageOffset,
        decompressor: &Decompressor,
    ) -> Result<Arc<MetadataBlock>> {
        loop {
            match self.next_step(block_position) {
                FetchStep::Hit(block, released) => {
                    // Free the reclaimed blocks after the lock is gone.
                    drop(released);
                    return Ok(block);
                }
                FetchStep::Wait(queue) => self.wait_for_change(block_position, &queue),
                FetchStep::Fill(queue) => {
                    return self.fill(block_position, image, decompressor, queue);
                }
            }
        }
    }

    /// Returns the cache action for `block_position`, inserting a fill queue on a miss.
    fn next_step(&self, block_position: ImageOffset) -> FetchStep {
        let mut inner = self.inner.lock();
        if let Some(block) = inner.hit(block_position) {
            let released = inner.trim();
            return FetchStep::Hit(block, released);
        }
        if let Some(queue) = inner.inflight.get(&block_position) {
            return FetchStep::Wait(Arc::clone(queue));
        }
        let queue = Arc::new(WaitQueue::new());
        inner.inflight.insert(block_position, Arc::clone(&queue));
        FetchStep::Fill(queue)
    }

    /// Waits until `queue` is no longer the fill in flight for `block_position`.
    fn wait_for_change(&self, block_position: ImageOffset, queue: &Arc<WaitQueue>) {
        queue.wait_until(|| self.is_fill_replaced(block_position, queue).then_some(()));
    }

    /// Returns whether `queue` is no longer the fill in flight for `block_position`.
    fn is_fill_replaced(&self, block_position: ImageOffset, queue: &Arc<WaitQueue>) -> bool {
        let inner = self.inner.lock();
        !inner
            .inflight
            .get(&block_position)
            .is_some_and(|current| Arc::ptr_eq(current, queue))
    }

    /// Fills the key as its owner and publishes the decoded block.
    fn fill(
        &self,
        block_position: ImageOffset,
        image: &Image,
        decompressor: &Decompressor,
        queue: Arc<WaitQueue>,
    ) -> Result<Arc<MetadataBlock>> {
        let mut guard = FillGuard {
            cache: self,
            key: block_position,
            queue,
            published: false,
        };
        let block = Arc::new(MetadataBlock::load(image, block_position, decompressor)?);
        let (removed, released) = {
            let mut inner = self.inner.lock();
            let is_own = inner
                .inflight
                .get(&block_position)
                .is_some_and(|current| Arc::ptr_eq(current, &guard.queue));
            let removed = if is_own {
                inner.inflight.remove(&block_position)
            } else {
                None
            };
            debug_assert!(is_own, "the fill owner still owns its inflight queue");
            inner.blocks.insert(
                block_position,
                CacheEntry {
                    block: Arc::clone(&block),
                    referenced: true,
                },
            );
            inner.clock.push_back(block_position);
            guard.published = true;
            (removed, inner.trim())
        };
        drop(removed);
        // Free the reclaimed blocks after the lock is gone.
        drop(released);

        Ok(block)
    }
}

/// Removes a failed fill's queue and wakes its waiters when the fill exits.
struct FillGuard<'a> {
    cache: &'a MetadataCache,
    key: ImageOffset,
    queue: Arc<WaitQueue>,
    published: bool,
}

impl Drop for FillGuard<'_> {
    fn drop(&mut self) {
        if !self.published {
            let removed = {
                let mut inner = self.cache.inner.lock();
                let is_own = inner
                    .inflight
                    .get(&self.key)
                    .is_some_and(|current| Arc::ptr_eq(current, &self.queue));
                if is_own {
                    inner.inflight.remove(&self.key)
                } else {
                    None
                }
            };
            // Drop the removed queue outside the cache lock.
            drop(removed);
        }
        // Wake after the lock is gone so waiters can recheck and retry or hit.
        self.queue.wake_all();
    }
}

impl CacheInner {
    /// Returns the block at `key` after marking its entry as referenced.
    fn hit(&mut self, key: ImageOffset) -> Option<Arc<MetadataBlock>> {
        let entry = self.blocks.get_mut(&key)?;
        entry.referenced = true;
        Some(Arc::clone(&entry.block))
    }

    /// Reclaims entries above [`CACHED_BLOCK_LIMIT`], never waiting for a reader.
    ///
    /// Sweeps up to two revolutions: a marked unpinned entry loses its mark,
    /// and a second visit evicts it unless pinned.
    /// Pinned entries have a second strong reference.
    /// Reclaimed blocks return through the value so the caller drops them after the lock.
    fn trim(&mut self) -> Vec<Arc<MetadataBlock>> {
        const REVOLUTIONS: usize = 2;
        let mut released = Vec::new();
        if self.blocks.len() <= CACHED_BLOCK_LIMIT {
            return released;
        }
        // Reserve once: no push below can grow the vector.
        released.reserve(self.blocks.len() - CACHED_BLOCK_LIMIT);

        let mut progressed = false;
        for _ in 0..REVOLUTIONS {
            if self.blocks.len() <= CACHED_BLOCK_LIMIT {
                return released;
            }
            // Walk each key once per revolution so pinned entries cannot keep it going.
            let walk = self.clock.len();
            for _ in 0..walk {
                let Some(candidate) = self.clock.pop_front() else {
                    break;
                };
                let evict = match self.blocks.get_mut(&candidate) {
                    // The entry is removed only after its key is popped; this arm is defensive.
                    None => continue,
                    // A second strong reference means a caller or publisher still holds it.
                    Some(entry) if Arc::strong_count(&entry.block) > 1 => false,
                    Some(entry) if entry.referenced => {
                        entry.referenced = false;
                        progressed = true;
                        false
                    }
                    Some(_) => true,
                };
                if !evict {
                    self.clock.push_back(candidate);
                    continue;
                }
                let entry = self
                    .blocks
                    .remove(&candidate)
                    .expect("the key was just found in the map");
                released.push(entry.block);
                progressed = true;
                if self.blocks.len() <= CACHED_BLOCK_LIMIT {
                    return released;
                }
            }
            // No eviction or cleared mark means the next revolution meets only pinned entries.
            if !progressed {
                break;
            }
        }
        released
    }
}

/// A reader over a metadata stream: it starts at one ref and keeps the ref it advanced to.
pub(in squashfs) struct MetadataReader<'a> {
    context: ReadContext<'a>,
    position: MetadataRef,
}

impl<'a> MetadataReader<'a> {
    pub(in squashfs) fn new(context: ReadContext<'a>, position: MetadataRef) -> Self {
        Self { context, position }
    }

    pub(super) fn position(&self) -> MetadataRef {
        self.position
    }

    pub(super) fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        let mut written = 0;
        self.advance(out.len(), |chunk| {
            out[written..written + chunk.len()].copy_from_slice(chunk);
            written += chunk.len();
        })
    }

    /// Reads a plain `Pod` record from the metadata stream and advances the reader.
    ///
    /// Use this only for plain `Pod` records with no extra format invariants; validated
    /// records such as `SuperBlock`, `FragmentEntry`, and `XattrIdTableHeader` must still
    /// go through their `decode` constructors.
    pub(super) fn read_val<T: Pod>(&mut self) -> Result<T> {
        let mut val = T::new_zeroed();
        self.read_exact(val.as_mut_bytes())?;
        Ok(val)
    }

    /// Skips `len` bytes across metadata blocks without copying their payloads.
    pub(super) fn skip(&mut self, len: usize) -> Result<()> {
        self.advance(len, |_| {})
    }

    /// Reads a span that lies inside one metadata block.
    ///
    /// A span that starts at or past the decoded bytes, or runs past their end, is `EIO`.
    pub(super) fn read_at(
        context: ReadContext<'_>,
        reference: MetadataRef,
        out: &mut [u8],
    ) -> Result<()> {
        let block = context.metadata_cache().fetch(
            context.image(),
            reference.block_position(),
            context.decompressor(),
        )?;
        let offset = reference.in_block_offset();
        let decoded = block.decoded_bytes();
        if offset >= decoded.len() || out.len() > decoded.len() - offset {
            return Err(errno!(EIO, "the metadata span is past its block"));
        }

        out.copy_from_slice(&decoded[offset..offset + out.len()]);
        Ok(())
    }

    /// Returns whether the bytes a reference names can be read.
    ///
    /// A fetch that fails is `false` rather than an error, since a directory index that
    /// points nowhere only declines to serve the seek.
    pub(super) fn contains(context: ReadContext<'_>, reference: MetadataRef) -> bool {
        context
            .metadata_cache()
            .fetch(
                context.image(),
                reference.block_position(),
                context.decompressor(),
            )
            .is_ok_and(|block| block.contains_offset(reference.in_block_offset()))
    }

    /// Advances the reader by `remaining` bytes, passing each block's slice to `on_chunk_fn`.
    fn advance(&mut self, mut remaining: usize, mut on_chunk_fn: impl FnMut(&[u8])) -> Result<()> {
        // A block that runs out continues at the next stored block; there is no padding.
        while remaining > 0 {
            let block = self.context.metadata_cache().fetch(
                self.context.image(),
                self.position.block_position(),
                self.context.decompressor(),
            )?;
            let offset = self.position.in_block_offset();
            if !block.contains_offset(offset) {
                return Err(errno!(EIO, "the metadata offset is past its block"));
            }

            let decoded = block.decoded_bytes();
            let take = (decoded.len() - offset).min(remaining);
            on_chunk_fn(&decoded[offset..offset + take]);
            remaining -= take;

            self.position = if offset + take == decoded.len() {
                MetadataRef::new(block.next_block_position(), 0)
                    .expect("a metadata block starts at offset zero")
            } else {
                MetadataRef::new(block.block_position(), offset + take)
                    .expect("an offset below the decoded length is below the metadata block size")
            };
        }

        Ok(())
    }
}
