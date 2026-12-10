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
    reader::{
        DataCache, Decompressor, FragmentTable, GZIP_COMPRESSION_ID, IdTable, Image, InodeRecord,
        MetaIndex, MetadataCache, MetadataReader, MetadataRef, XattrIdTable,
    },
};
use crate::{
    fs::vfs::{
        file_system::{FsEventSubscriberStats, FsFlags, SuperBlock as VfsSuperBlock},
        inode::Inode,
    },
    prelude::*,
};

/// One mounted Squashfs instance: the image and the state every inode shares.
pub(in squashfs) struct Squashfs {
    /// The id of the device the image was opened on.
    device_id: DeviceId,
    /// The opened image, whose superblock bounds every read.
    image: Image,
    /// The handle that inflates stored metadata and data blocks.
    decompressor: Decompressor,
    /// The cache of decoded metadata blocks that every table reader shares.
    metadata_cache: MetadataCache,
    /// The cache of decoded data and fragment blocks.
    data_cache: DataCache,
    /// The index that shortens a long walk through a file's block list.
    meta_index: MetaIndex,
    /// The id table that names owners and groups.
    ids: IdTable,
    /// The fragment table that names fragment blocks.
    fragments: FragmentTable,
    /// The xattr id table, absent when the image states none.
    xattrs: Option<XattrIdTable>,
    /// The decoded root inode record.
    root: InodeRecord,
    /// The cache that keeps one inode object per image record.
    inode_cache: InodeCache,
    /// The VFS event statistics this mount reports.
    fs_event_stats: FsEventSubscriberStats,
    /// The weak self-reference that inodes upgrade to reach the mount.
    self_weak: Weak<Squashfs>,
}

impl Squashfs {
    /// Opens the image and builds the mount.
    ///
    /// The compression id must be gzip, and the tables load before the root inode, whose
    /// record names entries in them: a table that does not load, a root record that does
    /// not decode, and an id or fragment the record names but the tables lack all fail the
    /// mount.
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

    /// Reads an inode record and checks the tables its fields name, taking those tables as
    /// arguments so a mount can use it before the mount value exists.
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

    /// Returns the id of the device the image was opened on.
    pub(in squashfs) fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// Returns the opened image.
    pub(in squashfs) fn image(&self) -> &Image {
        &self.image
    }

    /// Returns the mount's decompressor.
    pub(in squashfs) fn decompressor(&self) -> &Decompressor {
        &self.decompressor
    }

    /// Returns the mount's metadata cache.
    pub(in squashfs) fn metadata_cache(&self) -> &MetadataCache {
        &self.metadata_cache
    }

    /// Returns the mount's data cache.
    pub(in squashfs) fn data_cache(&self) -> &DataCache {
        &self.data_cache
    }

    /// Returns the mount's block-list index.
    pub(in squashfs) fn meta_index(&self) -> &MetaIndex {
        &self.meta_index
    }

    /// Returns the mount's id table.
    pub(in squashfs) fn ids(&self) -> &IdTable {
        &self.ids
    }

    /// Returns the mount's fragment table.
    pub(in squashfs) fn fragments(&self) -> &FragmentTable {
        &self.fragments
    }

    /// Returns the mount's xattr id table, or `None` when the image states none.
    pub(in squashfs) fn xattrs(&self) -> Option<&XattrIdTable> {
        self.xattrs.as_ref()
    }

    /// Returns the mount's inode cache.
    pub(in squashfs) fn inode_cache(&self) -> &InodeCache {
        &self.inode_cache
    }

    /// Returns the mount's filesystem event statistics.
    pub(in squashfs) fn fs_event_stats_impl(&self) -> &FsEventSubscriberStats {
        &self.fs_event_stats
    }

    /// Returns the name the mount was registered under.
    pub(in squashfs) fn name_impl(&self) -> &'static str {
        SQUASHFS_NAME
    }

    /// Succeeds without writing anything, as the image cannot change.
    pub(in squashfs) fn sync_impl(&self) -> Result<()> {
        Ok(())
    }

    /// Returns the root inode, creating and caching it on first use.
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

    /// Reports the superblock fields the VFS reads; `blocks` counts the image's stored bytes
    /// in mount blocks.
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

    /// Reports the mount as read-only.
    pub(in squashfs) fn flags_impl(&self) -> FsFlags {
        FsFlags::RDONLY
    }
}
