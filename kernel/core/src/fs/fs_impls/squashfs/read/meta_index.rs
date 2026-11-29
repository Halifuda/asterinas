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
        debug_assert!(
            position.block_position() >= inode_table_start,
            "a point lies at or after the inode table"
        );
        let inode_table_offset = position.block_position() - inode_table_start;
        let inode_table_offset = u32::try_from(inode_table_offset).ok()?;
        let in_block_offset =
            u16::try_from(position.in_block_offset()).expect("an in-block offset is below 8192");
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

/// The path a meta-index lookup takes for one target block inside the list.
///
/// The three labels are the only early decisions `MetaIndex::position` can take
/// before it reads an entry once the target is inside the list; a target past the
/// list is rejected before any slot is consulted.
/// No label can be mistaken for another.
#[cfg(ktest)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MetaIndexPath {
    /// The target lies inside the first step, so no slot is consulted.
    BelowFirstStep,
    /// A slot can be taken, so the walk resumes from its recorded or fresh point.
    Slotted,
    /// Every slot is held, so the walk starts from the list's first entry.
    Exhausted,
}

/// Classify which meta-index path a target block takes, without reading anything.
///
/// Input: the indexed list's `block_list`, a target block inside the list, and the
/// slot table (`state`); an unallocated slot table can still take a slot.
/// The inode number is not an input: it selects a resume point within a slot, not
/// whether a slot can be taken.
/// Output: [`MetaIndexPath::BelowFirstStep`] when the target lies below one step,
/// [`MetaIndexPath::Exhausted`] when every slot is held, and
/// [`MetaIndexPath::Slotted`] otherwise.
///
/// The classification must follow the early decisions of `MetaIndex::position`; the
/// three paths differ only in how far the walk runs, never in the bytes it returns.
/// This seam classifies without reading, so a ktest can label a path before it reads;
/// the block list itself still comes from a synthetic in-memory image.
#[cfg(ktest)]
fn classify_path(
    block_list: &BlockListStart,
    target_block: usize,
    state: &MetaIndexState,
) -> MetaIndexPath {
    debug_assert!(
        target_block < block_list.block_count(),
        "the target lies inside the indexed list"
    );

    let step = MetaIndex::skip(block_list.block_count()) * ITEMS_PER_METADATA_BLOCK;
    if target_block / step == 0 {
        return MetaIndexPath::BelowFirstStep;
    }

    let free = match &state.slots {
        None => true,
        Some(slots) => slots.iter().any(|slot| !slot.locked),
    };
    if free {
        MetaIndexPath::Slotted
    } else {
        MetaIndexPath::Exhausted
    }
}

#[cfg(ktest)]
mod tests {
    use alloc::{sync::Arc, vec::Vec};
    use core::{
        fmt,
        sync::atomic::{AtomicBool, Ordering},
    };

    use aster_block::{
        BlockDevice, BlockDeviceMeta, SECTOR_SIZE,
        bio::{BioEnqueueError, BioStatus, BioType, SubmittedBio},
    };
    use device_id::{DeviceId, MajorId, MinorId};
    use ostd::{
        mm::{FrameAllocOptions, HasSize, PAGE_SIZE, Segment, VmIo, io::util::HasVmReaderWriter},
        prelude::ktest,
        sync::WaitQueue,
    };

    use super::{
        super::{
            super::format::{block::MetadataBlockHeader, superblock::SuperBlock},
            block_list::{BlockListCursor, DataBlockDescriptor},
            data_cache::{BlockKey, DataCache},
            decompress::GZIP_COMPRESSION_ID,
        },
        *,
    };
    use crate::thread::kernel_thread::ThreadOptions;

    /// Hold a block device that serves one zeroed in-memory segment.
    ///
    /// It is 4 KiB per block and 512 bytes per sector, and whatever the test writes
    /// before `Image::open` is what the image reads back.
    /// It blocks the ktest from needing a real device or a mounted filesystem.
    struct MetaIndexMemoryDisk {
        /// Hold the bytes every read and write of this device addresses.
        segment: Segment<()>,
    }

    impl MetaIndexMemoryDisk {
        /// Allocate `block_count` zeroed 4 KiB blocks.
        fn new(block_count: usize) -> Self {
            const DISK_BLOCK_SIZE: usize = 4096;
            let npages = (block_count * DISK_BLOCK_SIZE).div_ceil(PAGE_SIZE);
            let segment = FrameAllocOptions::new()
                .zeroed(true)
                .alloc_segment(npages)
                .expect("the ktest allocates its memory disk");
            Self { segment }
        }
    }

    impl Debug for MetaIndexMemoryDisk {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("MetaIndexMemoryDisk")
                .field("bytes", &self.segment.size())
                .finish()
        }
    }

    impl BlockDevice for MetaIndexMemoryDisk {
        fn enqueue(&self, bio: SubmittedBio) -> core::result::Result<(), BioEnqueueError> {
            let mut device_offset = bio.sid_range().start.to_raw() as usize * SECTOR_SIZE;

            for segment in bio.segments() {
                let io_size = match bio.type_() {
                    BioType::Read => segment
                        .dma_slice()
                        .writer()
                        .expect("a read supplies a writable dma slice")
                        .write(self.segment.reader().skip(device_offset)),
                    BioType::Write => self.segment.writer().skip(device_offset).write(
                        &mut segment
                            .dma_slice()
                            .reader()
                            .expect("a write supplies a readable dma slice"),
                    ),
                    _ => {
                        bio.complete(BioStatus::NotSupported);
                        return Ok(());
                    }
                };
                device_offset += io_size;
            }

            bio.complete(BioStatus::Complete);
            Ok(())
        }

        fn metadata(&self) -> BlockDeviceMeta {
            BlockDeviceMeta {
                max_nr_segments_per_bio: usize::MAX,
                nr_sectors: self.segment.size() / SECTOR_SIZE,
            }
        }

        fn name(&self) -> &str {
            "meta-index-memory-disk"
        }

        fn id(&self) -> DeviceId {
            DeviceId::new(MajorId::new(1), MinorId::new(1))
        }
    }

    /// Hold an opened synthetic image and the size of the block list it states.
    struct MetaIndexImage {
        /// Hold the opened image, which keeps its memory disk alive.
        image: Image,
        /// Hold the number of entries in the stated block list.
        block_count: usize,
        /// Hold the image position where the block list's first entry starts.
        block_list_position: ImageOffset,
        /// Hold the image position of the first data block the list's entries name.
        data_block_start: ImageOffset,
    }

    /// Build an image whose block list holds 2049 entries across two metadata blocks.
    ///
    /// At a 4096-byte block size one step of the index is 2048 entries, so 2049
    /// entries span exactly two 8192-byte metadata blocks.
    /// That makes all three index paths reachable over one image: a target below 2048
    /// takes the below-first-step path, a target at 2048 with a free slot takes the
    /// slotted path, and the same target with all eight slots held takes the
    /// exhausted path.
    /// The image lives on a `MetaIndexMemoryDisk`; the ktest opens it with
    /// `Image::open` and never mounts it.
    fn meta_index_image() -> MetaIndexImage {
        const IMAGE_BLOCK_SIZE: usize = 4096;
        const BLOCK_LIST_ENTRIES: usize = ITEMS_PER_METADATA_BLOCK + 1;

        let write_u16 = |bytes: &mut [u8], pos: usize, value: u16| {
            bytes[pos..pos + 2].copy_from_slice(&value.to_le_bytes());
        };
        let write_u32 = |bytes: &mut [u8], pos: usize, value: u32| {
            bytes[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
        };
        let write_u64 = |bytes: &mut [u8], pos: usize, value: u64| {
            bytes[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
        };

        let block_bytes = (MetadataBlockHeader::SIZE + METADATA_BLOCK_SIZE) as ImageOffset;
        let inode_table_start = IMAGE_BLOCK_SIZE as ImageOffset;
        let second_metadata_start = inode_table_start + block_bytes;
        let data_block_start = second_metadata_start + block_bytes;
        let stored_bytes = data_block_start;

        // The superblock names the inode table at the block list's first metadata block,
        // and the directory table right after the list's two metadata blocks.
        let mut superblock = [0u8; SuperBlock::SIZE];
        write_u32(&mut superblock, 0x00, SuperBlock::MAGIC);
        write_u32(&mut superblock, 0x04, 1);
        write_u32(&mut superblock, 0x08, 0);
        write_u32(&mut superblock, 0x0C, IMAGE_BLOCK_SIZE as u32);
        write_u32(&mut superblock, 0x10, 0);
        write_u16(&mut superblock, 0x14, GZIP_COMPRESSION_ID);
        write_u16(
            &mut superblock,
            0x16,
            (IMAGE_BLOCK_SIZE as u32).trailing_zeros() as u16,
        );
        write_u16(&mut superblock, 0x18, 0);
        write_u16(&mut superblock, 0x1A, 1);
        write_u16(&mut superblock, 0x1C, 4);
        write_u16(&mut superblock, 0x1E, 0);
        write_u64(&mut superblock, 0x20, 0);
        write_u64(&mut superblock, 0x28, stored_bytes);
        write_u64(&mut superblock, 0x30, u64::MAX);
        write_u64(&mut superblock, 0x38, u64::MAX);
        write_u64(&mut superblock, 0x40, inode_table_start);
        write_u64(&mut superblock, 0x48, data_block_start);
        write_u64(&mut superblock, 0x50, u64::MAX);
        write_u64(&mut superblock, 0x58, u64::MAX);

        let mut bytes = vec![0u8; stored_bytes as usize];
        bytes[..SuperBlock::SIZE].copy_from_slice(&superblock);

        // Each metadata block stores its 8192-byte payload uncompressed, back to back.
        let header_word = (1u16 << 15) | METADATA_BLOCK_SIZE as u16;
        for block_start in [inode_table_start, second_metadata_start] {
            let start = block_start as usize;
            bytes[start..start + MetadataBlockHeader::SIZE]
                .copy_from_slice(&header_word.to_le_bytes());
        }

        // Every entry states a distinct stored length, so no path can agree by accident.
        for index in 0..BLOCK_LIST_ENTRIES {
            let (block_start, local_index) = if index < ITEMS_PER_METADATA_BLOCK {
                (inode_table_start, index)
            } else {
                (second_metadata_start, index - ITEMS_PER_METADATA_BLOCK)
            };
            let offset = block_start as usize
                + MetadataBlockHeader::SIZE
                + local_index * BlockListEntry::SIZE;
            bytes[offset..offset + BlockListEntry::SIZE]
                .copy_from_slice(&((index as u32) + 1).to_le_bytes());
        }

        let block_count = bytes.len().div_ceil(IMAGE_BLOCK_SIZE);
        let disk = MetaIndexMemoryDisk::new(block_count);
        disk.segment
            .write_bytes(0, &bytes)
            .expect("the synthetic image fits the memory disk");
        let image = Image::open(Arc::new(disk)).expect("the synthetic image opens");

        MetaIndexImage {
            image,
            block_count: BLOCK_LIST_ENTRIES,
            block_list_position: inode_table_start,
            data_block_start,
        }
    }

    /// Drive one target block through the slotted, exhausted, and below-first-step
    /// paths.
    ///
    /// The three paths must return the same block list entries as a walk from the
    /// list's first entry, and name the same block descriptor. The entries come from a
    /// synthetic image on a `MetaIndexMemoryDisk` (`meta_index_image`), so the test
    /// needs no mount or file on disk, only the image it reads them from.
    #[ktest]
    fn meta_index_three_modes_agree() {
        let fixture = meta_index_image();
        let image = &fixture.image;
        let block_list = BlockListStart::new(
            fixture.block_count,
            MetadataRef::new(fixture.block_list_position, 0)
                .expect("the block list starts inside a metadata block"),
            fixture.data_block_start,
        );
        let cache = MetadataCache::new();
        let decompressor = Decompressor::new(image.super_block().compression_id());
        let index = MetaIndex::new(image.super_block().inode_table_start());
        let block_size = image.super_block().block_size();
        let entry_size = BlockListEntry::SIZE;

        // The baseline: every block list entry, read in order from the first one.
        let mut sequential = vec![0u8; fixture.block_count * entry_size];
        MetadataReader::new(
            image,
            &cache,
            &decompressor,
            block_list.block_list_position(),
        )
        .read_exact(&mut sequential)
        .expect("the synthetic block list spans two metadata blocks");

        let path_at = |target: usize| {
            let state = index.state.lock();
            classify_path(&block_list, target, &state)
        };

        // Read the entries from the point a path resumes at, or from the list's first entry.
        let entries_from = |start: Option<MetaIndexPosition>, target: usize| -> Vec<u8> {
            let (position, skip) = match start {
                Some(point) => {
                    assert_eq!(
                        point.data_block_index(),
                        target,
                        "an index point must name the target block"
                    );
                    (point.block_list_position(), 0)
                }
                None => (block_list.block_list_position(), target),
            };
            let mut reader = MetadataReader::new(image, &cache, &decompressor, position);
            if skip > 0 {
                let mut skipped = vec![0u8; skip * entry_size];
                reader
                    .read_exact(&mut skipped)
                    .expect("the block list reaches the target block");
            }
            let mut bytes = vec![0u8; (fixture.block_count - target) * entry_size];
            reader
                .read_exact(&mut bytes)
                .expect("the block list reaches its end");
            bytes
        };

        // Advance a cursor from `start` to the target block, as the page reader does.
        let descriptor_at = |start: Option<MetaIndexPosition>,
                             target: usize|
         -> DataBlockDescriptor {
            let mut cursor =
                BlockListCursor::new(image, &cache, &decompressor, &block_list, block_size, start);
            let mut current = start.map_or(0, |point| point.data_block_index());
            while current < target {
                cursor
                    .next_block()
                    .expect("the block list reaches the target block")
                    .expect("the target block follows the cursor");
                current += 1;
            }
            cursor
                .next_block()
                .expect("the block list reaches the target block")
                .expect("the target block exists")
        };

        // Below the first step: no slot is consulted and the walk starts at the first entry.
        let below_target = 1000;
        let below_start = index
            .position(1, &block_list, below_target, image, &cache, &decompressor)
            .expect("the below-first-step lookup reads no block list");
        assert_eq!(
            path_at(below_target),
            MetaIndexPath::BelowFirstStep,
            "below-first-step: a target inside the first step must not consult a slot"
        );
        assert!(
            below_start.is_none(),
            "below-first-step: the walk must start at the list's first entry"
        );
        let below_entries = entries_from(below_start, below_target);
        assert_eq!(
            below_entries.as_slice(),
            &sequential[below_target * entry_size..],
            "below-first-step: the returned block list entries differ from an in-order walk"
        );

        // A free slot at one full step: the walk resumes at the target block.
        let slotted_target = ITEMS_PER_METADATA_BLOCK;
        let slotted_start = index
            .position(2, &block_list, slotted_target, image, &cache, &decompressor)
            .expect("the slotted lookup reads the block list")
            .expect("a free slot resumes at the target block");
        assert_eq!(
            path_at(slotted_target),
            MetaIndexPath::Slotted,
            "slotted: a free slot must be taken"
        );
        assert_eq!(
            slotted_start.data_block_index(),
            slotted_target,
            "slotted: the point must name the target block"
        );
        let slotted_entries = entries_from(Some(slotted_start), slotted_target);
        assert_eq!(
            slotted_entries.as_slice(),
            &sequential[slotted_target * entry_size..],
            "slotted: the returned block list entries differ from an in-order walk"
        );
        let baseline = descriptor_at(None, slotted_target);
        let slotted = descriptor_at(Some(slotted_start), slotted_target);
        assert_eq!(
            slotted.data_block_start(),
            baseline.data_block_start(),
            "slotted: the target block's data position differs from an in-order walk"
        );
        assert_eq!(
            slotted.stored_len(),
            baseline.stored_len(),
            "slotted: the target block's stored length differs from an in-order walk"
        );
        assert_eq!(
            slotted.expected_len(),
            baseline.expected_len(),
            "slotted: the target block's expected length differs from an in-order walk"
        );
        assert_eq!(
            slotted.is_uncompressed(),
            baseline.is_uncompressed(),
            "slotted: the target block's compression flag differs from an in-order walk"
        );

        // Every slot held: the walk falls back to the list's first entry.
        let mut held = Vec::new();
        for inode_number in 100..100 + SLOT_COUNT as u32 {
            let claim = index
                .acquire(
                    inode_number,
                    &block_list,
                    1,
                    1,
                    MetaIndex::skip(fixture.block_count),
                )
                .expect("a free slot holds one inode");
            held.push(claim);
        }
        assert_eq!(
            held.len(),
            SLOT_COUNT,
            "exhausted: every slot must be held before the lookup"
        );
        assert_eq!(
            path_at(slotted_target),
            MetaIndexPath::Exhausted,
            "exhausted: a target one step in with every slot held must not take a slot"
        );
        let exhausted_start = index
            .position(
                200,
                &block_list,
                slotted_target,
                image,
                &cache,
                &decompressor,
            )
            .expect("the exhausted lookup reads no block list");
        assert!(
            exhausted_start.is_none(),
            "exhausted: the walk must start at the list's first entry"
        );
        let exhausted_entries = entries_from(exhausted_start, slotted_target);
        assert_eq!(
            exhausted_entries.as_slice(),
            &sequential[slotted_target * entry_size..],
            "exhausted: the returned block list entries differ from an in-order walk"
        );
    }

    /// Fetch one corrupt block with eight concurrent callers through the data cache.
    ///
    /// The last metadata block's payload is not a zlib stream, so every fill fails
    /// with `EIO`. Each caller must return: a failing fill removes the entry and
    /// wakes its waiters, and a woken caller re-reads the entry so it follows the
    /// queue of whichever fill now owns the key.
    #[ktest]
    fn data_cache_failure_wakes_all() {
        const THREADS: usize = 8;
        const BLOCK_SIZE: usize = 4096;
        const STORED_LEN: usize = 4;

        let MetaIndexImage {
            image,
            data_block_start,
            ..
        } = meta_index_image();
        // The block that ends just before the data area is a metadata block, whose
        // first payload bytes are block list entries rather than a zlib stream.
        let bad_block_position = data_block_start - METADATA_BLOCK_SIZE as ImageOffset;
        let image = Arc::new(image);
        let cache = Arc::new(DataCache::new(BLOCK_SIZE));
        let decompressor = Arc::new(Decompressor::new(GZIP_COMPRESSION_ID));
        let key = BlockKey::new(bad_block_position, BLOCK_SIZE);
        let gate = Arc::new(WaitQueue::new());
        let open = Arc::new(AtomicBool::new(false));
        let results = Arc::new(Mutex::new(Vec::new()));

        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let image = Arc::clone(&image);
                let cache = Arc::clone(&cache);
                let decompressor = Arc::clone(&decompressor);
                let gate = Arc::clone(&gate);
                let open = Arc::clone(&open);
                let results = Arc::clone(&results);
                ThreadOptions::new(move || {
                    gate.wait_until(|| open.load(Ordering::Acquire).then_some(()));
                    let result = cache.fetch(&image, &decompressor, key, STORED_LEN, false);
                    results.lock().push(result.err().map(|error| error.error()));
                })
                .spawn()
            })
            .collect();

        open.store(true, Ordering::Release);
        gate.wake_all();
        for thread in threads {
            thread.join();
        }

        let results = results.lock();
        assert_eq!(results.len(), THREADS, "every concurrent fetch must return");
        assert!(
            results
                .iter()
                .all(|result| matches!(result, Some(Errno::EIO))),
            "every concurrent fetch of the corrupt block must fail with EIO"
        );
    }
}
