// SPDX-License-Identifier: MPL-2.0

//! An opened image and the one bound every read of it obeys.
//!
//! A Squashfs image is a byte range of a block device,
//! and its superblock names that range's length.
//! Every later read of the image is bounded by that number rather than by the device's size,
//! because a device may hold more than one image,
//! and bytes past the image belong to whatever follows it.
//!
//! This module is also where a mount starts.

#![short_vis_path::add(squashfs)]

use alloc::sync::Arc;

use aster_block::{BlockDevice, SECTOR_SIZE};
use ostd::mm::VmIo;

use super::super::format::superblock::{ImageOffset, SuperBlock};
use crate::prelude::*;

/// Produced by: Image::open. Users: fs::Squashfs.
pub(in squashfs) struct Image {
    device: Arc<dyn BlockDevice>,
    super_block: SuperBlock,
}

impl Image {
    /// Caller: fs::Squashfs::open. Callee: SuperBlock::decode, Image::read_exact_at.
    pub(in squashfs) fn open(device: Arc<dyn BlockDevice>) -> Result<Self> {
        // Read the record at position zero first; it states the bound every read obeys.
        let mut bytes = vec![0u8; SuperBlock::SIZE];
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

    /// Caller: DirCursor::new, BlockListCursor::new. Callee: none.
    pub(in squashfs) fn super_block(&self) -> &SuperBlock {
        &self.super_block
    }

    /// Caller: Image::open, MetadataCache::fetch, DataCache::fetch, IdTable::load. Callee: none.
    pub(super) fn read_exact_at(&self, position: ImageOffset, out: &mut [u8]) -> Result<()> {
        let offset = usize::try_from(position).map_err(|_| {
            Error::with_message(Errno::EIO, "the image position does not fit in memory")
        })?;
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
