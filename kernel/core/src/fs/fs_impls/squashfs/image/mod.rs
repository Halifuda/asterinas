// SPDX-License-Identifier: MPL-2.0

//! Reading an image: its bytes, its metadata stream, and the records built on them.
//!
//! Everything that reads the image lives here; the layer holds no VFS state.
//!
//! This module is also where a mount starts.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`context`] | The mount's read path, borrowed for one call |
//! | [`data`] | The block lists, their decompressed blocks, and the index that shortens a walk |
//! | [`decompress`] | The mount's handle on decompression |
//! | [`metadata`] | The reads that cross metadata block boundaries |
//! | [`metadata_cache`] | The bounded cache of decompressed metadata blocks, reclaimed by CLOCK |
//! | [`tables`] | The five tables, each with the reader that walks it |

#![short_vis_path::add(squashfs)]

use alloc::sync::Arc;

use aster_block::{BlockDevice, SECTOR_SIZE};
use ostd::mm::VmIo;

use super::format::superblock::{ImageOffset, SuperBlock};
use crate::prelude::*;

mod context;
mod data;
mod decompress;
mod metadata;
mod metadata_cache;
mod tables;

pub(super) use self::{
    context::ReadContext,
    data::{
        block_list::{BlockListCursor, DataBlockKind},
        data_cache::DataCache,
        meta_index::{BlockListStart, MetaIndex},
    },
    decompress::Decompressor,
    metadata::MetadataReader,
    metadata_cache::MetadataCache,
    tables::{
        dir::{DOT_ENTRY_OFFSET, DirWalkMode, OWN_ENTRIES_OFFSET},
        fragment::FragmentTable,
        id::IdTable,
        inode_record::{DirBody, InodeBody, InodeRecord, SECTOR_SHIFT},
        xattr::{XattrGroupReader, XattrIdTable, XattrVisibility},
    },
};

/// An opened image: the device, plus the superblock whose stored length bounds every read.
///
/// A Squashfs image is a byte range of a block device, and its superblock names that
/// range's length. Every later read is bounded by that number rather than by the device's
/// size, because a device may hold more than one image.
pub(in squashfs) struct Image {
    device: Arc<dyn BlockDevice>,
    super_block: SuperBlock,
}

impl Image {
    pub(in squashfs) fn open(device: Arc<dyn BlockDevice>) -> Result<Self> {
        // Read the record at position zero first; it states the bound every read obeys.
        let mut bytes = [0u8; size_of::<SuperBlock>()];
        device
            .read(0, &mut VmWriter::from(bytes.as_mut_slice()).to_fallible())
            .map_err(|_| Error::with_message(Errno::EIO, "the superblock could not be read"))?;

        let super_block = SuperBlock::decode(&bytes).ok_or_else(|| {
            Error::with_message(
                Errno::EINVAL,
                "the image does not start with a Squashfs superblock",
            )
        })?;

        let capacity = device.metadata().nr_sectors.saturating_mul(SECTOR_SIZE);
        if super_block.stored_bytes() > capacity as u64 {
            return_errno_with_message!(
                Errno::EINVAL,
                "the image claims more bytes than the device holds"
            );
        }

        Ok(Self {
            device,
            super_block,
        })
    }

    pub(in squashfs) fn super_block(&self) -> &SuperBlock {
        &self.super_block
    }

    pub(super) fn read_exact_at(&self, position: ImageOffset, out: &mut [u8]) -> Result<()> {
        let offset = usize::try_from(position).expect("a 64-bit target holds every image offset");
        let end = position.checked_add(out.len() as u64).ok_or_else(|| {
            Error::with_message(Errno::EIO, "the image read overflows its position")
        })?;
        if end > self.super_block.stored_bytes() {
            return_errno_with_message!(Errno::EIO, "the image read runs past the stored bytes");
        }

        self.device
            .read(offset, &mut VmWriter::from(out).to_fallible())
            .map_err(|_| Error::with_message(Errno::EIO, "the image could not be read"))?;

        Ok(())
    }
}
