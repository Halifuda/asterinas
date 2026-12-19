// SPDX-License-Identifier: MPL-2.0

//! The inode the VFS sees: attributes, file and symlink reads, extended attributes, and
//! directory and page-cache operations.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`dir`] | Directory lookup, directory listing, and synthesized dot entries |
//! | [`page_cache`] | The `PageCacheBackend` implementation and block-to-page fill pipeline |

use core::time::Duration;

use device_id::DeviceId;

use super::{
    format::{block::METADATA_BLOCK_SIZE, inode::InodeKind},
    fs::Squashfs,
    image::{DirBody, InodeBody, InodeRecord, SECTOR_SHIFT, XattrGroupReader, XattrVisibility},
};
use crate::{
    fs::{
        file::{InodeMode, InodeType, StatusFlags},
        vfs::{
            file_system::FileSystem,
            inode::{Extension, Metadata, SymbolicLink},
            xattr::{XattrName, XattrNamespace},
        },
    },
    prelude::*,
    process::{Gid, Uid},
    vm::page_cache::{ErrorRecord, PageCache, Readahead, Vmo},
};

mod dir;
mod page_cache;

/// Attaches a private page cache only to indexed directories larger than eight metadata blocks.
const DIR_PAGE_CACHE_THRESHOLD: usize = 8 * METADATA_BLOCK_SIZE;

/// One inode of a mount: its decoded record and optional page cache.
pub(super) struct SquashfsInode {
    /// The decoded record this inode stands for.
    record: InodeRecord,
    /// The page cache of a regular file with content or an indexed extended directory above
    /// [`DIR_PAGE_CACHE_THRESHOLD`].
    ///
    /// The mount is read-only and only reads through the cache, so the cache is held inline without
    /// an outer lock. Directory caches stay private and are omitted by [`Self::page_cache_impl`]
    /// so directories are never exposed to `mmap`.
    page_cache: Option<PageCache>,
    fs: Weak<Squashfs>,
    /// The owning mount's shared page-cache error record.
    fs_error_record: Arc<ErrorRecord>,
    /// The VFS extension state attached to this inode.
    extension: Extension,
}

impl SquashfsInode {
    /// Creates an inode for `record`, attaching a page cache for regular files with content
    /// and indexed extended directories above [`DIR_PAGE_CACHE_THRESHOLD`].
    pub(super) fn new(
        record: InodeRecord,
        fs: Weak<Squashfs>,
        inode_weak: &Weak<SquashfsInode>,
        fs_error_record: Arc<ErrorRecord>,
    ) -> Result<Self> {
        let page_cache = match record.body() {
            InodeBody::File { reg_inode, .. } if reg_inode.file_size() > 0 => {
                let size = reg_inode.file_size() as usize;
                Some(PageCache::new_with_backend(size, inode_weak.clone() as _)?)
            }
            InodeBody::ExtendedFile { lreg_inode, .. } if lreg_inode.file_size() > 0 => {
                let size = lreg_inode.file_size() as usize;
                Some(PageCache::new_with_backend(size, inode_weak.clone() as _)?)
            }
            InodeBody::ExtendedDir { ldir_inode, .. } if ldir_inode.index_count() > 0 => {
                let content_len = record.dir().content_len();
                if content_len > DIR_PAGE_CACHE_THRESHOLD {
                    Some(PageCache::new_with_backend(
                        content_len,
                        inode_weak.clone() as _,
                    )?)
                } else {
                    None
                }
            }
            _ => None,
        };

        Ok(Self {
            record,
            page_cache,
            fs,
            fs_error_record,
            extension: Extension::new(),
        })
    }

    fn record(&self) -> &InodeRecord {
        &self.record
    }

    /// Returns the directory body of a directory inode.
    fn dir_record(&self) -> DirBody<'_> {
        self.record().dir()
    }

    fn mount(&self) -> Arc<Squashfs> {
        self.fs
            .upgrade()
            .expect("the mount outlives every inode of it")
    }

    pub(super) fn size_impl(&self) -> usize {
        match self.record().body() {
            InodeBody::File { .. } | InodeBody::ExtendedFile { .. } => {
                self.record().file().file_size() as usize
            }
            InodeBody::Dir { .. } | InodeBody::ExtendedDir { .. } => {
                self.record().dir().stored_size_plus_dot_entries()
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

    pub(super) fn resize_impl(&self, _new_size: usize) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }

    pub(super) fn metadata_impl(&self) -> Result<Metadata> {
        let fs = self.mount();
        let context = fs.read_context();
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
            && let Some(xattr_index) = self.record().xattr_index(context)?
        {
            let group = xattr_table.lookup(xattr_index, context)?;
            // The stored length is 32-bit unsigned, so a stated zero wraps to 2^23 sectors.
            let xattr_sectors =
                ((group.stored_xattr_len().wrapping_sub(1) >> SECTOR_SHIFT) + 1) as usize;
            nr_sectors_allocated += xattr_sectors;
        }

        Ok(Metadata {
            ino: self.ino_impl(),
            size,
            optimal_block_size: context.image().super_block().block_size(),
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

    pub(super) fn ino_impl(&self) -> u64 {
        self.record().inode_number()
    }

    pub(super) fn type_impl(&self) -> InodeType {
        Self::vfs_inode_type(self.record().kind())
    }

    pub(super) fn mode_impl(&self) -> Result<InodeMode> {
        Ok(InodeMode::from_bits_truncate(self.record().header().mode()))
    }

    pub(super) fn set_mode_impl(&self, _mode: InodeMode) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }

    pub(super) fn owner_impl(&self) -> Result<Uid> {
        let fs = self.mount();
        let context = fs.read_context();
        fs.ids()
            .value(self.record().header().uid_index(), context)
            .map(Uid::new)
    }

    pub(super) fn set_owner_impl(&self, _uid: Uid) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }

    pub(super) fn group_impl(&self) -> Result<Gid> {
        let fs = self.mount();
        let context = fs.read_context();
        fs.ids()
            .value(self.record().header().gid_index(), context)
            .map(Gid::new)
    }

    pub(super) fn set_group_impl(&self, _gid: Gid) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }

    /// Returns the record's timestamp as the access time.
    ///
    /// The image stores one time per inode, so `atime`, `mtime`, and `ctime` all report this
    /// same value, and the three setters are no-ops.
    pub(super) fn atime_impl(&self) -> Duration {
        Duration::from_secs(u64::from(self.record().header().mtime()))
    }

    /// Ignores the time; the image's one timestamp cannot change.
    pub(super) fn set_atime_impl(&self, _time: Duration) {}

    /// Returns the same image timestamp as [`Self::atime_impl`].
    pub(super) fn mtime_impl(&self) -> Duration {
        Duration::from_secs(u64::from(self.record().header().mtime()))
    }

    /// Ignores the time; see [`Self::atime_impl`].
    pub(super) fn set_mtime_impl(&self, _time: Duration) {}

    /// Returns the same image timestamp as [`Self::atime_impl`].
    pub(super) fn ctime_impl(&self) -> Duration {
        Duration::from_secs(u64::from(self.record().header().mtime()))
    }

    /// Ignores the time; see [`Self::atime_impl`].
    pub(super) fn set_ctime_impl(&self, _time: Duration) {}

    pub(super) fn page_cache_impl(&self) -> Option<Arc<Vmo>> {
        if self.type_impl().is_directory() {
            return None;
        }
        self.page_cache
            .as_ref()
            .map(|page_cache| Arc::clone(page_cache.as_vmo()))
    }

    pub(super) fn read_at_impl(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        if self.type_impl().is_directory() {
            return Err(errno!(EISDIR, "a directory has no file content"));
        }
        if writer.avail() == 0 {
            return Ok(0);
        }

        let size = self.size_impl();
        if offset >= size {
            return Ok(0);
        }

        debug_assert!(
            self.type_impl().is_regular_file(),
            "an inode with content is a regular file"
        );

        let readahead = if status_flags.contains(StatusFlags::O_DIRECT) {
            None
        } else {
            readahead
        };
        let read_len = writer.avail().min(size - offset);
        let page_cache = self
            .page_cache
            .as_ref()
            .expect("a regular file with content has a page cache");
        page_cache.read_buffered_with_len(offset, writer, read_len, readahead)?;

        Ok(read_len)
    }

    /// Returns the symbolic link's target; a target that is not UTF-8 is `EILSEQ`.
    pub(super) fn read_link_impl(&self) -> Result<SymbolicLink> {
        if !matches!(
            self.record().kind(),
            InodeKind::Symlink | InodeKind::ExtendedSymlink
        ) {
            return Err(errno!(EINVAL, "the inode is not a symbolic link"));
        }

        let fs = self.mount();
        let target = self.record().symlink_target(fs.read_context())?;
        let target = String::from_utf8(target)
            .map_err(|_| errno!(EILSEQ, "the symlink target is not UTF-8"))?;

        Ok(SymbolicLink::Plain(target))
    }

    /// Returns one extended attribute's value, or its length when the writer is empty.
    ///
    /// `XattrNamespace::System` fails with `EOPNOTSUPP` first, before the table's
    /// existence, the inode type, and the xattr index are checked: the mount has no
    /// handler for that prefix.
    /// A mount without an xattr table, an inode without an index, and a name absent
    /// from the group all fail with `ENODATA`.
    ///
    /// Linux answers a `system.*` lookup with the same error at its handler lookup, before
    /// any filesystem handler runs.
    ///
    /// Reference:
    /// <https://elixir.bootlin.com/linux/v6.17/source/fs/xattr.c#L410-L425>
    pub(super) fn get_xattr_impl(
        &self,
        name: XattrName,
        value_writer: &mut VmWriter,
    ) -> Result<usize> {
        // `system.*` has no handler in the image; refuse it before any table or index check.
        if name.namespace() == XattrNamespace::System {
            return Err(errno!(
                EOPNOTSUPP,
                "the image has no handler for system xattrs"
            ));
        }

        let fs = self.mount();
        let context = fs.read_context();
        let Some(xattr_table) = fs.xattrs() else {
            return Err(errno!(ENODATA, "the mount has no xattr table"));
        };
        let Some(xattr_index) = self.record().xattr_index(context)? else {
            return Err(errno!(ENODATA, "the inode states no xattr index"));
        };

        let group = xattr_table.lookup(xattr_index, context)?;
        let reader = XattrGroupReader::new(group, context);
        reader.get(name.full_name(), value_writer)
    }

    /// Lists the attributes visible in `namespace`, or their total length when the writer is empty.
    ///
    /// Basic regular files, devices, fifos, and sockets list nothing; the types whose
    /// VFS operations carry a list handler fail with `EOPNOTSUPP` when the mount has no
    /// xattr table, and otherwise list the group their xattr index points at.
    /// `User` hides `trusted.*` while `Trusted` shows all three prefixes; the other two
    /// namespaces do not reach a listing.
    pub(super) fn list_xattr_impl(
        &self,
        namespace: XattrNamespace,
        list_writer: &mut VmWriter,
    ) -> Result<usize> {
        let visibility = match namespace {
            XattrNamespace::User => XattrVisibility::User,
            XattrNamespace::Trusted => XattrVisibility::Trusted,
            XattrNamespace::System | XattrNamespace::Security => {
                unreachable!("the VFS lists only the user or the trusted namespace")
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
        let context = fs.read_context();
        let Some(xattr_table) = fs.xattrs() else {
            return Err(errno!(EOPNOTSUPP, "the image has no xattr table"));
        };
        let Some(xattr_index) = self.record().xattr_index(context)? else {
            return Ok(0);
        };

        let group = xattr_table.lookup(xattr_index, context)?;
        XattrGroupReader::new(group, context).list(visibility, list_writer)
    }

    /// Refuses to set an extended attribute on the read-only mount.
    pub(super) fn set_xattr_impl(&self) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }

    /// Refuses to remove an extended attribute from the read-only mount.
    pub(super) fn remove_xattr_impl(&self) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }

    pub(super) fn write_at_impl(
        &self,
        _offset: usize,
        _reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }

    pub(super) fn fs_impl(&self) -> Arc<dyn FileSystem> {
        self.mount()
    }

    pub(super) fn extension_impl(&self) -> &Extension {
        &self.extension
    }

    /// Maps an image inode kind to the VFS inode type.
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
}
