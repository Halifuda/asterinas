// SPDX-License-Identifier: MPL-2.0

//! Walking a directory's content into entries.
//!
//! A directory's content is a byte range of the directory table,
//! opened with a run header and holding entries back to back.
//! The range starts at the position the directory inode states,
//! resolved against the directory table's image position,
//! and its length is the inode's record of it,
//! and the walk ends there rather than at a terminator,
//! so a truncated image shows up as a walk that cannot finish a record.
//! An index may move that start forward to a later run;
//! the reported positions still count the same three bytes for `.` and `..`.
//!
//! Two numbering schemes meet here.
//! A directory's content counts the three bytes that `.` and `..` would occupy,
//! so the position a listing reports for an entry is the bytes consumed from the image plus three,
//! and an offset of zero or one is not a byte of any entry.
//! This module keeps the walk in the reported numbering,
//! because that is what a caller hands back to resume it.

#![short_vis_path::add(squashfs)]

use alloc::string::String;

use super::{
    super::format::{
        block::METADATA_BLOCK_SIZE,
        dir::{
            DirEntryHeader, DirHeader, DirIndexEntryHeader, MAX_ENTRIES_PER_HEADER, MAX_NAME_LEN,
        },
        inode::{DirInode, InodeKind, InodeRef, LDirInode},
    },
    decompress::Decompressor,
    image::Image,
    metadata::{MetadataReader, MetadataRef},
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

/// Bound the entry types the directory table defines, zero meaning unknown.
const MAX_ENTRY_TYPE: u16 = 7;

/// Produced by: DirCursor::next_entry. Users: SquashfsInode::lookup_impl, readdir_impl.
pub(in squashfs) struct DirEntry {
    inode_ref: InodeRef,
    inode_number: u64,
    kind: Option<InodeKind>,
    name: String,
}

impl DirEntry {
    /// Caller: SquashfsInode::lookup_impl. Callee: none.
    pub(in squashfs) fn inode_ref(&self) -> InodeRef {
        self.inode_ref
    }

    /// Caller: SquashfsInode::lookup_impl, readdir_impl. Callee: none.
    pub(in squashfs) fn inode_number(&self) -> u64 {
        self.inode_number
    }

    /// Caller: SquashfsInode::lookup_impl, readdir_impl. Callee: none.
    pub(in squashfs) fn kind(&self) -> Option<InodeKind> {
        self.kind
    }

    /// Caller: SquashfsInode::lookup_impl, readdir_impl. Callee: none.
    pub(in squashfs) fn name(&self) -> &str {
        &self.name
    }
}

/// Hold the reader a walk serves and how it treats a damaged directory stream.
#[derive(Clone, Copy)]
pub(in squashfs) enum DirWalkMode {
    /// Report a damaged stream as `EIO`.
    Lookup,
    /// End the listing at a damaged stream without an error.
    Readdir,
}

/// Produced by: DirCursor::new. Users: SquashfsInode::lookup_impl, readdir_impl.
pub(in squashfs) struct DirCursor<'a> {
    reader: MetadataReader<'a>,
    remaining: usize,
    consumed: usize,
    /// Resume the walk after entries that end at or before this external offset.
    resume_at: usize,
    /// Hold how the walk reports a damaged stream.
    mode: DirWalkMode,
    /// Hold the run whose entries are still being walked, if a run is open.
    run_header: Option<DirHeader>,
    /// Count the entries of the open run that have not been read yet.
    run_entries_left: u32,
    /// Bound the inode numbers an entry may name.
    inodes: u32,
}

impl<'a> DirCursor<'a> {
    /// Caller: SquashfsInode::lookup_impl, readdir_impl. Callee: DirHeader::decode,
    /// MetadataRef::from_table_offset, MetadataReader::new.
    pub(in squashfs) fn new(
        image: &'a Image,
        cache: &'a MetadataCache,
        decompressor: &'a Decompressor,
        inode: &DirInode,
        start: usize,
        mode: DirWalkMode,
    ) -> Result<Self> {
        let position = MetadataRef::from_table_offset(
            inode.directory_table_offset(),
            inode.in_block_offset(),
            image.super_block().directory_table_start(),
        )
        .ok_or_else(|| {
            Error::with_message(
                Errno::EIO,
                "the directory offset is past its metadata block",
            )
        })?;
        let content_len = usize::from(inode.stored_size_plus_dot_entries()).saturating_sub(3);

        Ok(Self {
            reader: MetadataReader::new(image, cache, decompressor, position),
            remaining: content_len,
            consumed: 0,
            resume_at: start,
            mode,
            run_header: None,
            run_entries_left: 0,
            inodes: image.super_block().inodes(),
        })
    }

    /// Returns a cursor that starts at the run the directory index selects.
    pub(in squashfs) fn new_indexed(
        image: &'a Image,
        cache: &'a MetadataCache,
        decompressor: &'a Decompressor,
        inode: &LDirInode,
        index_position: MetadataRef,
        start: usize,
        mode: DirWalkMode,
    ) -> Result<Self> {
        let directory_table_start = image.super_block().directory_table_start();
        let directory_position = MetadataRef::from_table_offset(
            inode.directory_table_offset(),
            inode.in_block_offset(),
            directory_table_start,
        )
        .ok_or_else(|| {
            Error::with_message(
                Errno::EIO,
                "the directory offset is past its metadata block",
            )
        })?;
        let content_len = (inode.stored_size_plus_dot_entries() as usize).saturating_sub(3);

        let mut position = directory_position;
        let mut consumed = 0;
        let mut remaining = content_len;
        if start > 3 {
            let target = start - 3;
            let mut reader = MetadataReader::new(image, cache, decompressor, index_position);
            let mut selected: Option<(usize, u32)> = None;
            for _ in 0..usize::from(inode.index_count()) {
                let mut header_bytes = vec![0u8; DirIndexEntryHeader::SIZE];
                if reader.read_exact(&mut header_bytes).is_err() {
                    break;
                }
                let header = DirIndexEntryHeader::decode(&header_bytes)
                    .expect("the index header buffer is exactly its size");
                let name_len = header.name_len();
                if name_len > MAX_NAME_LEN {
                    break;
                }
                let index = header.index() as usize;
                if index > target {
                    break;
                }
                let mut name_bytes = vec![0u8; name_len];
                if reader.read_exact(&mut name_bytes).is_err() {
                    break;
                }
                selected = Some((index, header.start_block()));
            }

            if let Some((index, start_block)) = selected {
                let point = directory_table_start
                    .checked_add(u64::from(start_block))
                    .and_then(|block_position| {
                        let in_block_offset =
                            (index + usize::from(inode.in_block_offset())) % METADATA_BLOCK_SIZE;
                        MetadataRef::new(block_position, in_block_offset)
                    });
                if let Some(point) = point {
                    consumed = index;
                    remaining = content_len.saturating_sub(index);
                    position = point;
                    // A point whose directory data cannot be read ends the walk
                    // instead of failing it: the index declines to serve the seek.
                    if remaining > 0
                        && !cache
                            .fetch(image, point.block_position(), decompressor)
                            .is_ok_and(|block| block.contains_offset(point.in_block_offset()))
                    {
                        remaining = 0;
                    }
                }
            }
        }

        Ok(Self {
            reader: MetadataReader::new(image, cache, decompressor, position),
            remaining,
            consumed,
            resume_at: start,
            mode,
            run_header: None,
            run_entries_left: 0,
            inodes: image.super_block().inodes(),
        })
    }

    /// Returns the walk's answer for a damaged stream: `Ok(None)` for readdir,
    /// `error` for lookup.
    fn on_damage(&self, error: Error) -> Result<Option<DirEntry>> {
        match self.mode {
            DirWalkMode::Lookup => Err(error),
            DirWalkMode::Readdir => Ok(None),
        }
    }

    /// Caller: SquashfsInode::readdir_impl. Callee: MetadataReader::position.
    pub(in squashfs) fn position(&self) -> usize {
        self.consumed + 3
    }

    /// Caller: lookup_impl, readdir_impl. Callee: on_damage, DirHeader::decode,
    /// DirEntryHeader::decode, InodeRef::from_parts, MetadataReader::read_exact,
    /// InodeKind::from_dir_entry_type.
    pub(in squashfs) fn next_entry(&mut self) -> Result<Option<DirEntry>> {
        loop {
            let header = match self.run_header {
                Some(header) => header,
                None => {
                    if self.remaining == 0 {
                        return Ok(None);
                    }
                    if self.remaining < DirHeader::SIZE {
                        return self.on_damage(Error::with_message(
                            Errno::EIO,
                            "the directory content ends inside a run header",
                        ));
                    }

                    let mut header_bytes = vec![0u8; DirHeader::SIZE];
                    if let Err(error) = self.reader.read_exact(&mut header_bytes) {
                        return self.on_damage(error);
                    }
                    self.remaining -= DirHeader::SIZE;
                    self.consumed += DirHeader::SIZE;
                    let header = DirHeader::decode(&header_bytes)
                        .expect("the header buffer is exactly its size");

                    let count = header.entry_count();
                    if count > MAX_ENTRIES_PER_HEADER {
                        return self.on_damage(Error::with_message(
                            Errno::EIO,
                            "the run header covers more entries than the format allows",
                        ));
                    }
                    self.run_header = Some(header);
                    self.run_entries_left = count;
                    header
                }
            };

            if self.remaining < DirEntryHeader::SIZE {
                return self.on_damage(Error::with_message(
                    Errno::EIO,
                    "the directory content ends inside an entry",
                ));
            }

            let mut entry_bytes = vec![0u8; DirEntryHeader::SIZE];
            if let Err(error) = self.reader.read_exact(&mut entry_bytes) {
                return self.on_damage(error);
            }
            self.remaining -= DirEntryHeader::SIZE;
            self.consumed += DirEntryHeader::SIZE;
            let entry_header =
                DirEntryHeader::decode(&entry_bytes).expect("the entry buffer is exactly its size");

            let name_len = entry_header.name_len();
            if name_len > MAX_NAME_LEN {
                return self.on_damage(Error::with_message(
                    Errno::EIO,
                    "the entry name is longer than the format allows",
                ));
            }
            if self.remaining < name_len {
                return self.on_damage(Error::with_message(
                    Errno::EIO,
                    "the directory content ends inside an entry name",
                ));
            }

            let mut name_bytes = vec![0u8; name_len];
            if let Err(error) = self.reader.read_exact(&mut name_bytes) {
                return self.on_damage(error);
            }
            self.remaining -= name_len;
            self.consumed += name_len;

            self.run_entries_left -= 1;
            if self.run_entries_left == 0 {
                self.run_header = None;
            }

            let entry_type = entry_header.entry_type();
            let kind = if entry_type > MAX_ENTRY_TYPE {
                // Only a listing needs the entry's type; a lookup reads the name
                // and the inode reference alone.
                match self.mode {
                    DirWalkMode::Lookup => None,
                    DirWalkMode::Readdir => return Ok(None),
                }
            } else {
                InodeKind::from_dir_entry_type(entry_type)
            };

            if self.position() <= self.resume_at {
                continue;
            }

            let inode_ref = InodeRef::from_parts(
                u64::from(header.inode_table_offset()),
                entry_header.in_block_offset(),
            )
            .expect("a 32-bit table offset fits the 48-bit reference");
            let inode_number = i64::from(header.first_entry_inode_number())
                + i64::from(entry_header.inode_number_delta());
            if inode_number < 1 || inode_number > i64::from(self.inodes) {
                return_errno_with_message!(
                    Errno::EIO,
                    "the entry's inode number is outside the image"
                );
            }
            let inode_number = inode_number as u64;
            let name = String::from_utf8(name_bytes).map_err(|_| {
                Error::with_message(Errno::EIO, "the entry name is not valid UTF-8")
            })?;

            return Ok(Some(DirEntry {
                inode_ref,
                inode_number,
                kind,
                name,
            }));
        }
    }
}
