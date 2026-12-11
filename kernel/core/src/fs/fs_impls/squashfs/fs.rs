// SPDX-License-Identifier: MPL-2.0

//! The Squashfs filesystem: one instance's state and the validation a mount performs.
//!
//! One [`Squashfs`] value is one filesystem instance: the opened image, the decompression
//! handle, the metadata and data caches, the block-list index, the id, fragment, and xattr
//! id tables, and the inode cache.

#![short_vis_path::add(squashfs)]

use alloc::sync::Arc;

use aster_block::BlockDevice;
use device_id::DeviceId;

use super::{
    format::{
        dir::MAX_NAME_LEN,
        inode::{InodeKind, InodeRef},
        superblock::SuperBlock,
    },
    fs_type::SQUASHFS_NAME,
    inode::SquashfsInode,
    inode_cache::InodeCache,
    reader::{
        DataCache, Decompressor, FragmentTable, IdTable, Image, InodeRecord, MetaIndex,
        MetadataCache, MetadataReader, ReadContext, XattrIdTable,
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
    /// The opened image; its superblock's `stored_bytes` limits every read.
    image: Image,
    /// The handle that decompresses stored metadata and data blocks.
    decompressor: Decompressor,
    /// The cache of decoded metadata blocks that every table reader shares.
    metadata_cache: MetadataCache,
    /// The cache of decoded data and fragment blocks.
    data_cache: DataCache,
    /// The index that shortens a long walk through a file's block list.
    meta_index: MetaIndex,
    /// The id table that maps owner and group indexes to user and group ids.
    ids: IdTable,
    /// The fragment table that indexes the blocks holding fragment tails.
    fragments: FragmentTable,
    /// The xattr id table, absent when the image states none.
    xattrs: Option<XattrIdTable>,
    /// The decoded root inode record.
    root: InodeRecord,
    /// The cache that keeps one inode object per image record.
    inode_cache: InodeCache,
    fs_event_stats: FsEventSubscriberStats,
    self_weak: Weak<Squashfs>,
}

impl Squashfs {
    /// Opens the image and builds the mount.
    ///
    /// The gzip (id 1) and LZ4 (id 5) compression ids are accepted; any other id fails with
    /// `EINVAL`. An LZ4 image must carry its version-1 compression options block, which the
    /// decompressor validates here. The tables load before the root inode, whose record
    /// refers to entries in them.
    pub(in squashfs) fn open(device: Arc<dyn BlockDevice>) -> Result<Arc<Self>> {
        let device_id = device.id();
        let image = Image::open(device)?;

        let decompressor = Decompressor::new(&image)?;
        let metadata_cache = MetadataCache::new();
        let data_cache = DataCache::new(image.super_block().block_size());
        let meta_index = MetaIndex::new(image.super_block().inode_table_start());
        let ids = IdTable::load(&image)?;
        let fragments = FragmentTable::load(&image)?;
        let xattrs = XattrIdTable::load(&image)?;

        let context = ReadContext::new(&image, &metadata_cache, &decompressor, &data_cache);
        let root = Self::read_checked_record_from(
            context,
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

    /// Reads an inode record from this mount and checks the tables its fields refer to.
    pub(in squashfs) fn read_checked_record(&self, reference: InodeRef) -> Result<InodeRecord> {
        Self::read_checked_record_from(self.read_context(), self.fragments(), self.ids(), reference)
    }

    /// Returns the mount's read path, borrowed from the mount.
    pub(in squashfs) fn read_context(&self) -> ReadContext<'_> {
        ReadContext::new(
            &self.image,
            &self.metadata_cache,
            &self.decompressor,
            &self.data_cache,
        )
    }

    /// Reads an inode record and checks the tables its fields refer to, taking those tables
    /// as arguments so a mount can use it before the mount value exists.
    fn read_checked_record_from(
        context: ReadContext<'_>,
        fragments: &FragmentTable,
        ids: &IdTable,
        reference: InodeRef,
    ) -> Result<InodeRecord> {
        let position = reference
            .to_metadata_ref(context.image().super_block().inode_table_start())
            .ok_or_else(|| {
                Error::with_message(
                    Errno::EIO,
                    "the inode reference lies past its metadata block",
                )
            })?;
        let mut reader = MetadataReader::new(context, position);
        let record = InodeRecord::read(&mut reader, context.image().super_block())?;
        if matches!(record.kind(), InodeKind::File | InodeKind::ExtendedFile) {
            record.file().validate_fragment(fragments, context)?;
        }
        Self::resolve_owner_ids(ids, &record, context)?;
        Ok(record)
    }

    /// Resolves the inode's owner and group indexes; an index past the table fails at stat or
    /// open rather than on first owner lookup.
    fn resolve_owner_ids(
        ids: &IdTable,
        record: &InodeRecord,
        context: ReadContext<'_>,
    ) -> Result<()> {
        let header = record.header();
        ids.value(header.uid_index(), context)?;
        ids.value(header.gid_index(), context)?;
        Ok(())
    }

    /// Returns the id of the device the image was opened on.
    pub(in squashfs) fn device_id(&self) -> DeviceId {
        self.device_id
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
