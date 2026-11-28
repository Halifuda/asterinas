// SPDX-License-Identifier: MPL-2.0

//! The inode the VFS sees, and the page cache behind a regular file.
//!
//! # Opening an inode
//!
//! ```text
//! open(2)
//!   |
//!   v
//! path resolution: lookup_child(name)
//!   |
//!   +- ... side: dentry cache hit plus revalidation -> reuse the dentry (no Squashfs work)
//!   |
//!   v
//! SquashfsInode::lookup_impl(name)
//!   |
//!   v
//! DirCursor::new(dir_inode, start = 3)   // skips the synthesized . and ..
//!   |
//!   v
//! next_entry()
//!   |
//!   +- ... side: directory index i_count (a later increment) -> jump to the target block
//!   +- ... side: sorted-name early exit -> stop on the first greater name (not implemented)
//!   +- ... side: bad entry -> lookup and readdir both fail with EIO
//!   |
//!   v
//! entry matched: InodeRef = <inode_table_offset, in_block_offset>, ino, kind
//!   |  ino = the run header's first inode number + the entry's signed delta
//!   |
//!   v
//! InodeCache::lookup(ino)
//!   |
//!   +- ... side: hit -> reuse the same inode object (flock and fsnotify state stay whole)
//!   |
//!   v
//! MetadataRef::from_inode_ref(entry.inode_ref(), inode_table_start) -> MetadataReader::new
//!   |
//!   v
//! InodeRecord::read(reader, &super_block)
//!   |      +- inode table blocks come from MetadataCache (decompressed once)
//!   v
//! Arc::new_cyclic(SquashfsInode)
//!   |
//!   +- ... side: REG builds a PageCache(size, Weak<Self>); DIR builds none
//!   |
//!   v
//! InodeCache::insert(ino) -> winning instance
//!   |
//!   v
//! VFS builds the dentry and the file object; FileOps = SquashfsInode -> fd
//!   ... side: readdir reuses DirCursor and resumes from the caller's offset
//! ```
//!
//! A regular file's page cache is backed by the inode itself.
//! Because the cache holds its inode weakly,
//! a page fault that outlives the inode fails to upgrade,
//! instead of keeping a dead inode alive.
//! The rest of a page fault's path is drawn in [`super::read`].
//!
//! The `*_impl` methods here are what [`super::impl_for_vfs`] forwards to:
//! each answer is a fact about this inode rather than about the image or the mount.

#![short_vis_path::add(squashfs)]

use core::time::Duration;

use device_id::DeviceId;
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, VmIoFill};

use super::{
    format::{dir::MAX_NAME_LEN, inode::InodeKind},
    fs::Squashfs,
    read::{
        block_list::{BlockListCursor, DataBlockKind},
        dir::{DirCursor, DirWalkMode},
        inode_record::{DirBody, InodeBody, InodeRecord},
        meta_index::BlockListStart,
        metadata::{MetadataReader, MetadataRef},
        xattr::{XattrGroupReader, XattrVisibility},
    },
};
use crate::{
    fs::{
        file::{InodeMode, InodeType, StatusFlags},
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{Extension, Inode, Metadata, SymbolicLink},
            xattr::{XattrName, XattrNamespace},
        },
    },
    prelude::*,
    process::{Gid, Uid},
    vm::page_cache::{LockedCachePage, PageCache, PageCacheBackend, Vmo},
};

/// Produced by: SquashfsInode::new. Users: InodeCache, impl_for_vfs.
pub(in squashfs) struct SquashfsInode {
    record: InodeRecord,
    page_cache: Option<RwMutex<PageCache>>,
    fs: Weak<Squashfs>,
    extension: Extension,
}

impl SquashfsInode {
    /// Caller: fs::Squashfs::root_inode_impl, lookup_impl. Callee: PageCache::new_with_backend.
    pub(in squashfs) fn new(
        record: InodeRecord,
        fs: Weak<Squashfs>,
        self_weak: &Weak<SquashfsInode>,
    ) -> Result<Self> {
        let page_cache = match record.body() {
            InodeBody::File { reg_inode, .. } if reg_inode.file_size() > 0 => {
                let size = reg_inode.file_size() as usize;
                Some(RwMutex::new(PageCache::new_with_backend(
                    size,
                    self_weak.clone() as _,
                )?))
            }
            InodeBody::ExtendedFile { lreg_inode, .. } if lreg_inode.file_size() > 0 => {
                let size = lreg_inode.file_size() as usize;
                Some(RwMutex::new(PageCache::new_with_backend(
                    size,
                    self_weak.clone() as _,
                )?))
            }
            _ => None,
        };

        Ok(Self {
            record,
            page_cache,
            fs,
            extension: Extension::new(),
        })
    }

    /// Caller: SquashfsInode::read_page_async, size_impl. Callee: none.
    fn record(&self) -> &InodeRecord {
        &self.record
    }

    /// Return the directory body of a directory inode.
    fn dir_record(&self) -> DirBody<'_> {
        self.record().dir()
    }

    /// Caller: SquashfsInode::fs_impl, owner_impl, group_impl, metadata_impl.
    /// Callee: Weak::upgrade.
    fn mount(&self) -> Arc<Squashfs> {
        self.fs
            .upgrade()
            .expect("the mount outlives every inode of it")
    }

    /// Caller: Inode::size via impl_for_vfs. Callee: InodeRecord::file.
    pub(in squashfs) fn size_impl(&self) -> usize {
        match self.record().body() {
            InodeBody::File { .. } | InodeBody::ExtendedFile { .. } => {
                self.record().file().file_size() as usize
            }
            InodeBody::Dir { dir_inode } => usize::from(dir_inode.stored_size_plus_dot_entries()),
            InodeBody::ExtendedDir { ldir_inode, .. } => {
                ldir_inode.stored_size_plus_dot_entries() as usize
            }
            InodeBody::Symlink { inode, .. } | InodeBody::ExtendedSymlink { inode, .. } => {
                inode.symlink_size() as usize
            }
            InodeBody::Device { .. }
            | InodeBody::ExtendedDevice { .. }
            | InodeBody::Ipc { .. }
            | InodeBody::ExtendedIpc { .. } => 0,
        }
    }

    /// Caller: Inode::resize via impl_for_vfs. Callee: none.
    pub(in squashfs) fn resize_impl(&self, _new_size: usize) -> Result<()> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }

    /// Caller: Inode::metadata via impl_for_vfs. Callee: InodeRecord::header, IdTable::value,
    /// InodeRecord::xattr_index, XattrIdTable::lookup.
    pub(in squashfs) fn metadata_impl(&self) -> Result<Metadata> {
        let fs = self.mount();
        let size = self.size_impl();
        let (nr_hard_links, mut nr_sectors_allocated, self_dev_id) = match self.record().body() {
            InodeBody::File { .. } | InodeBody::ExtendedFile { .. } => {
                let file = self.record().file();
                (file.nlink() as usize, file.nr_sectors_allocated(), None)
            }
            InodeBody::Dir { dir_inode } => (dir_inode.nlink() as usize, 0, None),
            InodeBody::ExtendedDir { ldir_inode, .. } => (ldir_inode.nlink() as usize, 0, None),
            InodeBody::Symlink { inode, .. } | InodeBody::ExtendedSymlink { inode, .. } => {
                (inode.nlink() as usize, 0, None)
            }
            InodeBody::Device { inode } => (
                inode.nlink() as usize,
                0,
                DeviceId::from_encoded_u64(u64::from(inode.rdev())),
            ),
            InodeBody::ExtendedDevice { inode } => (
                inode.nlink() as usize,
                0,
                DeviceId::from_encoded_u64(u64::from(inode.rdev())),
            ),
            InodeBody::Ipc { inode } => (inode.nlink() as usize, 0, None),
            InodeBody::ExtendedIpc { inode } => (inode.nlink() as usize, 0, None),
        };

        if let Some(xattr_table) = fs.xattrs()
            && let Some(xattr_index) =
                self.record()
                    .xattr_index(fs.image(), fs.metadata_cache(), fs.decompressor())?
        {
            let group = xattr_table.lookup(
                xattr_index,
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
            )?;
            // The stored length is 32-bit unsigned, so a stated zero wraps to 2^23 sectors.
            let xattr_sectors = ((group.stored_xattr_len().wrapping_sub(1) >> 9) + 1) as usize;
            nr_sectors_allocated += xattr_sectors;
        }

        Ok(Metadata {
            ino: self.ino_impl(),
            size,
            optimal_block_size: fs.image().super_block().block_size(),
            nr_sectors_allocated,
            last_access_at: self.atime_impl(),
            last_modify_at: self.mtime_impl(),
            last_meta_change_at: self.ctime_impl(),
            type_: self.type_impl(),
            mode: self.mode_impl()?,
            nr_hard_links,
            uid: self.owner_impl()?,
            gid: self.group_impl()?,
            container_dev_id: fs.device_id(),
            self_dev_id,
            birth_at: None,
        })
    }

    /// Caller: Inode::ino via impl_for_vfs. Callee: InodeRecord::inode_number.
    pub(in squashfs) fn ino_impl(&self) -> u64 {
        self.record().inode_number()
    }

    /// Caller: Inode::type_ via impl_for_vfs. Callee: InodeRecord::kind.
    pub(in squashfs) fn type_impl(&self) -> InodeType {
        Self::vfs_inode_type(self.record().kind())
    }

    /// Map an image inode kind to the VFS inode type.
    fn vfs_inode_type(kind: InodeKind) -> InodeType {
        match kind {
            InodeKind::Dir | InodeKind::ExtendedDir => InodeType::Dir,
            InodeKind::File | InodeKind::ExtendedFile => InodeType::File,
            InodeKind::Symlink | InodeKind::ExtendedSymlink => InodeType::SymLink,
            InodeKind::BlockDevice | InodeKind::ExtendedBlockDevice => InodeType::BlockDevice,
            InodeKind::CharDevice | InodeKind::ExtendedCharDevice => InodeType::CharDevice,
            InodeKind::Fifo | InodeKind::ExtendedFifo => InodeType::NamedPipe,
            InodeKind::Socket | InodeKind::ExtendedSocket => InodeType::Socket,
        }
    }

    /// Caller: Inode::mode via impl_for_vfs. Callee: InodeRecord::header.
    pub(in squashfs) fn mode_impl(&self) -> Result<InodeMode> {
        Ok(InodeMode::from_bits_truncate(self.record().header().mode()))
    }

    /// Caller: Inode::set_mode via impl_for_vfs. Callee: none.
    pub(in squashfs) fn set_mode_impl(&self, _mode: InodeMode) -> Result<()> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }

    /// Caller: Inode::owner via impl_for_vfs. Callee: IdTable::value.
    pub(in squashfs) fn owner_impl(&self) -> Result<Uid> {
        let fs = self.mount();
        fs.ids()
            .value(
                self.record().header().uid_index(),
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
            )
            .map(Uid::new)
    }

    /// Caller: Inode::set_owner via impl_for_vfs. Callee: none.
    pub(in squashfs) fn set_owner_impl(&self, _uid: Uid) -> Result<()> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }

    /// Caller: Inode::group via impl_for_vfs. Callee: IdTable::value.
    pub(in squashfs) fn group_impl(&self) -> Result<Gid> {
        let fs = self.mount();
        fs.ids()
            .value(
                self.record().header().gid_index(),
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
            )
            .map(Gid::new)
    }

    /// Caller: Inode::set_group via impl_for_vfs. Callee: none.
    pub(in squashfs) fn set_group_impl(&self, _gid: Gid) -> Result<()> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }

    /// Caller: Inode::atime via impl_for_vfs. Callee: InodeRecord::header.
    pub(in squashfs) fn atime_impl(&self) -> Duration {
        Duration::from_secs(u64::from(self.record().header().mtime()))
    }

    /// Caller: Inode::set_atime via impl_for_vfs. Callee: none.
    pub(in squashfs) fn set_atime_impl(&self, _time: Duration) {}

    /// Caller: Inode::mtime via impl_for_vfs. Callee: InodeRecord::header.
    pub(in squashfs) fn mtime_impl(&self) -> Duration {
        Duration::from_secs(u64::from(self.record().header().mtime()))
    }

    /// Caller: Inode::set_mtime via impl_for_vfs. Callee: none.
    pub(in squashfs) fn set_mtime_impl(&self, _time: Duration) {}

    /// Caller: Inode::ctime via impl_for_vfs. Callee: InodeRecord::header.
    pub(in squashfs) fn ctime_impl(&self) -> Duration {
        Duration::from_secs(u64::from(self.record().header().mtime()))
    }

    /// Caller: Inode::set_ctime via impl_for_vfs. Callee: none.
    pub(in squashfs) fn set_ctime_impl(&self, _time: Duration) {}

    /// Caller: Inode::page_cache via impl_for_vfs. Callee: PageCache::as_vmo.
    pub(in squashfs) fn page_cache_impl(&self) -> Option<Arc<Vmo>> {
        self.page_cache
            .as_ref()
            .map(|page_cache| Arc::clone(page_cache.read().as_vmo()))
    }

    /// Caller: Inode::lookup via impl_for_vfs. Callee: DirCursor::new, next_entry,
    /// InodeRecord::read, xattr_index, XattrIdTable::lookup, InodeCache::insert.
    pub(in squashfs) fn lookup_impl(&self, name: &str) -> Result<Arc<dyn Inode>> {
        if !self.type_impl().is_directory() {
            return_errno_with_message!(Errno::ENOTDIR, "a file has no children");
        }
        if name.len() > MAX_NAME_LEN {
            return_errno_with_message!(
                Errno::ENAMETOOLONG,
                "the name is longer than the format allows"
            );
        }

        let fs = self.mount();
        let inode_table_start = fs.image().super_block().inode_table_start();
        let mut cursor = match self.dir_record() {
            DirBody::Basic { inode } => DirCursor::new(
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
                inode,
                3,
                DirWalkMode::Lookup,
            )?,
            DirBody::Extended {
                inode,
                index_position,
            } => DirCursor::new_indexed(
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
                inode,
                index_position,
                3,
                DirWalkMode::Lookup,
            )?,
        };

        while let Some(entry) = cursor.next_entry()? {
            if entry.name() != name {
                continue;
            }
            if let Some(inode) = fs.inode_cache().lookup(entry.inode_number()) {
                return Ok(inode);
            }

            let position = MetadataRef::from_inode_ref(&entry.inode_ref(), inode_table_start)
                .ok_or_else(|| {
                    Error::with_message(
                        Errno::EIO,
                        "the inode reference lies past its metadata block",
                    )
                })?;
            let mut reader =
                MetadataReader::new(fs.image(), fs.metadata_cache(), fs.decompressor(), position);
            let record = InodeRecord::read(&mut reader, fs.image().super_block())?;
            record.validate_fragment(
                fs.fragments(),
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
            )?;
            let _ = fs.ids().value(
                record.header().uid_index(),
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
            )?;
            let _ = fs.ids().value(
                record.header().gid_index(),
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
            )?;
            // A bad xattr index makes the inode unusable here, as it does in stat and
            // the xattr paths, so a lookup by name fails with the same error.
            if let Some(xattr_table) = fs.xattrs()
                && let Some(xattr_index) =
                    record.xattr_index(fs.image(), fs.metadata_cache(), fs.decompressor())?
            {
                let _ = xattr_table.lookup(
                    xattr_index,
                    fs.image(),
                    fs.metadata_cache(),
                    fs.decompressor(),
                )?;
            }
            let inode_number = record.inode_number();
            let fs_weak = Arc::downgrade(&fs);
            let inode = Arc::new_cyclic(|self_weak| {
                SquashfsInode::new(record, fs_weak.clone(), self_weak)
                    .expect("the page cache could not be allocated")
            });

            return Ok(fs.inode_cache().insert(inode_number, inode));
        }

        return_errno_with_message!(Errno::ENOENT, "the name is not in the directory");
    }

    /// Caller: FileOps::readdir_at via impl_for_vfs. Callee: DirCursor::new, next_entry.
    pub(in squashfs) fn readdir_impl(
        &self,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        if !self.type_impl().is_directory() {
            return_errno_with_message!(Errno::ENOTDIR, "a file has no children");
        }

        let fs = self.mount();
        let dir = self.dir_record();
        let mut current = offset;

        // The synthesized `.` and `..` occupy external offsets 1 and 3.
        if offset == 0 {
            if visitor
                .visit(".", self.ino_impl(), InodeType::Dir, 1)
                .is_err()
            {
                return Ok(0);
            }
            current = 1;
        }
        if offset < 3 {
            if visitor
                .visit("..", u64::from(dir.parent_inode()), InodeType::Dir, 3)
                .is_err()
            {
                return Ok(current - offset);
            }
            current = 3;
        }

        let mut cursor = match dir {
            DirBody::Basic { inode } => DirCursor::new(
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
                inode,
                current,
                DirWalkMode::Readdir,
            )?,
            DirBody::Extended {
                inode,
                index_position,
            } => DirCursor::new_indexed(
                fs.image(),
                fs.metadata_cache(),
                fs.decompressor(),
                inode,
                index_position,
                current,
                DirWalkMode::Readdir,
            )?,
        };
        while let Some(entry) = cursor.next_entry()? {
            let next = cursor.position();
            let kind = entry
                .kind()
                .map(Self::vfs_inode_type)
                .unwrap_or(InodeType::Unknown);
            if visitor
                .visit(entry.name(), entry.inode_number(), kind, next)
                .is_err()
            {
                break;
            }
            current = next;
        }

        Ok(current - offset)
    }

    /// Caller: FileOps::read_at via impl_for_vfs. Callee: none.
    pub(in squashfs) fn read_at_impl(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        if self.type_impl().is_directory() {
            return_errno_with_message!(Errno::EISDIR, "a directory has no file content");
        }
        debug_assert!(
            self.type_impl().is_regular_file(),
            "a constructed inode is a directory or a regular file"
        );

        if writer.avail() == 0 {
            return Ok(0);
        }

        let size = self.size_impl();
        if offset >= size {
            return Ok(0);
        }

        let read_len = writer.avail().min(size - offset);
        writer.limit(read_len);
        let page_cache = self
            .page_cache
            .as_ref()
            .expect("a regular file with content has a page cache");
        page_cache.read().as_vmo().read(offset, writer)?;

        Ok(read_len)
    }

    /// Returns the symbolic link's target; a target that is not UTF-8 is `EILSEQ`.
    pub(in squashfs) fn read_link_impl(&self) -> Result<SymbolicLink> {
        if !matches!(
            self.record().kind(),
            InodeKind::Symlink | InodeKind::ExtendedSymlink
        ) {
            return_errno_with_message!(Errno::EINVAL, "the inode is not a symbolic link");
        }

        let fs = self.mount();
        let target =
            self.record()
                .symlink_target(fs.image(), fs.metadata_cache(), fs.decompressor())?;
        let target = String::from_utf8(target)
            .map_err(|_| Error::with_message(Errno::EILSEQ, "the symlink target is not UTF-8"))?;

        Ok(SymbolicLink::Plain(target))
    }

    /// Returns one extended attribute's value, or its length when the writer is empty.
    ///
    /// `XattrNamespace::System` fails with `EOPNOTSUPP` first, before the table's
    /// existence, the inode type, and the xattr index are checked: the image has no
    /// handler for that prefix, and Linux reaches the same code at its handler lookup.
    /// A mount without an xattr table, an inode without an index, and a name absent
    /// from the group all fail with `ENODATA`.
    pub(in squashfs) fn get_xattr_impl(
        &self,
        name: XattrName,
        value_writer: &mut VmWriter,
    ) -> Result<usize> {
        // `system.*` has no handler in the image; refuse it before any table or index check.
        if name.namespace() == XattrNamespace::System {
            return_errno_with_message!(
                Errno::EOPNOTSUPP,
                "the image has no handler for system xattrs"
            );
        }

        let fs = self.mount();
        let Some(xattr_table) = fs.xattrs() else {
            return_errno_with_message!(Errno::ENODATA, "the mount has no xattr table");
        };
        let Some(xattr_index) =
            self.record()
                .xattr_index(fs.image(), fs.metadata_cache(), fs.decompressor())?
        else {
            return_errno_with_message!(Errno::ENODATA, "the inode states no xattr index");
        };

        let group = xattr_table.lookup(
            xattr_index,
            fs.image(),
            fs.metadata_cache(),
            fs.decompressor(),
        )?;
        let reader =
            XattrGroupReader::new(group, fs.image(), fs.metadata_cache(), fs.decompressor());
        reader.get(name.full_name(), value_writer)
    }

    /// Lists the attributes visible in `namespace`, or their total length when the writer is empty.
    ///
    /// Basic regular files, devices, fifos, and sockets list nothing; the types whose
    /// VFS operations carry a list handler fail with `EOPNOTSUPP` when the mount has no
    /// xattr table, and otherwise list the group their xattr index names.
    /// `User` hides `trusted.*` while `Trusted` shows all three prefixes; the other two
    /// namespaces do not reach a listing.
    pub(in squashfs) fn list_xattr_impl(
        &self,
        namespace: XattrNamespace,
        list_writer: &mut VmWriter,
    ) -> Result<usize> {
        let visibility = match namespace {
            XattrNamespace::User => XattrVisibility::User,
            XattrNamespace::Trusted => XattrVisibility::Trusted,
            XattrNamespace::System | XattrNamespace::Security => {
                debug_assert!(
                    false,
                    "the VFS lists only the user or the trusted namespace"
                );
                return Ok(0);
            }
        };

        match self.record().kind() {
            InodeKind::File
            | InodeKind::BlockDevice
            | InodeKind::CharDevice
            | InodeKind::Fifo
            | InodeKind::Socket => return Ok(0),
            _ => {}
        }

        let fs = self.mount();
        let Some(xattr_table) = fs.xattrs() else {
            return_errno_with_message!(Errno::EOPNOTSUPP, "the image has no xattr table");
        };
        let Some(xattr_index) =
            self.record()
                .xattr_index(fs.image(), fs.metadata_cache(), fs.decompressor())?
        else {
            return Ok(0);
        };

        let group = xattr_table.lookup(
            xattr_index,
            fs.image(),
            fs.metadata_cache(),
            fs.decompressor(),
        )?;
        XattrGroupReader::new(group, fs.image(), fs.metadata_cache(), fs.decompressor())
            .list(visibility, list_writer)
    }

    /// Refuses to set an extended attribute on the read-only mount.
    pub(in squashfs) fn set_xattr_impl(&self) -> Result<()> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }

    /// Refuses to remove an extended attribute from the read-only mount.
    pub(in squashfs) fn remove_xattr_impl(&self) -> Result<()> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }

    /// Caller: FileOps::write_at via impl_for_vfs. Callee: none.
    pub(in squashfs) fn write_at_impl(
        &self,
        _offset: usize,
        _reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }

    /// Caller: Inode::fs via impl_for_vfs. Callee: SquashfsInode::mount.
    pub(in squashfs) fn fs_impl(&self) -> Arc<dyn FileSystem> {
        self.mount()
    }

    /// Caller: Inode::extension via impl_for_vfs. Callee: none.
    pub(in squashfs) fn extension_impl(&self) -> &Extension {
        &self.extension
    }

    /// Read a page that lies in the file's fragment tail.
    ///
    /// The page's bytes begin at `page_offset_in_block` within the tail, and the tail
    /// begins at `fragment_in_block_offset` in the decoded fragment block,
    /// so the block slice the page needs starts at the sum of the two.
    /// The block comes from the mount's fragment table and is fetched through
    /// `DataCache::fetch_fragment`, which accepts a decoded length below the block size.
    /// If the slice runs past the decoded block, the read fails with `EIO` and the page
    /// stays out of date; on success the page receives `page_len` bytes, the rest of the
    /// page is zeroed, and only then is the page marked up to date.
    fn read_fragment_tail(
        &self,
        fragment_index: u32,
        fragment_in_block_offset: u32,
        page_offset_in_block: usize,
        page_len: usize,
        locked_page: LockedCachePage,
    ) -> Result<()> {
        let fs = self.mount();
        let fragment_block = fs.fragments().lookup(
            fragment_index,
            fs.image(),
            fs.metadata_cache(),
            fs.decompressor(),
        )?;
        let hold = fragment_block.load(fs.data_cache(), fs.image(), fs.decompressor())?;
        let decoded = hold.decoded_bytes();

        let start = fragment_in_block_offset as usize + page_offset_in_block;
        if start + page_len > decoded.len() {
            return_errno_with_message!(
                Errno::EIO,
                "the fragment slice runs past the decoded block"
            );
        }

        locked_page.write_bytes(0, &decoded[start..start + page_len])?;
        locked_page.fill_zeros(page_len, PAGE_SIZE - page_len)?;
        locked_page.set_up_to_date();

        Ok(())
    }
}

impl PageCacheBackend for SquashfsInode {
    /// Caller: the page cache. Callee: SquashfsInode::record, BlockListCursor::new,
    /// FileBody::fragment_index, MetaIndex::position, InodeRecord::file, DataBlockDescriptor::load.
    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        let file = self.record().file();
        // Block = idx * PAGE_SIZE / block_size; the page starts at the remainder.
        let fs = self.mount();
        let block_size = fs.image().super_block().block_size();
        let file_size = file.file_size() as usize;
        if idx >= file_size.div_ceil(PAGE_SIZE) {
            return_errno_with_message!(Errno::EINVAL, "the page index is past the file");
        }

        let page_start = idx * PAGE_SIZE;
        let block = page_start / block_size;
        let page_offset_in_block = page_start % block_size;
        let page_len = (file_size - page_start).min(PAGE_SIZE);

        let block_count = file.data_block_count(block_size);
        if block >= block_count {
            return self.read_fragment_tail(
                file.fragment_index(),
                file.fragment_in_block_offset(),
                page_offset_in_block,
                page_len,
                locked_page,
            );
        }

        let block_list = BlockListStart::new(
            block_count,
            file.block_list_position(),
            file.data_block_start(),
        );
        let start = fs.meta_index().position(
            self.record().header().inode_number(),
            &block_list,
            block,
            fs.image(),
            fs.metadata_cache(),
            fs.decompressor(),
        )?;
        let mut cursor = BlockListCursor::new(
            fs.image(),
            fs.metadata_cache(),
            fs.decompressor(),
            &block_list,
            file.last_block_expected_len(block_size),
            start,
        );

        let mut current = start.map(|point| point.data_block_index()).unwrap_or(0);
        debug_assert!(
            current <= block,
            "the index point lies at or before the target"
        );
        while current < block {
            cursor.next_block()?;
            current += 1;
        }
        let Some(stored) = cursor.next_block()? else {
            return_errno_with_message!(Errno::EIO, "the block list ends before the page's block");
        };

        match stored.kind() {
            DataBlockKind::Sparse => {
                locked_page.fill_zeros(0, PAGE_SIZE)?;
                locked_page.set_up_to_date();
                return Ok(());
            }
            DataBlockKind::ZeroLength => {
                return_errno_with_message!(
                    Errno::EIO,
                    "the block list entry states a zero-length stored block"
                );
            }
            DataBlockKind::Stored => {}
        }

        let hold = stored.load(fs.data_cache(), fs.image(), fs.decompressor())?;
        let source = hold
            .decoded_bytes()
            .get(page_offset_in_block..page_offset_in_block + page_len)
            .expect("the block holds the page");
        locked_page.write_bytes(0, source)?;
        locked_page.fill_zeros(page_len, PAGE_SIZE - page_len)?;
        locked_page.set_up_to_date();

        Ok(())
    }

    /// Caller: the page cache. Callee: none.
    fn write_page_async(
        &self,
        _idx: usize,
        _locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        return_errno_with_message!(Errno::EROFS, "the filesystem is read-only");
    }
}
