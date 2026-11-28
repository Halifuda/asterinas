// SPDX-License-Identifier: MPL-2.0

//! The Squashfs filesystem: one instance's state and the validation a mount performs.
//!
//! One [`Squashfs`] value is one filesystem instance,
//! built when it is mounted and living as long as the mount.
//! It holds what is expensive to repeat and impossible to recreate once the image is gone:
//! the opened image, the one decompression handle, the metadata cache,
//! the bounded cache of decompressed data and fragment blocks,
//! the index of large files' block lists,
//! the id table loaded at mount, the fragment table loaded at mount when the image
//! states fragments, the xattr id table loaded at mount when the image states one,
//! the inode cache that keeps one inode per record,
//! and the root inode's record read while validating the image.
//!
//! The value is also the whole of the filesystem's ownership.
//! Inodes point back at it weakly,
//! so it outlives every inode of the instance and dies with the last reference the VFS holds,
//! which is the mount itself.
//! Nothing here holds an inode strongly: the root inode's record is a value,
//! the inode cache keeps its entries weakly,
//! and the VFS keeps the root inode itself.
//!
//! The opened image is the one owner of the device handle and of the validated
//! superblock; the cache it sits beside borrows the image for each fetch instead
//! of keeping a copy.
//! The block list index likewise holds its numbers and the inode table's position,
//! never the image, so it is read through the image the mount owns.
//!
//! # Mount
//!
//! ```text
//! mount(2)
//!   |
//!   v
//! FsType::create -> Squashfs::open
//!   |
//!   +-> Image::open -- read_exact_at(0, 96) --> SuperBlock::decode
//!   |        |                                  length -> magic -> version -> geometry
//!   |        +- stored_bytes <= device length --+
//!   |
//!   +-> Decompressor::new(compression_id)
//!   |        ... side: the gzip backend (miniz_oxide zlib) is bound here
//!   |
//!   +-> MetadataCache::new()         empty
//!   +-> DataCache::new(block_size)   empty (8 entries / 8 x block_size)
//!   +-> MetaIndex::new(inode_table)  no slots
//!   |        ... side: slots are allocated lazily on the first large file
//!   |
//!   +-> IdTable::load(image)         <-- built at every mount
//!   |        +- 8-byte index entries: length / strict increase / gap <= 8192 + 2
//!   |        ... side: value blocks are not preloaded
//!   |
//!   +-> FragmentTable::load(image)   <-- empty when the image states no fragments
//!   |        +- 8-byte index entries: the absolute position of each entry block
//!   |        ... side: entry blocks are read on demand
//!   |
//!   +-> XattrIdTable::load(image)    <-- absent when the image states no table
//!   |        +- 16-byte header + 8-byte index entries: length / order / gap checks
//!   |        ... side: id entry blocks are read on demand
//!   |
//!   +-> InodeRecord::read(root)      <-- resolves the root ref, proves it readable
//!            +- MetadataReader -> MetadataCache (decompress on demand)
//!   |
//!   v
//! Arc<Squashfs> (new_cyclic provides self_weak)
//!   |
//!   v
//! root_inode_impl -> Arc::new_cyclic(SquashfsInode)
//!   |                 ... side: a directory builds no page cache
//!   v
//! InodeCache::insert(root) -> winning instance -> VFS
//!   |
//!   v
//! mount complete
//!   ... side: the export table is not read at mount
//!   ... side: directory content and data blocks stay lazy
//! ```
//!
//! A mount either yields a whole [`Squashfs`] or fails:
//! an image that describes no mountable filesystem is an invalid argument,
//! and a record the mount needs that cannot be read is an I/O error.
//! A root that cannot be read fails the mount rather than the first lookup,
//! because a filesystem whose root cannot be read has nothing to offer.

#![short_vis_path::add(squashfs)]

use alloc::sync::Arc;

use aster_block::BlockDevice;
use device_id::DeviceId;

use super::{
    format::{dir::MAX_NAME_LEN, superblock::SuperBlock},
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

/// Produced by: Squashfs::open. Users: impl_for_vfs, inode::SquashfsInode.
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
    /// Caller: SquashfsType::create. Callee: Image::open, Decompressor::new, MetadataCache::new,
    /// DataCache::new, InodeCache::new, InodeRecord::read, XattrIdTable::load.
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

        let root_ref = MetadataRef::from_inode_ref(
            image.super_block().root_inode(),
            image.super_block().inode_table_start(),
        )
        .ok_or_else(|| {
            Error::with_message(
                Errno::EIO,
                "the root inode reference lies past its metadata block",
            )
        })?;
        let mut reader = MetadataReader::new(&image, &metadata_cache, &decompressor, root_ref);
        let root = InodeRecord::read(&mut reader, image.super_block())?;
        root.validate_fragment(&fragments, &image, &metadata_cache, &decompressor)?;
        let _ = ids.value(
            root.header().uid_index(),
            &image,
            &metadata_cache,
            &decompressor,
        )?;
        let _ = ids.value(
            root.header().gid_index(),
            &image,
            &metadata_cache,
            &decompressor,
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

    /// Return the id of the device the image was opened on.
    pub(in squashfs) fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// Caller: inode::SquashfsInode::read_page_async. Callee: none.
    pub(in squashfs) fn image(&self) -> &Image {
        &self.image
    }

    /// Caller: inode::SquashfsInode::read_page_async, lookup_impl, readdir_impl,
    /// metadata_impl. Callee: none.
    pub(in squashfs) fn decompressor(&self) -> &Decompressor {
        &self.decompressor
    }

    /// Caller: inode::SquashfsInode::read_page_async, lookup_impl, readdir_impl,
    /// metadata_impl. Callee: none.
    pub(in squashfs) fn metadata_cache(&self) -> &MetadataCache {
        &self.metadata_cache
    }

    /// Caller: read::block_list::DataBlockDescriptor::load. Callee: none.
    pub(in squashfs) fn data_cache(&self) -> &DataCache {
        &self.data_cache
    }

    /// Caller: inode::SquashfsInode::read_page_async. Callee: none.
    pub(in squashfs) fn meta_index(&self) -> &MetaIndex {
        &self.meta_index
    }

    /// Caller: inode::SquashfsInode::owner_impl, group_impl, metadata_impl. Callee: none.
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

    /// Caller: SquashfsInode::lookup_impl, Squashfs::root_inode_impl. Callee: none.
    pub(in squashfs) fn inode_cache(&self) -> &InodeCache {
        &self.inode_cache
    }

    /// Caller: inode::SquashfsInode::new. Callee: none.
    pub(in squashfs) fn self_weak(&self) -> &Weak<Squashfs> {
        &self.self_weak
    }

    /// Caller: FileSystem::fs_event_subscriber_stats via impl_for_vfs. Callee: none.
    pub(in squashfs) fn fs_event_stats_impl(&self) -> &FsEventSubscriberStats {
        &self.fs_event_stats
    }

    /// Caller: FileSystem::name via impl_for_vfs. Callee: none.
    pub(in squashfs) fn name_impl(&self) -> &'static str {
        SQUASHFS_NAME
    }

    /// Caller: FileSystem::sync via impl_for_vfs. Callee: none.
    pub(in squashfs) fn sync_impl(&self) -> Result<()> {
        Ok(())
    }

    /// Caller: FileSystem::root_inode via impl_for_vfs. Callee: InodeCache::lookup, insert.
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

    /// Caller: FileSystem::sb via impl_for_vfs. Callee: none.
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

    /// Caller: FileSystem::flags via impl_for_vfs. Callee: none.
    pub(in squashfs) fn flags_impl(&self) -> FsFlags {
        FsFlags::RDONLY
    }
}
