// SPDX-License-Identifier: MPL-2.0

//! Reading an inode record out of the inode table.
//!
//! [`format::inode`](super::super::super::format::inode) decodes the fixed-width bodies; this
//! module follows the metadata stream from the position its caller resolved, reads the
//! 16-byte header, and then the body the header's type word selects.
//! Reading a record is also where an inode is first checked against the mount: its id
//! indexes must fit the loaded id table, and its mode must not restate the type word.

#![short_vis_path::add(squashfs)]

use super::{
    super::{
        super::format::{
            inode::{
                DeviceInode, DirInode, InodeHeader, InodeKind, IpcInode, LDeviceInode, LDirInode,
                LIpcInode, LRegInode, NO_FRAGMENT_MARKER, NO_XATTR_INDEX, RegInode, SymlinkInode,
            },
            metadata_ref::MetadataRef,
            superblock::{ImageOffset, SuperBlock},
        },
        context::ReadContext,
        metadata::MetadataReader,
    },
    dir::{self, DirCursor, DirWalkMode, OWN_ENTRIES_OFFSET},
    fragment::FragmentTable,
};
use crate::{prelude::*, vm::page_cache::PageCache};

/// `S_IFMT`, the mode word's file-type mask: the type word already states the type, so
/// these bits must be zero.
const S_IFMT: u16 = 0o170_000;

/// The bytes in one sector of a file's allocated space.
const SECTOR_SIZE: u64 = 512;

/// The shift that turns a byte count down to whole sectors.
pub(in squashfs) const SECTOR_SHIFT: u32 = SECTOR_SIZE.trailing_zeros();

/// An inode's decoded body, with the position where its variable-length part starts.
///
/// This is the persistent form the record keeps. [`FileBody`] and [`DirBody`] are borrowed
/// views over its pairs of layout arms, so per-layout logic is written once rather than once
/// per arm.
#[derive(Clone)]
pub(in squashfs) enum InodeBody {
    /// A regular file's fixed body and where its block list starts.
    File {
        reg_inode: RegInode,
        block_list_position: MetadataRef,
    },
    /// An extended regular file's body and where its block list starts.
    ExtendedFile {
        lreg_inode: LRegInode,
        block_list_position: MetadataRef,
    },
    /// A directory's fixed body.
    Dir { dir_inode: DirInode },
    /// An extended directory's body and where its index array starts.
    ExtendedDir {
        ldir_inode: LDirInode,
        index_position: MetadataRef,
    },
    /// A symbolic link's fixed body and where its target bytes begin.
    Symlink {
        inode: SymlinkInode,
        target_position: MetadataRef,
    },
    /// An extended symbolic link's fixed body, which is the same as a basic link's.
    ///
    /// The records differ in the header's type word and in the xattr index: a basic link
    /// states none, while an extended one states it after the target bytes.
    ExtendedSymlink {
        inode: SymlinkInode,
        target_position: MetadataRef,
    },
    /// A block or character device's body.
    Device { inode: DeviceInode },
    /// An extended block or character device's body.
    ExtendedDevice { inode: LDeviceInode },
    /// A FIFO or socket's body.
    Ipc { inode: IpcInode },
    /// An extended FIFO or socket's body.
    ExtendedIpc { inode: LIpcInode },
}

/// A regular file's body, in whichever of the two layouts the record uses.
#[derive(Clone, Copy)]
pub(in squashfs) enum FileBody<'a> {
    /// A basic regular file's body and block list position.
    Basic {
        inode: &'a RegInode,
        block_list_position: MetadataRef,
    },
    /// An extended regular file's body and block list position.
    Extended {
        inode: &'a LRegInode,
        block_list_position: MetadataRef,
    },
}

/// Counts the sectors an extended file's data occupies.
///
/// The arithmetic wraps, so a malformed sparse count above the file size cannot panic; the
/// result is only a wrong figure.
fn sectors_allocated(file_size: u64, sparse: u64) -> usize {
    (file_size.wrapping_sub(sparse).wrapping_add(SECTOR_SIZE - 1) >> SECTOR_SHIFT) as usize
}

impl FileBody<'_> {
    /// Returns the file's length in bytes.
    pub(in squashfs) fn file_size(&self) -> u64 {
        match self {
            Self::Basic { inode, .. } => u64::from(inode.file_size()),
            Self::Extended { inode, .. } => inode.file_size(),
        }
    }

    /// Returns the number of blocks the block list holds.
    pub(in squashfs) fn data_block_count(&self, block_size: usize) -> usize {
        match self {
            Self::Basic { inode, .. } => inode.data_block_count(block_size),
            Self::Extended { inode, .. } => inode.data_block_count(block_size),
        }
    }

    /// Returns the expected decoded length of the last block.
    pub(in squashfs) fn last_block_expected_len(&self, block_size: usize) -> usize {
        match self {
            Self::Basic { inode, .. } => inode.last_block_expected_len(block_size),
            Self::Extended { inode, .. } => inode.last_block_expected_len(block_size),
        }
    }

    /// Returns the first data block's absolute image position.
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        match self {
            Self::Basic { inode, .. } => inode.data_block_start(),
            Self::Extended { inode, .. } => inode.data_block_start(),
        }
    }

    /// Returns the position of the first block list entry.
    pub(in squashfs) fn block_list_position(&self) -> MetadataRef {
        let (Self::Basic {
            block_list_position,
            ..
        }
        | Self::Extended {
            block_list_position,
            ..
        }) = self;
        *block_list_position
    }

    /// Returns the fragment index, or the no-fragment marker.
    pub(in squashfs) fn fragment_index(&self) -> u32 {
        match self {
            Self::Basic { inode, .. } => inode.fragment_index(),
            Self::Extended { inode, .. } => inode.fragment_index(),
        }
    }

    /// Checks the file's fragment index and size against the mount's fragment table.
    ///
    /// A file without a fragment passes unchanged; a file whose size is a block-size
    /// multiple cannot also carry a fragment, a fragment index at or past the table's
    /// count fails, and a fragment entry that cannot be read or decoded fails here too.
    pub(in squashfs) fn validate_fragment(
        &self,
        fragments: &FragmentTable,
        context: ReadContext<'_>,
    ) -> Result<()> {
        if self.fragment_index() == NO_FRAGMENT_MARKER {
            return Ok(());
        }

        let block_size = context.image().super_block().block_size();
        if (self.file_size() as usize).is_multiple_of(block_size) {
            return Err(errno!(
                EINVAL,
                "a fragmented file's size is a block-size multiple"
            ));
        }

        if self.fragment_index() >= fragments.count() {
            return Err(errno!(
                EIO,
                "the fragment index is past the fragment table's count"
            ));
        }

        // Resolve the entry now, so an unreadable or undecodable entry fails at stat/open
        // rather than at the first tail read.
        fragments.lookup(self.fragment_index(), context)?;

        Ok(())
    }

    /// Returns the tail's byte offset inside the fragment block.
    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        match self {
            Self::Basic { inode, .. } => inode.fragment_in_block_offset(),
            Self::Extended { inode, .. } => inode.fragment_in_block_offset(),
        }
    }

    /// Returns the hard link count; a basic file has exactly one.
    pub(in squashfs) fn nlink(&self) -> u32 {
        match self {
            Self::Basic { .. } => 1,
            Self::Extended { inode, .. } => inode.nlink(),
        }
    }

    /// Returns the number of sectors the file's data occupies.
    pub(in squashfs) fn nr_sectors_allocated(&self) -> usize {
        match self {
            Self::Basic { inode, .. } => {
                (inode.file_size() as usize).div_ceil(SECTOR_SIZE as usize)
            }
            Self::Extended { inode, .. } => sectors_allocated(inode.file_size(), inode.sparse()),
        }
    }
}

/// A directory's body, with the extra index position an extended directory states.
#[derive(Clone, Copy)]
pub(in squashfs) enum DirBody<'a> {
    /// A basic directory's body.
    Basic { inode: &'a DirInode },
    /// An extended directory's body and where its index array starts.
    Extended {
        inode: &'a LDirInode,
        index_position: MetadataRef,
    },
}

impl<'a> DirBody<'a> {
    /// Returns the parent directory's inode number.
    pub(in squashfs) fn parent_inode(&self) -> u32 {
        match self {
            Self::Basic { inode } => inode.parent_inode(),
            Self::Extended { inode, .. } => inode.parent_inode(),
        }
    }

    /// Returns a cursor over the directory's content.
    pub(in squashfs) fn cursor(
        &self,
        context: ReadContext<'a>,
        start: usize,
        mode: DirWalkMode,
        cache: Option<&'a PageCache>,
    ) -> Result<DirCursor<'a>> {
        match self {
            Self::Basic { inode } => {
                debug_assert!(
                    cache.is_none(),
                    "basic directories never attach a page cache"
                );
                DirCursor::new(context, inode, start, mode)
            }
            Self::Extended {
                inode,
                index_position,
            } => DirCursor::new_indexed(context, inode, *index_position, start, mode, cache),
        }
    }

    /// Returns a lookup cursor positioned by the directory index for `name`.
    pub(in squashfs) fn lookup_cursor(
        &self,
        context: ReadContext<'a>,
        name: &str,
        cache: Option<&'a PageCache>,
    ) -> Result<DirCursor<'a>> {
        match self {
            Self::Basic { inode } => {
                debug_assert!(
                    cache.is_none(),
                    "basic directories never attach a page cache"
                );
                DirCursor::new(context, inode, OWN_ENTRIES_OFFSET, DirWalkMode::Lookup)
            }
            Self::Extended {
                inode,
                index_position,
            } => DirCursor::new_indexed_for_name(
                context,
                inode,
                *index_position,
                name.as_bytes(),
                cache,
            ),
        }
    }

    /// Returns the stored directory size plus the two synthesized entries, widened to `usize`.
    pub(in squashfs) fn stored_size_plus_dot_entries(&self) -> usize {
        let stored = match self {
            Self::Basic { inode } => u64::from(inode.stored_size_plus_dot_entries()),
            Self::Extended { inode, .. } => u64::from(inode.stored_size_plus_dot_entries()),
        };
        usize::try_from(stored).expect("a 32-bit directory size fits in usize")
    }

    /// Returns the directory's stored content length without `.` and `..`.
    pub(in squashfs) fn content_len(&self) -> usize {
        self.stored_size_plus_dot_entries()
            .saturating_sub(OWN_ENTRIES_OFFSET)
    }

    /// Returns whether the directory is an extended directory with at least one index entry.
    pub(in squashfs) fn has_index(&self) -> bool {
        matches!(self, Self::Extended { inode, .. } if inode.index_count() > 0)
    }

    /// Reads `out.len()` decoded directory bytes starting at logical byte `offset`.
    pub(in squashfs) fn read_bytes_at(
        &self,
        context: ReadContext<'_>,
        offset: usize,
        out: &mut [u8],
    ) -> Result<()> {
        match self {
            Self::Basic { .. } => unreachable!("basic directories never attach a page cache"),
            Self::Extended {
                inode,
                index_position,
            } => dir::read_bytes_at(context, inode, *index_position, offset, out),
        }
    }
}

/// A decoded inode record: the header and the body its type word selects.
///
/// The variable-length parts the body points at, such as a block list or a symlink target,
/// are not read here; the record keeps only the positions where they start.
#[derive(Clone)]
pub(in squashfs) struct InodeRecord {
    header: InodeHeader,
    body: InodeBody,
}

impl InodeRecord {
    /// Reads the header and the body that its type word selects, without reading any
    /// variable-length part.
    ///
    /// The type word must name a known kind and the inode number must be non-zero; the mode
    /// must not restate the type, and both id indexes must fit the id table.
    /// An extended file must not state a negative size, and a symlink target must fit one page.
    /// Each failure names the field it rejects; a truncated header or body fails at the read.
    pub(in squashfs) fn read(
        reader: &mut MetadataReader<'_>,
        super_block: &SuperBlock,
    ) -> Result<Self> {
        let mut header_bytes = [0u8; size_of::<InodeHeader>()];
        reader.read_exact(&mut header_bytes)?;
        let header =
            InodeHeader::decode(&header_bytes).expect("the header buffer is exactly its size");

        let kind = InodeKind::from_inode_type(header.inode_type())
            .ok_or_else(|| errno!(EINVAL, "the inode type is unknown"))?;
        if header.inode_number() == 0 {
            return Err(errno!(EINVAL, "the inode number is zero"));
        }
        if header.mode() & S_IFMT != 0 {
            return Err(errno!(EIO, "the mode restates the inode type"));
        }
        if header.uid_index() >= super_block.no_ids() || header.gid_index() >= super_block.no_ids()
        {
            return Err(errno!(EINVAL, "an id index is past the id table's count"));
        }

        let body = match kind {
            InodeKind::File => {
                let mut body_bytes = [0u8; size_of::<RegInode>()];
                reader.read_exact(&mut body_bytes)?;
                let reg_inode =
                    RegInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::File {
                    reg_inode,
                    block_list_position: reader.position(),
                }
            }
            InodeKind::Dir => {
                let mut body_bytes = [0u8; size_of::<DirInode>()];
                reader.read_exact(&mut body_bytes)?;
                let dir_inode =
                    DirInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::Dir { dir_inode }
            }
            InodeKind::ExtendedFile => {
                let mut body_bytes = [0u8; size_of::<LRegInode>()];
                reader.read_exact(&mut body_bytes)?;
                let lreg_inode =
                    LRegInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                // The image states the length unsigned; the high bit states a negative one.
                if lreg_inode.file_size() > i64::MAX as u64 {
                    return Err(errno!(EINVAL, "the file size is negative"));
                }
                InodeBody::ExtendedFile {
                    lreg_inode,
                    block_list_position: reader.position(),
                }
            }
            InodeKind::ExtendedDir => {
                let mut body_bytes = [0u8; size_of::<LDirInode>()];
                reader.read_exact(&mut body_bytes)?;
                let ldir_inode =
                    LDirInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::ExtendedDir {
                    ldir_inode,
                    index_position: reader.position(),
                }
            }
            InodeKind::Symlink | InodeKind::ExtendedSymlink => {
                let mut body_bytes = [0u8; size_of::<SymlinkInode>()];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    SymlinkInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                if inode.symlink_size() as usize > PAGE_SIZE {
                    return Err(errno!(EINVAL, "the symlink target is longer than a page"));
                }
                let target_position = reader.position();
                if kind == InodeKind::ExtendedSymlink {
                    InodeBody::ExtendedSymlink {
                        inode,
                        target_position,
                    }
                } else {
                    InodeBody::Symlink {
                        inode,
                        target_position,
                    }
                }
            }
            InodeKind::BlockDevice | InodeKind::CharDevice => {
                let mut body_bytes = [0u8; size_of::<DeviceInode>()];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    DeviceInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::Device { inode }
            }
            InodeKind::ExtendedBlockDevice | InodeKind::ExtendedCharDevice => {
                let mut body_bytes = [0u8; size_of::<LDeviceInode>()];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    LDeviceInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::ExtendedDevice { inode }
            }
            InodeKind::Fifo | InodeKind::Socket => {
                let mut body_bytes = [0u8; size_of::<IpcInode>()];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    IpcInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::Ipc { inode }
            }
            InodeKind::ExtendedFifo | InodeKind::ExtendedSocket => {
                let mut body_bytes = [0u8; size_of::<LIpcInode>()];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    LIpcInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::ExtendedIpc { inode }
            }
        };

        Ok(Self { header, body })
    }

    pub(in squashfs) fn header(&self) -> &InodeHeader {
        &self.header
    }

    pub(in squashfs) fn body(&self) -> &InodeBody {
        &self.body
    }

    pub(in squashfs) fn file(&self) -> FileBody<'_> {
        match &self.body {
            InodeBody::File {
                reg_inode,
                block_list_position,
            } => FileBody::Basic {
                inode: reg_inode,
                block_list_position: *block_list_position,
            },
            InodeBody::ExtendedFile {
                lreg_inode,
                block_list_position,
            } => FileBody::Extended {
                inode: lreg_inode,
                block_list_position: *block_list_position,
            },
            _ => panic!("file() called on a {:?} inode", self.kind()),
        }
    }

    /// Returns the directory body of a directory inode.
    pub(in squashfs) fn dir(&self) -> DirBody<'_> {
        match &self.body {
            InodeBody::Dir { dir_inode } => DirBody::Basic { inode: dir_inode },
            InodeBody::ExtendedDir {
                ldir_inode,
                index_position,
            } => DirBody::Extended {
                inode: ldir_inode,
                index_position: *index_position,
            },
            _ => panic!("dir() called on a {:?} inode", self.kind()),
        }
    }

    /// Returns a symbolic link's body and the position of its first target byte.
    fn symlink(&self) -> (&SymlinkInode, MetadataRef) {
        match &self.body {
            InodeBody::Symlink {
                inode,
                target_position,
            }
            | InodeBody::ExtendedSymlink {
                inode,
                target_position,
            } => (inode, *target_position),
            _ => panic!("symlink() called on a {:?} inode", self.kind()),
        }
    }

    /// Reads the symbolic link's target bytes from the image.
    pub(in squashfs) fn symlink_target(&self, context: ReadContext<'_>) -> Result<Vec<u8>> {
        let (inode, target_position) = self.symlink();
        let mut reader = MetadataReader::new(context, target_position);
        let mut target = vec![0u8; inode.symlink_size() as usize];
        reader.read_exact(&mut target)?;

        Ok(target)
    }

    /// Returns the inode's xattr index, or `None` when the inode states none.
    ///
    /// A stated `NO_XATTR_INDEX` is the image's no-attribute marker and becomes `None`.
    /// A basic body states no index; an extended body states one in its fixed part,
    /// except an extended symbolic link, whose index follows the target bytes and so
    /// is read after skipping the target length.
    pub(in squashfs) fn xattr_index(&self, context: ReadContext<'_>) -> Result<Option<u32>> {
        let index = match &self.body {
            InodeBody::File { .. }
            | InodeBody::Dir { .. }
            | InodeBody::Symlink { .. }
            | InodeBody::Device { .. }
            | InodeBody::Ipc { .. } => None,
            InodeBody::ExtendedFile { lreg_inode, .. } => Some(lreg_inode.xattr_index()),
            InodeBody::ExtendedDir { ldir_inode, .. } => Some(ldir_inode.xattr_index()),
            InodeBody::ExtendedDevice { inode } => Some(inode.xattr_index()),
            InodeBody::ExtendedIpc { inode } => Some(inode.xattr_index()),
            InodeBody::ExtendedSymlink {
                inode,
                target_position,
            } => {
                let mut reader = MetadataReader::new(context, *target_position);
                let mut target = vec![0u8; inode.symlink_size() as usize];
                reader.read_exact(&mut target)?;
                let mut index_bytes = [0u8; size_of::<u32>()];
                reader.read_exact(&mut index_bytes)?;
                Some(u32::from_le_bytes(index_bytes))
            }
        };

        Ok(index.filter(|index| *index != NO_XATTR_INDEX))
    }

    pub(in squashfs) fn kind(&self) -> InodeKind {
        InodeKind::from_inode_type(self.header.inode_type())
            .expect("the type word was checked when the record was read")
    }

    pub(in squashfs) fn inode_number(&self) -> u64 {
        u64::from(self.header.inode_number())
    }
}
