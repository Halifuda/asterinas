// SPDX-License-Identifier: MPL-2.0

//! The inode the VFS sees, and the page cache behind a regular file.

use core::{cmp::Ordering, time::Duration};

use device_id::DeviceId;
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, VmIoFill, io::util::HasVmReaderWriter};
use smallvec::SmallVec;

use super::{
    format::{block::METADATA_BLOCK_SIZE, dir::MAX_NAME_LEN, inode::InodeKind},
    fs::Squashfs,
    image::{
        BlockListCursor, BlockListStart, DOT_ENTRY_OFFSET, DataBlockKind, DirBody, DirWalkMode,
        InodeBody, InodeRecord, OWN_ENTRIES_OFFSET, ReadContext, SECTOR_SHIFT, XattrGroupReader,
        XattrVisibility,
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
    vm::page_cache::{
        ErrorRecord, LockedCachePage, PageCache, PageCacheBackend, PageRun, Readahead, Vmo,
    },
};

/// Caps inline page buffering at the page-cache batch size so normal runs avoid heap allocation.
const INLINE_BLOCK_PAGES: usize = 32;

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

/// The result of visiting the synthesized `.` and `..` entries.
struct DotEntries {
    /// The external offset the listing has reached.
    next: usize,
    /// Whether both synthesized entries have been visited.
    complete: bool,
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

    pub(super) fn lookup_impl(&self, name: &str) -> Result<Arc<dyn Inode>> {
        if !self.type_impl().is_directory() {
            return Err(errno!(ENOTDIR, "a file has no children"));
        }
        if name.len() > MAX_NAME_LEN {
            return Err(errno!(
                ENAMETOOLONG,
                "the name is longer than the format allows"
            ));
        }

        let fs = self.mount();
        let context = fs.read_context();
        let mut cursor =
            self.dir_record()
                .lookup_cursor(context, name, self.page_cache.as_ref())?;

        while let Some(entry) = cursor.next_entry()? {
            // Directory entries are stored in byte-lexicographical order.
            match entry.name().cmp(name) {
                Ordering::Less => continue,
                Ordering::Greater => break,
                Ordering::Equal => {}
            }
            if let Some(inode) = fs.inode_cache().lookup(entry.inode_number()) {
                return Ok(inode);
            }

            let record = fs.read_checked_record(entry.inode_ref())?;
            // A bad xattr index makes the inode unusable here, as it does in stat and
            // the xattr paths, so a lookup by name fails with the same error.
            fs.validate_xattr_index(&record)?;
            let inode_number = record.inode_number();
            let fs_weak = Arc::downgrade(&fs);
            let fs_error_record = fs.fs_error_record().clone();
            let inode = Arc::new_cyclic(|self_weak| {
                SquashfsInode::new(record, fs_weak.clone(), self_weak, fs_error_record)
                    .expect("the page cache is installed before its pages are read")
            });

            return Ok(fs.inode_cache().insert(inode_number, inode));
        }

        Err(errno!(ENOENT, "the name is not in the directory"))
    }

    pub(super) fn readdir_impl(
        &self,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        if !self.type_impl().is_directory() {
            return Err(errno!(ENOTDIR, "a file has no children"));
        }

        let fs = self.mount();
        let context = fs.read_context();
        let dir = self.dir_record();

        let dots = self.visit_dot_entries(offset, &dir, visitor);
        if !dots.complete {
            return Ok(dots.next - offset);
        }
        let mut current = dots.next;

        let mut cursor = dir.cursor(
            context,
            current,
            DirWalkMode::Readdir,
            self.page_cache.as_ref(),
        )?;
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

    /// Visits the synthesized `.` and `..` entries up to `offset` and reports where the
    /// listing continues.
    fn visit_dot_entries(
        &self,
        offset: usize,
        dir: &DirBody<'_>,
        visitor: &mut dyn DirentVisitor,
    ) -> DotEntries {
        // The synthesized `.` and `..` occupy external offsets 1 and 3.
        if offset >= OWN_ENTRIES_OFFSET {
            // Both entries are behind the offset already, and the listing must resume
            // exactly there rather than rewind to 3.
            return DotEntries {
                next: offset,
                complete: true,
            };
        }

        if offset == 0
            && visitor
                .visit(".", self.ino_impl(), InodeType::Dir, DOT_ENTRY_OFFSET)
                .is_err()
        {
            return DotEntries {
                next: offset,
                complete: false,
            };
        }
        if visitor
            .visit(
                "..",
                u64::from(dir.parent_inode()),
                InodeType::Dir,
                OWN_ENTRIES_OFFSET,
            )
            .is_err()
        {
            return DotEntries {
                next: if offset == 0 {
                    DOT_ENTRY_OFFSET
                } else {
                    offset
                },
                complete: false,
            };
        }

        DotEntries {
            next: OWN_ENTRIES_OFFSET,
            complete: true,
        }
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

impl Squashfs {
    /// Validates the inode's xattr index, so a bad index fails at stat or open rather than at the
    /// first getxattr.
    fn validate_xattr_index(&self, record: &InodeRecord) -> Result<()> {
        let context = self.read_context();
        let Some(xattr_table) = self.xattrs() else {
            return Ok(());
        };
        let Some(xattr_index) = record.xattr_index(context)? else {
            return Ok(());
        };
        xattr_table.lookup(xattr_index, context)?;
        Ok(())
    }
}

impl PageCacheBackend for SquashfsInode {
    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        if self.type_impl().is_directory() {
            return self.read_dir_page(idx, locked_page);
        }
        self.read_page_range(idx, 1, &mut core::iter::once(locked_page))
    }

    fn read_pages_async(&self, pages: PageRun<'_>, _io_batch: &mut IoBatch) -> Result<()> {
        if self.type_impl().is_directory() {
            unreachable!("directory page cache does not use readahead");
        }
        let start_idx = pages.start_idx();
        let total_pages = pages.len();
        let mut pages = pages;
        self.read_page_range(start_idx, total_pages, &mut pages)
    }

    fn write_page_async(
        &self,
        _idx: usize,
        _locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }
}

impl SquashfsInode {
    /// Fills `total_pages` consecutive locked cache pages starting at `start_idx`.
    fn read_page_range(
        &self,
        start_idx: usize,
        total_pages: usize,
        pages: &mut impl Iterator<Item = LockedCachePage>,
    ) -> Result<()> {
        let file = self.record().file();
        let fs = self.mount();
        let context = fs.read_context();
        let block_size = context.image().super_block().block_size();
        let pages_per_block = block_size / PAGE_SIZE;
        let file_size = file.file_size() as usize;
        let total_file_pages = file_size.div_ceil(PAGE_SIZE);
        debug_assert!(
            total_pages > 0
                && start_idx
                    .checked_add(total_pages)
                    .is_some_and(|end| end <= total_file_pages),
            "the page cache asks for a valid non-empty page range inside the file"
        );

        let block_count = file.data_block_count(block_size);
        let first_block = start_idx / pages_per_block;
        let mut cursor = if first_block < block_count {
            let block_list = BlockListStart::new(
                block_count,
                file.block_list_position(),
                file.data_block_start(),
            );
            Some(self.open_block_cursor(
                context,
                &fs,
                &block_list,
                file.last_block_expected_len(block_size),
                first_block,
            )?)
        } else {
            None
        };

        let mut cur_idx = start_idx;
        let mut remaining = total_pages;
        while remaining > 0 {
            let block = cur_idx / pages_per_block;

            if block >= block_count {
                debug_assert_eq!(
                    block, block_count,
                    "a fragment tail starts right after the last data block"
                );
                let offset_in_block_pages = cur_idx % pages_per_block;
                let offset_in_block_bytes = offset_in_block_pages * PAGE_SIZE;
                let sub_bytes = (file_size - cur_idx * PAGE_SIZE).min(remaining * PAGE_SIZE);
                self.read_fragment_pages(
                    &fs,
                    context,
                    offset_in_block_bytes,
                    remaining,
                    sub_bytes,
                    pages,
                )?;
                break;
            }

            let stored = cursor
                .as_mut()
                .expect("a block index before block_count has an open cursor")
                .next_block()?
                .expect("the cursor advances with block_count, so this block is in the list");
            let span = BlockSpan::next(cur_idx, remaining, pages_per_block, stored.expected_len());

            match stored.kind() {
                DataBlockKind::Sparse => zero_pages(pages, span.sub_pages)?,
                DataBlockKind::ZeroLength => {
                    return Err(errno!(
                        EIO,
                        "the block list entry states a zero-length stored block"
                    ));
                }
                DataBlockKind::Stored => match span.read_route(stored.is_uncompressed()) {
                    ReadRoute::BypassCompressed => {
                        let decoded = stored.read_direct(context)?;
                        debug_assert_eq!(
                            span.offset_in_block_bytes, 0,
                            "a full-block bypass starts at byte zero"
                        );
                        debug_assert_eq!(
                            span.sub_bytes,
                            decoded.len(),
                            "a full-block bypass covers the decoded block"
                        );
                        fill_pages_from_slice(pages, span.sub_pages, &decoded)?;
                    }
                    ReadRoute::BypassUncompressed if span.sub_pages == 1 => {
                        let page = pages
                            .next()
                            .expect("the page iterator matches the declared run length");
                        let mut writer = page.writer().to_fallible();
                        writer.limit(span.sub_bytes);
                        stored.read_uncompressed_range(
                            context,
                            span.offset_in_block_bytes,
                            &mut writer,
                        )?;
                        if span.sub_bytes < PAGE_SIZE {
                            page.fill_zeros(span.sub_bytes, PAGE_SIZE - span.sub_bytes)?;
                        }
                        page.set_up_to_date();
                    }
                    ReadRoute::BypassUncompressed => {
                        let mut buf = vec![0u8; span.sub_bytes];
                        stored.read_uncompressed_range(
                            context,
                            span.offset_in_block_bytes,
                            &mut VmWriter::from(buf.as_mut_slice()).to_fallible(),
                        )?;
                        fill_pages_from_slice(pages, span.sub_pages, &buf)?;
                    }
                    ReadRoute::Cached => {
                        let hold = stored.load(context)?;
                        let slice = hold
                            .decoded_bytes()
                            .get(
                                span.offset_in_block_bytes
                                    ..span.offset_in_block_bytes + span.sub_bytes,
                            )
                            .expect("the cached block matches its expected length");
                        fill_pages_from_slice(pages, span.sub_pages, slice)?;
                    }
                },
            }

            cur_idx += span.sub_pages;
            remaining -= span.sub_pages;
        }

        Ok(())
    }

    /// Opens a block list cursor positioned at `first_block` via a single `meta_index` lookup.
    fn open_block_cursor<'a>(
        &self,
        context: ReadContext<'a>,
        fs: &Squashfs,
        block_list: &BlockListStart,
        last_expected_len: usize,
        first_block: usize,
    ) -> Result<BlockListCursor<'a>> {
        let start = fs.meta_index().position(
            self.record().header().inode_number(),
            block_list,
            first_block,
            context,
        )?;
        let mut cursor = BlockListCursor::new(context, block_list, last_expected_len, start);

        let mut current = start.map(|point| point.data_block_index()).unwrap_or(0);
        debug_assert!(
            current <= first_block,
            "the index point lies at or before the target"
        );
        while current < first_block {
            cursor.next_block()?;
            current += 1;
        }
        Ok(cursor)
    }

    /// Reads `count` pages from the file's fragment tail under one fragment-block hold.
    fn read_fragment_pages(
        &self,
        fs: &Squashfs,
        context: ReadContext<'_>,
        offset_in_block_bytes: usize,
        count: usize,
        sub_bytes: usize,
        pages: &mut impl Iterator<Item = LockedCachePage>,
    ) -> Result<()> {
        let file = self.record().file();
        let fragment_block = fs.fragments().lookup(file.fragment_index(), context)?;
        let hold = fragment_block.load(context)?;
        let decoded = hold.decoded_bytes();

        let range = (file.fragment_in_block_offset() as usize)
            .checked_add(offset_in_block_bytes)
            .and_then(|start| start.checked_add(sub_bytes).map(|end| start..end))
            .ok_or_else(|| errno!(EIO, "the fragment slice overflows"))?;
        let slice = decoded
            .get(range)
            .ok_or_else(|| errno!(EIO, "the fragment slice runs past the decoded block"))?;

        fill_pages_from_slice(pages, count, slice)
    }

    /// Fills one directory page-cache page from the decoded directory stream.
    fn read_dir_page(&self, idx: usize, locked_page: LockedCachePage) -> Result<()> {
        let dir = self.dir_record();
        let content_len = dir.content_len();
        debug_assert!(
            idx < content_len.div_ceil(PAGE_SIZE),
            "the page index lies within the directory content"
        );
        let page_offset = idx * PAGE_SIZE;
        let to_read = PAGE_SIZE.min(content_len - page_offset);
        let mut buf = vec![0u8; to_read];
        dir.read_bytes_at(self.mount().read_context(), page_offset, &mut buf)?;
        fill_pages_from_slice(&mut core::iter::once(locked_page), 1, &buf)
    }
}

/// Describes the contiguous slice of one data block covered by a page run.
struct BlockSpan {
    offset_in_block_bytes: usize,
    sub_pages: usize,
    sub_bytes: usize,
    is_full_block: bool,
}

/// Selects how a stored data block reaches cache pages.
enum ReadRoute {
    BypassCompressed,
    BypassUncompressed,
    Cached,
}

impl BlockSpan {
    /// Computes the page and byte span covered within the current data block.
    fn next(cur_idx: usize, remaining: usize, pages_per_block: usize, expected_len: usize) -> Self {
        let offset_in_block_pages = cur_idx % pages_per_block;
        let offset_in_block_bytes = offset_in_block_pages * PAGE_SIZE;
        let block_valid_pages = expected_len.div_ceil(PAGE_SIZE);
        debug_assert!(
            offset_in_block_pages < block_valid_pages,
            "the page index lies within the block's valid pages"
        );
        let sub_pages = remaining.min(block_valid_pages - offset_in_block_pages);
        let sub_bytes = (expected_len - offset_in_block_bytes).min(sub_pages * PAGE_SIZE);
        let is_full_block = offset_in_block_pages == 0 && sub_pages == block_valid_pages;
        Self {
            offset_in_block_bytes,
            sub_pages,
            sub_bytes,
            is_full_block,
        }
    }

    /// Chooses the read route for a stored block from block coverage and compression state.
    fn read_route(&self, is_uncompressed: bool) -> ReadRoute {
        match (self.is_full_block, is_uncompressed) {
            (true, false) => ReadRoute::BypassCompressed,
            (_, true) => ReadRoute::BypassUncompressed,
            (false, false) => ReadRoute::Cached,
        }
    }
}

/// Writes `data` across `count` consecutive locked cache pages and marks them up to date.
fn fill_pages_from_slice(
    pages: &mut impl Iterator<Item = LockedCachePage>,
    count: usize,
    data: &[u8],
) -> Result<()> {
    debug_assert!(count > 0, "a slice fill covers at least one page");
    debug_assert_eq!(
        count,
        data.len().div_ceil(PAGE_SIZE),
        "the slice length matches the page count"
    );

    let mut batch: SmallVec<[LockedCachePage; INLINE_BLOCK_PAGES]> = SmallVec::with_capacity(count);
    for i in 0..count {
        let page = pages
            .next()
            .expect("the page iterator matches the declared run length");
        let start = i * PAGE_SIZE;
        let page_len = (data.len() - start).min(PAGE_SIZE);
        page.write_bytes(0, &data[start..start + page_len])?;
        if page_len < PAGE_SIZE {
            page.fill_zeros(page_len, PAGE_SIZE - page_len)?;
        }
        batch.push(page);
    }

    // Mark up to date only after every page succeeds, then drop each to wake waiters early.
    for page in batch {
        page.set_up_to_date();
    }
    Ok(())
}

/// Zeros `count` consecutive locked cache pages for a sparse block and marks each up to date.
fn zero_pages(pages: &mut impl Iterator<Item = LockedCachePage>, count: usize) -> Result<()> {
    debug_assert!(count > 0, "a zero fill covers at least one page");
    for _ in 0..count {
        let page = pages
            .next()
            .expect("the page iterator matches the declared run length");
        page.fill_zeros(0, PAGE_SIZE)?;
        page.set_up_to_date();
    }
    Ok(())
}
