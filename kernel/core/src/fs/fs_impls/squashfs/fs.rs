// SPDX-License-Identifier: MPL-2.0

//! The Squashfs filesystem: one instance's state and the validation a mount performs.
//!
//! One [`Squashfs`] value is one filesystem instance, built at mount and living as long
//! as it: the opened image, the decompression handle, the metadata and data caches, the
//! block-list index, the id, fragment, and xattr id tables, and the inode cache. Inodes
//! point back at it weakly, so it outlives them and dies with the mount. A mount either
//! yields a whole value or fails.

#![short_vis_path::add(squashfs)]

use alloc::sync::Arc;

use aster_block::BlockDevice;
use device_id::DeviceId;

use super::{
    format::{dir::MAX_NAME_LEN, inode::InodeRef, superblock::SuperBlock},
    fs_type::SQUASHFS_NAME,
    inode::SquashfsInode,
    inode_cache::InodeCache,
    read::{
        data_cache::DataCache,
        decompress::{Decompressor, GZIP_COMPRESSION_ID},
        fragment::FragmentTable,
        id::IdTable,
        image::Image,
        inode_record::InodeRecord,
        meta_index::MetaIndex,
        metadata::{MetadataReader, MetadataRef},
        metadata_cache::MetadataCache,
        xattr_id::XattrIdTable,
    },
};
use crate::{
    fs::vfs::{
        file_system::{FsEventSubscriberStats, FsFlags, SuperBlock as VfsSuperBlock},
        inode::Inode,
    },
    prelude::*,
};

pub(in squashfs) struct Squashfs {
    /// Hold the id of the device the image was opened on.
    device_id: DeviceId,
    image: Image,
    decompressor: Decompressor,
    metadata_cache: MetadataCache,
    data_cache: DataCache,
    meta_index: MetaIndex,
    ids: IdTable,
    fragments: FragmentTable,
    xattrs: Option<XattrIdTable>,
    root: InodeRecord,
    inode_cache: InodeCache,
    fs_event_stats: FsEventSubscriberStats,
    self_weak: Weak<Squashfs>,
}

impl Squashfs {
    pub(in squashfs) fn open(device: Arc<dyn BlockDevice>) -> Result<Arc<Self>> {
        let device_id = device.id();
        let image = Image::open(device)?;

        let compression_id = image.super_block().compression_id();
        if compression_id != GZIP_COMPRESSION_ID {
            return_errno_with_message!(Errno::EINVAL, "the compression id is not gzip");
        }

        let decompressor = Decompressor::new(compression_id);
        let metadata_cache = MetadataCache::new();
        let data_cache = DataCache::new(image.super_block().block_size());
        let meta_index = MetaIndex::new(image.super_block().inode_table_start());
        let ids = IdTable::load(&image)?;
        let fragments = FragmentTable::load(&image)?;
        let xattrs = XattrIdTable::load(&image)?;

        let root = Self::read_checked_record_from(
            &image,
            &metadata_cache,
            &decompressor,
            &fragments,
            &ids,
            image.super_block().root_inode(),
        )?;

        Ok(Arc::new_cyclic(|self_weak| Self {
            device_id,
            image,
            decompressor,
            metadata_cache,
            data_cache,
            meta_index,
            ids,
            fragments,
            xattrs,
            root,
            inode_cache: InodeCache::new(),
            fs_event_stats: FsEventSubscriberStats::new(),
            self_weak: self_weak.clone(),
        }))
    }

    /// Reads an inode record from this mount and checks the tables its fields name.
    pub(in squashfs) fn read_checked_record(&self, reference: InodeRef) -> Result<InodeRecord> {
        Self::read_checked_record_from(
            self.image(),
            self.metadata_cache(),
            self.decompressor(),
            self.fragments(),
            self.ids(),
            reference,
        )
    }

    /// The same checked read, for callers that do not hold the mount yet.
    ///
    /// The caller passes every table, so that a record is checked against the mount that
    /// serves it.
    fn read_checked_record_from(
        image: &Image,
        metadata_cache: &MetadataCache,
        decompressor: &Decompressor,
        fragments: &FragmentTable,
        ids: &IdTable,
        reference: InodeRef,
    ) -> Result<InodeRecord> {
        let position =
            MetadataRef::from_inode_ref(reference, image.super_block().inode_table_start())
                .ok_or_else(|| {
                    Error::with_message(
                        Errno::EIO,
                        "the inode reference lies past its metadata block",
                    )
                })?;
        let mut reader = MetadataReader::new(image, metadata_cache, decompressor, position);
        let record = InodeRecord::read(&mut reader, image.super_block())?;
        record.validate_fragment(fragments, image, metadata_cache, decompressor)?;
        let _ = ids.value(
            record.header().uid_index(),
            image,
            metadata_cache,
            decompressor,
        )?;
        let _ = ids.value(
            record.header().gid_index(),
            image,
            metadata_cache,
            decompressor,
        )?;
        Ok(record)
    }

    /// Return the id of the device the image was opened on.
    pub(in squashfs) fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub(in squashfs) fn image(&self) -> &Image {
        &self.image
    }

    pub(in squashfs) fn decompressor(&self) -> &Decompressor {
        &self.decompressor
    }

    pub(in squashfs) fn metadata_cache(&self) -> &MetadataCache {
        &self.metadata_cache
    }

    pub(in squashfs) fn data_cache(&self) -> &DataCache {
        &self.data_cache
    }

    pub(in squashfs) fn meta_index(&self) -> &MetaIndex {
        &self.meta_index
    }

    pub(in squashfs) fn ids(&self) -> &IdTable {
        &self.ids
    }

    /// Return the mount's fragment table.
    pub(in squashfs) fn fragments(&self) -> &FragmentTable {
        &self.fragments
    }

    /// Returns the mount's xattr id table, or `None` when the image states none.
    pub(in squashfs) fn xattrs(&self) -> Option<&XattrIdTable> {
        self.xattrs.as_ref()
    }

    pub(in squashfs) fn inode_cache(&self) -> &InodeCache {
        &self.inode_cache
    }

    pub(in squashfs) fn fs_event_stats_impl(&self) -> &FsEventSubscriberStats {
        &self.fs_event_stats
    }

    pub(in squashfs) fn name_impl(&self) -> &'static str {
        SQUASHFS_NAME
    }

    pub(in squashfs) fn sync_impl(&self) -> Result<()> {
        Ok(())
    }

    pub(in squashfs) fn root_inode_impl(&self) -> Arc<dyn Inode> {
        let inode_number = self.root.inode_number();
        if let Some(inode) = self.inode_cache.lookup(inode_number) {
            return inode;
        }

        let record = self.root.clone();
        let fs = self.self_weak.clone();
        let inode = Arc::new_cyclic(|self_weak| {
            SquashfsInode::new(record, fs, self_weak)
                .expect("the root inode's page cache could not be allocated")
        });
        self.inode_cache.insert(inode_number, inode)
    }

    pub(in squashfs) fn super_block_impl(&self) -> VfsSuperBlock {
        let super_block = self.image.super_block();
        let block_size = super_block.block_size();
        let mut sb = VfsSuperBlock::new(
            u64::from(SuperBlock::MAGIC),
            block_size,
            MAX_NAME_LEN,
            self.device_id(),
        );
        sb.blocks = (super_block.stored_bytes() as usize).div_ceil(block_size);
        sb.files = super_block.inodes() as usize;
        sb
    }

    pub(in squashfs) fn flags_impl(&self) -> FsFlags {
        FsFlags::RDONLY
    }
}
