// SPDX-License-Identifier: MPL-2.0

//! The mount's index of a large file's block list.
//!
//! A file's block list states one stored length per block, four bytes at a time,
//! so the position of a block is the sum of the lengths of the blocks before it:
//! reaching one block means walking the list from its first entry.
//! A list that spans many metadata blocks therefore costs a walk per block read,
//! and a reader that reads a large file block by block pays that walk each time.
//!
//! This index records a point every so many entries for a few large files.
//! A point is a block number, the position of that block's entry in the list,
//! and the image position the block's data starts at, so a reader that wants a
//! block asks for the closest point at or before it and walks only what lies
//! between the two.
//!
//! An entry states its two positions in different spaces: the list position is
//! stored as a byte offset counted from the inode table and is resolved against
//! the table's own image position when it is read back, while the data position
//! is absolute. That asymmetry is the format's.
//! The index stores numbers and image positions only, never an inode, an image, or
//! a block list, so no slot can prolong the mount's life or close a cycle.
//!
//! A block number reaches the index in one of two units: the caller's, counted in
//! blocks, and the scaled number a slot records, counted in steps of the entries
//! one metadata block holds times the slot's step.
//! Only the entry point divides one by the other, and every parameter below is
//! named for the unit it states, so a walk is never resumed from a point stated in
//! the wrong unit.
//!
//! The index shortens a walk but decides nothing about correctness: every answer
//! it gives can also be found by walking the list.
//! Every way it can decline, whether a target inside the first step, a slot another
//! reader holds, or a position its entry cannot state, costs a walk and nothing
//! else, and none of them is an error.
//! Only the block list of a regular file is indexed; directory content, inode
//! records, the fragment index, and xattr records are found through positions of
//! their own and never consult this module.
//!
//! The slots appear when a file is first indexed and not before, so a mount that
//! reads only small files never pays for them.
//!
//! A slot also records the block list it indexes: its block count, the position of
//! its first entry, and the image position of its first data block.
//! A slot serves only a record with the same inode number and the same block list,
//! so two records that share an inode number never read each other's points.
//!
//! # Locking
//!
//! One mutex per mount guards the slot headers: which file and which block list
//! each slot belongs to, whether one is held, where its first point begins, its
//! step, and the rotation pointer that chooses the slot a new file takes.
//! It is held to search the slots, to mark one, and to return it, and it is
//! released before the block list is read.
//!
//! One mutex per slot guards that slot's points and the count of them.
//! It does not keep two writers apart, since a held slot has one writer by
//! construction; it is where safe Rust keeps the mutable access that the held
//! marker grants. It is held to copy a point or to record one, and never while the
//! block list is read.
//!
//! The two are never held together, and no step takes one while holding the other:
//! taking a slot that already serves the same file and block list keeps its points
//! and only marks it held; a newly assigned slot writes its header under the mount's
//! lock, releases that lock, and then empties the points under the slot's lock,
//! which no search can observe because the slot is already marked held; returning a
//! slot reads the point count under the slot's lock, releases it, and then clears
//! the held mark under the mount's lock, clearing the header only when the slot
//! holds no point.
//! A hold copies the header values it needs and takes a handle to the points while
//! the header is in hand, so no later step reaches for a slot through the mount's
//! lock.

#![short_vis_path::add(squashfs)]

use super::{
    super::format::{
        block::{BlockListEntry, METADATA_BLOCK_SIZE},
        superblock::ImageOffset,
    },
    decompress::Decompressor,
    image::Image,
    metadata::{MetadataReader, MetadataRef},
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

/// Users: MetaIndex::skip.
const ITEMS_PER_METADATA_BLOCK: usize = METADATA_BLOCK_SIZE / BlockListEntry::SIZE;

/// Users: MetaIndex::skip, MetaIndexClaim::push.
const ENTRIES_PER_SLOT: usize = 127;

/// Users: MetaIndexState, MetaIndex::acquire.
const SLOT_COUNT: usize = 8;

/// Users: MetaIndex::skip.
const MAX_SKIP: usize = 7;

/// Owner: fs::Squashfs. Users: inode::read_page_async.
pub(in squashfs) struct MetaIndex {
    /// Owner: MetaIndex. Users: MetaEntry::record, position.
    inode_table_start: ImageOffset,
    /// Owner: MetaIndex. Users: MetaIndex::position, acquire.
    state: Mutex<MetaIndexState>,
}

impl MetaIndex {
    /// Caller: fs::Squashfs::open. Callee: none.
    pub(in squashfs) fn new(inode_table_start: ImageOffset) -> Self {
        Self {
            inode_table_start,
            state: Mutex::new(MetaIndexState {
                slots: None,
                next: 0,
            }),
        }
    }

    /// Caller: inode::read_page_async. Callee: MetaIndex::acquire, MetaIndexClaim::fill,
    /// MetaIndex::skip.
    pub(in squashfs) fn position(
        &self,
        inode_number: u32,
        block_list: &BlockListStart,
        target_block: usize,
        image: &Image,
        cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<Option<MetaIndexPosition>> {
        if target_block >= block_list.block_count() {
            return Ok(None);
        }

        let skip = Self::skip(block_list.block_count());
        let step = skip * ITEMS_PER_METADATA_BLOCK;
        let scaled_target = target_block / step;
        // A target inside the first step has no point before it to resume from.
        if scaled_target == 0 {
            return Ok(None);
        }

        let mut from: Option<MetaIndexPosition> = None;
        loop {
            let lower_scaled = match from {
                Some(point) => point.data_block_index() / step + 1,
                None => 1,
            };
            let Some(claim) =
                self.acquire(inode_number, block_list, lower_scaled, scaled_target, skip)
            else {
                return Ok(from);
            };
            let Some(point) =
                claim.fill(block_list, from, target_block, image, cache, decompressor)?
            else {
                return Ok(from);
            };

            if point.data_block_index() / step == scaled_target {
                return Ok(Some(point));
            }
            if from.is_some_and(|last| point.data_block_index() <= last.data_block_index()) {
                return Ok(from);
            }
            from = Some(point);
        }
    }

    /// Caller: MetaIndex::position. Callee: none.
    fn skip(blocks: usize) -> usize {
        // min(MAX_SKIP, blocks / ((ENTRIES_PER_SLOT + 1) * ITEMS_PER_METADATA_BLOCK) + 1);
        // the divisor counts one point more than a slot holds.
        (blocks / ((ENTRIES_PER_SLOT + 1) * ITEMS_PER_METADATA_BLOCK) + 1).min(MAX_SKIP)
    }

    /// Caller: MetaIndex::position. Callee: MetaIndexState::locate.
    fn acquire(
        &self,
        inode_number: u32,
        block_list: &BlockListStart,
        lower_scaled: usize,
        scaled_target: usize,
        skip: usize,
    ) -> Option<MetaIndexClaim<'_>> {
        let mut state = self.state.lock();
        if state.slots.is_none() {
            state.slots = Some(Box::new(core::array::from_fn(|_| MetaSlot::new())));
        }

        let matched = state.locate(inode_number, block_list, lower_scaled, scaled_target);
        let index = match matched {
            Some(index) => index,
            None => {
                let index = {
                    let slots = state.slots.as_ref().expect("the slots were just allocated");
                    (0..SLOT_COUNT)
                        .map(|offset| (state.next + offset) % SLOT_COUNT)
                        .find(|&candidate| !slots[candidate].locked)?
                };
                state.next = (index + 1) % SLOT_COUNT;
                index
            }
        };

        let slot = &mut state.slots.as_mut().expect("the slots were just allocated")[index];
        let fresh = matched.is_none();
        slot.inode_number = inode_number;
        slot.locked = true;
        if fresh {
            slot.first_scaled_block = lower_scaled;
            slot.skip = skip;
            slot.block_count = block_list.block_count();
            slot.block_list_position = block_list.block_list_position();
            slot.data_block_start = block_list.data_block_start();
        }
        let claim_skip = slot.skip;
        let first_scaled_block = slot.first_scaled_block;
        let points = Arc::clone(&slot.points);
        drop(state);

        // Emptying the points is unobservable once the slot is held: no search sees it.
        if fresh {
            points.lock().entries = 0;
        }

        Some(MetaIndexClaim {
            index: self,
            slot: index,
            points,
            skip: claim_skip,
            first_scaled_block,
        })
    }
}

/// Owner: MetaIndex. Users: MetaIndex::position, acquire.
struct MetaIndexState {
    /// Owner: MetaIndexState. Users: acquire, locate.
    slots: Option<Box<[MetaSlot; SLOT_COUNT]>>,
    /// Owner: MetaIndexState. Users: acquire.
    next: usize,
}

impl MetaIndexState {
    /// Caller: MetaIndex::acquire. Callee: none.
    fn locate(
        &self,
        inode_number: u32,
        block_list: &BlockListStart,
        lower_scaled: usize,
        scaled_target: usize,
    ) -> Option<usize> {
        let slots = self.slots.as_ref()?;
        let mut found = None;
        let mut latest = 0;
        for (index, slot) in slots.iter().enumerate() {
            if slot.locked
                || slot.inode_number != inode_number
                || slot.block_count != block_list.block_count()
                || slot.block_list_position != block_list.block_list_position()
                || slot.data_block_start != block_list.data_block_start()
            {
                continue;
            }
            if slot.first_scaled_block < lower_scaled || slot.first_scaled_block > scaled_target {
                continue;
            }
            if scaled_target - slot.first_scaled_block >= ENTRIES_PER_SLOT {
                continue;
            }
            if found.is_none() || slot.first_scaled_block >= latest {
                found = Some(index);
                latest = slot.first_scaled_block;
            }
        }
        found
    }
}

/// Owner: MetaIndexState. Users: acquire, locate, MetaIndexClaim.
struct MetaSlot {
    /// Owner: MetaSlot. Users: locate, MetaIndexClaim::release.
    inode_number: u32,
    /// Owner: MetaSlot. Users: locate.
    first_scaled_block: usize,
    /// Owner: MetaSlot. Users: MetaIndexClaim::push, fill.
    skip: usize,
    /// Owner: MetaSlot. Users: locate, acquire, MetaIndexClaim::release.
    locked: bool,
    /// Hold the number of blocks in the indexed list.
    block_count: usize,
    /// Hold the position of the indexed list's first entry.
    block_list_position: MetadataRef,
    /// Hold the image position of the indexed list's first data block.
    data_block_start: ImageOffset,
    /// Owner: MetaSlot. Users: MetaIndexClaim::push, fill, release.
    points: Arc<Mutex<MetaSlotPoints>>,
}

impl MetaSlot {
    /// Returns a slot that belongs to no file and holds no point.
    fn new() -> Self {
        Self {
            inode_number: 0,
            first_scaled_block: 0,
            skip: 0,
            locked: false,
            block_count: 0,
            block_list_position: MetadataRef::new(0, 0)
                .expect("a zero in-block offset is inside a metadata block"),
            data_block_start: 0,
            points: Arc::new(Mutex::new(MetaSlotPoints {
                entries: 0,
                points: core::array::from_fn(|_| MetaEntry {
                    data_block_start: 0,
                    inode_table_offset: 0,
                    in_block_offset: 0,
                }),
            })),
        }
    }
}

/// Produced by: MetaIndex::acquire. Users: MetaIndexClaim::push, fill, release.
struct MetaSlotPoints {
    /// Owner: MetaSlotPoints. Users: MetaIndexClaim::push, fill, release.
    entries: usize,
    /// Owner: MetaSlotPoints. Users: MetaIndexClaim::push, fill.
    points: [MetaEntry; ENTRIES_PER_SLOT],
}

/// Produced by: MetaEntry::record. Users: MetaIndexClaim::push, fill.
struct MetaEntry {
    /// Owner: MetaEntry. Users: MetaIndexClaim::fill.
    data_block_start: ImageOffset,
    /// Owner: MetaEntry. Users: MetaEntry::position.
    inode_table_offset: u32,
    /// Owner: MetaEntry. Users: MetaEntry::position.
    in_block_offset: u16,
}

impl MetaEntry {
    /// Caller: MetaIndexClaim::fill, MetaIndexClaim::push. Callee: MetadataRef::block_position.
    fn record(
        position: MetadataRef,
        data_block_start: ImageOffset,
        inode_table_start: ImageOffset,
    ) -> Option<Self> {
        debug_assert!(position.block_position() >= inode_table_start);
        let inode_table_offset = position.block_position().checked_sub(inode_table_start)?;
        let inode_table_offset = u32::try_from(inode_table_offset).ok()?;
        let in_block_offset = u16::try_from(position.in_block_offset()).ok()?;
        Some(Self {
            data_block_start,
            inode_table_offset,
            in_block_offset,
        })
    }

    /// Caller: MetaIndexClaim::fill. Callee: MetadataRef::from_table_offset.
    fn position(&self, inode_table_start: ImageOffset) -> MetadataRef {
        MetadataRef::from_table_offset(
            self.inode_table_offset,
            self.in_block_offset,
            inode_table_start,
        )
        .expect("a recorded point lies inside the inode table")
    }
}

/// Produced by: MetaIndex::position, MetaIndexClaim::fill. Users: BlockListCursor::new.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct MetaIndexPosition {
    /// Owner: MetaIndexPosition. Users: data_block_index.
    data_block_index: usize,
    /// Owner: MetaIndexPosition. Users: block_list_position.
    block_list_position: MetadataRef,
    /// Owner: MetaIndexPosition. Users: data_block_start.
    data_block_start: ImageOffset,
}

impl MetaIndexPosition {
    /// Caller: BlockListCursor::new. Callee: none.
    pub(in squashfs) fn data_block_index(&self) -> usize {
        self.data_block_index
    }

    /// Caller: BlockListCursor::new. Callee: none.
    pub(in squashfs) fn block_list_position(&self) -> MetadataRef {
        self.block_list_position
    }

    /// Caller: BlockListCursor::new. Callee: none.
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }
}

/// Produced by: BlockListStart::new. Users: MetaIndex::position, BlockListCursor::new.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct BlockListStart {
    /// Owner: BlockListStart. Users: block_count.
    block_count: usize,
    /// Owner: BlockListStart. Users: block_list_position.
    block_list_position: MetadataRef,
    /// Owner: BlockListStart. Users: data_block_start.
    data_block_start: ImageOffset,
}

impl BlockListStart {
    /// Caller: inode::read_page_async. Callee: none.
    pub(in squashfs) fn new(
        block_count: usize,
        block_list_position: MetadataRef,
        data_block_start: ImageOffset,
    ) -> Self {
        Self {
            block_count,
            block_list_position,
            data_block_start,
        }
    }

    /// Caller: MetaIndex::position, BlockListCursor::new. Callee: none.
    pub(in squashfs) fn block_count(&self) -> usize {
        self.block_count
    }

    /// Caller: MetaIndex::position, BlockListCursor::new. Callee: none.
    pub(in squashfs) fn block_list_position(&self) -> MetadataRef {
        self.block_list_position
    }

    /// Caller: MetaIndex::position, BlockListCursor::new. Callee: none.
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }
}

/// Produced by: MetaIndex::acquire. Users: MetaIndex::position.
struct MetaIndexClaim<'a> {
    /// Owner: MetaIndexClaim. Users: MetaEntry::record, push.
    index: &'a MetaIndex,
    /// Owner: MetaIndexClaim. Users: MetaIndexClaim::release.
    slot: usize,
    /// Owner: MetaIndexClaim. Users: push, fill.
    points: Arc<Mutex<MetaSlotPoints>>,
    /// Owner: MetaIndexClaim. Users: fill.
    skip: usize,
    /// Hold the scaled block number of the slot's first point.
    first_scaled_block: usize,
}

impl MetaIndexClaim<'_> {
    /// Caller: MetaIndexClaim::fill. Callee: MetaEntry::record.
    fn push(&self, point: &MetaIndexPosition) -> bool {
        let Some(entry) = MetaEntry::record(
            point.block_list_position(),
            point.data_block_start(),
            self.index.inode_table_start,
        ) else {
            return false;
        };

        let mut points = self.points.lock();
        if points.entries == ENTRIES_PER_SLOT {
            return false;
        }
        let index = points.entries;
        points.points[index] = entry;
        points.entries += 1;
        true
    }

    /// Caller: MetaIndex::position. Callee: MetaEntry::record, position,
    /// MetadataReader::read_exact.
    fn fill(
        &self,
        block_list: &BlockListStart,
        from: Option<MetaIndexPosition>,
        target_block: usize,
        image: &Image,
        cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<Option<MetaIndexPosition>> {
        let step = self.skip * ITEMS_PER_METADATA_BLOCK;
        let scaled_target = target_block / step;
        debug_assert!(self.first_scaled_block <= scaled_target);
        debug_assert!(from.is_none_or(|point| point.data_block_index() / step < scaled_target));

        // The target's point, when this slot recorded it on an earlier fill.
        let stored = {
            let points = self.points.lock();
            let offset = scaled_target.saturating_sub(self.first_scaled_block);
            if self.first_scaled_block <= scaled_target && offset < points.entries {
                let entry = &points.points[offset];
                Some(MetaIndexPosition {
                    data_block_index: scaled_target * step,
                    block_list_position: entry.position(self.index.inode_table_start),
                    data_block_start: entry.data_block_start,
                })
            } else {
                None
            }
        };
        if let Some(point) = stored {
            return Ok(Some(point));
        }

        // Continue from the slot's last point, or from `from` when it has none.
        let (mut scaled, mut data_block_start, block_list_position) = {
            let points = self.points.lock();
            if points.entries > 0 {
                let entry = &points.points[points.entries - 1];
                (
                    self.first_scaled_block + points.entries - 1,
                    entry.data_block_start,
                    entry.position(self.index.inode_table_start),
                )
            } else if let Some(point) = from {
                (
                    point.data_block_index() / step,
                    point.data_block_start(),
                    point.block_list_position(),
                )
            } else {
                (
                    0,
                    block_list.data_block_start(),
                    block_list.block_list_position(),
                )
            }
        };

        // Each turn reads one step of entries and records a point at the block reached.
        let block_size = image.super_block().block_size();
        let mut reader = MetadataReader::new(image, cache, decompressor, block_list_position);
        let mut buffer = vec![0u8; step * BlockListEntry::SIZE];
        let mut entries = self.points.lock().entries;
        let mut point = None;
        while entries < ENTRIES_PER_SLOT && scaled < scaled_target {
            reader.read_exact(&mut buffer)?;
            for word in buffer.as_chunks::<{ BlockListEntry::SIZE }>().0 {
                let entry = BlockListEntry::decode(word).ok_or_else(|| {
                    Error::with_message(Errno::EIO, "the block list entry is invalid")
                })?;
                if entry.stored_len() > block_size {
                    return_errno_with_message!(
                        Errno::EIO,
                        "the block list entry states more bytes than a block holds"
                    );
                }
                data_block_start = data_block_start
                    .checked_add(entry.stored_len() as u64)
                    .ok_or_else(|| {
                        Error::with_message(Errno::EIO, "the data block position overflows")
                    })?;
            }

            scaled += 1;
            let reached = MetaIndexPosition {
                data_block_index: scaled * step,
                block_list_position: reader.position(),
                data_block_start,
            };
            let recorded = self.push(&reached);
            point = Some(reached);
            if !recorded {
                break;
            }
            entries += 1;
        }

        Ok(point)
    }

    /// Caller: MetaIndexClaim::drop. Callee: none.
    fn release(&self) {
        let entries = self.points.lock().entries;
        let mut state = self.index.state.lock();
        let slot = &mut state.slots.as_mut().expect("a claimed slot exists")[self.slot];
        // A slot without a point states nothing any later search can reuse.
        if entries == 0 {
            slot.inode_number = 0;
            slot.first_scaled_block = 0;
            slot.skip = 0;
        }
        slot.locked = false;
    }
}

impl Drop for MetaIndexClaim<'_> {
    fn drop(&mut self) {
        self.release();
    }
}
