// SPDX-License-Identifier: MPL-2.0

//! Reading an inode record out of the inode table.
//!
//! [`format::inode`](super::super::format::inode) decodes the fixed-width records the image states,
//! and nothing more:
//! it turns the bytes of a header or a body into a value,
//! and knows nothing of the stream around them.
//! This module assembles those records into one [`InodeRecord`]:
//! it follows the metadata stream from the position its caller resolved,
//! reads the 16-byte header every inode has,
//! and then reads the body the header's type word selects.
//! The body's width is what decides where the record's variable-length tail,
//! the block list of a regular file, the index array of an extended directory,
//! or a symbolic link's target bytes, begins; nothing separates them on the image.
//!
//! Reading a record is also the first place an inode is checked against the mount:
//! the id indexes it carries have to fit the id table the mount loaded,
//! and the permission bits must not restate the type the type word already names.
//! The resulting value is the `InodeRecord` the rest of the mount carries,
//! already validated against the superblock the mount accepted.

#![short_vis_path::add(squashfs)]

use super::{
    super::format::{
        inode::{
            DeviceInode, DirInode, InodeHeader, InodeKind, IpcInode, LDeviceInode, LDirInode,
            LIpcInode, LRegInode, RegInode, SymlinkInode,
        },
        superblock::{ImageOffset, SuperBlock},
    },
    decompress::Decompressor,
    fragment::FragmentTable,
    image::Image,
    metadata::{MetadataReader, MetadataRef},
    metadata_cache::MetadataCache,
};
use crate::prelude::*;

/// Mask the file type bits a mode word must leave zero.
const S_IFMT: u16 = 0o170_000;

/// Produced by: InodeRecord::read. Users: SquashfsInode, fs::Squashfs.
#[derive(Clone)]
pub(in squashfs) enum InodeBody {
    /// Owner: InodeBody. Users: InodeRecord::file.
    File {
        /// Owner: InodeBody. Users: InodeRecord::file.
        reg_inode: RegInode,
        /// Owner: InodeBody. Users: InodeRecord::file.
        block_list_position: MetadataRef,
    },
    /// Hold an extended regular file's body and where its block list starts.
    ExtendedFile {
        /// Hold the LREG body.
        lreg_inode: LRegInode,
        /// Hold the position of the first block list entry.
        block_list_position: MetadataRef,
    },
    /// Owner: InodeBody. Users: InodeRecord::body.
    Dir {
        /// Owner: InodeBody. Users: InodeRecord::body.
        dir_inode: DirInode,
    },
    /// Hold an extended directory's body and where its index array starts.
    ExtendedDir {
        /// Hold the LDIR body.
        ldir_inode: LDirInode,
        /// Hold the position of the first index entry.
        index_position: MetadataRef,
    },
    /// Hold a symbolic link's fixed body and where its target bytes begin.
    Symlink {
        /// Hold the symlink body.
        inode: SymlinkInode,
        /// Hold the position of the first target byte.
        target_position: MetadataRef,
    },
    /// Hold an extended symbolic link's fixed body and where its target bytes begin.
    ExtendedSymlink {
        /// Hold the symlink body.
        inode: SymlinkInode,
        /// Hold the position of the first target byte.
        target_position: MetadataRef,
    },
    /// Hold a block or character device's body.
    Device {
        /// Hold the device body.
        inode: DeviceInode,
    },
    /// Hold an extended block or character device's body.
    ExtendedDevice {
        /// Hold the extended device body.
        inode: LDeviceInode,
    },
    /// Hold a FIFO or socket's body.
    Ipc {
        /// Hold the IPC body.
        inode: IpcInode,
    },
    /// Hold an extended FIFO or socket's body.
    ExtendedIpc {
        /// Hold the extended IPC body.
        inode: LIpcInode,
    },
}

/// Hold a regular file's body and where its block list starts.
#[derive(Clone, Copy)]
pub(in squashfs) enum FileBody<'a> {
    /// Hold a basic regular file's body and block list position.
    Basic {
        /// Hold the REG body.
        inode: &'a RegInode,
        /// Hold the position of the first block list entry.
        block_list_position: MetadataRef,
    },
    /// Hold an extended regular file's body and block list position.
    Extended {
        /// Hold the LREG body.
        inode: &'a LRegInode,
        /// Hold the position of the first block list entry.
        block_list_position: MetadataRef,
    },
}

/// Count the 512-byte sectors an extended file's data occupies.
///
/// Subtract `sparse` from `file_size` and add 511 before the shift with `wrapping_sub`
/// and `wrapping_add`, so a sparse count above the file size wraps instead of rounding up.
fn sectors_allocated(file_size: u64, sparse: u64) -> usize {
    (file_size.wrapping_sub(sparse).wrapping_add(511) >> 9) as usize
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
            Self::Extended { inode, .. } => {
                let file_size = inode.file_size() as usize;
                if inode.fragment_index() == RegInode::NO_FRAGMENT_MARKER {
                    file_size.div_ceil(block_size)
                } else {
                    file_size / block_size
                }
            }
        }
    }

    /// Returns the expected decoded length of the last block.
    pub(in squashfs) fn last_block_expected_len(&self, block_size: usize) -> usize {
        match self {
            Self::Basic { inode, .. } => inode.last_block_expected_len(block_size),
            Self::Extended { inode, .. } => {
                if inode.fragment_index() != RegInode::NO_FRAGMENT_MARKER {
                    block_size
                } else {
                    let file_size = inode.file_size() as usize;
                    match file_size % block_size {
                        0 if file_size != 0 => block_size,
                        remainder => remainder,
                    }
                }
            }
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
        match self {
            Self::Basic {
                block_list_position,
                ..
            } => *block_list_position,
            Self::Extended {
                block_list_position,
                ..
            } => *block_list_position,
        }
    }

    /// Returns the fragment index, or the no-fragment marker.
    pub(in squashfs) fn fragment_index(&self) -> u32 {
        match self {
            Self::Basic { inode, .. } => inode.fragment_index(),
            Self::Extended { inode, .. } => inode.fragment_index(),
        }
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

    /// Returns the number of 512-byte sectors the file's data occupies.
    pub(in squashfs) fn nr_sectors_allocated(&self) -> usize {
        match self {
            Self::Basic { inode, .. } => (inode.file_size() as usize).div_ceil(512),
            Self::Extended { inode, .. } => sectors_allocated(inode.file_size(), inode.sparse()),
        }
    }
}

/// Hold a directory's body and, for an extended directory, its index position.
#[derive(Clone, Copy)]
pub(in squashfs) enum DirBody<'a> {
    /// Hold a basic directory's body.
    Basic {
        /// Hold the DIR body.
        inode: &'a DirInode,
    },
    /// Hold an extended directory's body and index position.
    Extended {
        /// Hold the LDIR body.
        inode: &'a LDirInode,
        /// Hold the position of the first index entry.
        index_position: MetadataRef,
    },
}

impl DirBody<'_> {
    /// Returns the parent directory's inode number.
    pub(in squashfs) fn parent_inode(&self) -> u32 {
        match self {
            Self::Basic { inode } => inode.parent_inode(),
            Self::Extended { inode, .. } => inode.parent_inode(),
        }
    }
}

/// Produced by: InodeRecord::read. Users: SquashfsInode, fs::Squashfs.
#[derive(Clone)]
pub(in squashfs) struct InodeRecord {
    header: InodeHeader,
    body: InodeBody,
}

impl InodeRecord {
    /// Caller: fs::Squashfs::open, SquashfsInode::lookup_impl. Callee: InodeHeader::decode,
    /// RegInode::decode, LRegInode::decode, DirInode::decode, LDirInode::decode,
    /// SymlinkInode::decode, DeviceInode::decode, LDeviceInode::decode, IpcInode::decode,
    /// LIpcInode::decode, InodeKind::from_inode_type.
    pub(in squashfs) fn read(
        reader: &mut MetadataReader<'_>,
        super_block: &SuperBlock,
    ) -> Result<Self> {
        let mut header_bytes = vec![0u8; InodeHeader::SIZE];
        reader.read_exact(&mut header_bytes)?;
        let header =
            InodeHeader::decode(&header_bytes).expect("the header buffer is exactly its size");

        let kind = InodeKind::from_inode_type(header.inode_type())
            .ok_or_else(|| Error::with_message(Errno::EINVAL, "the inode type is unknown"))?;
        if header.inode_number() == 0 {
            return_errno_with_message!(Errno::EINVAL, "the inode number is zero");
        }
        if header.mode() & S_IFMT != 0 {
            return_errno_with_message!(Errno::EIO, "the mode restates the inode type");
        }
        if header.uid_index() >= super_block.no_ids() || header.gid_index() >= super_block.no_ids()
        {
            return_errno_with_message!(Errno::EINVAL, "an id index is past the id table's count");
        }

        let body = match kind {
            InodeKind::File => {
                let mut body_bytes = vec![0u8; RegInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let reg_inode =
                    RegInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::File {
                    reg_inode,
                    block_list_position: reader.position(),
                }
            }
            InodeKind::Dir => {
                let mut body_bytes = vec![0u8; DirInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let dir_inode =
                    DirInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::Dir { dir_inode }
            }
            InodeKind::ExtendedFile => {
                let mut body_bytes = vec![0u8; LRegInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let lreg_inode =
                    LRegInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                // The image states the length unsigned; the high bit states a negative one.
                if lreg_inode.file_size() > i64::MAX as u64 {
                    return_errno_with_message!(Errno::EINVAL, "the file size is negative");
                }
                InodeBody::ExtendedFile {
                    lreg_inode,
                    block_list_position: reader.position(),
                }
            }
            InodeKind::ExtendedDir => {
                let mut body_bytes = vec![0u8; LDirInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let ldir_inode =
                    LDirInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::ExtendedDir {
                    ldir_inode,
                    index_position: reader.position(),
                }
            }
            InodeKind::Symlink | InodeKind::ExtendedSymlink => {
                let mut body_bytes = vec![0u8; SymlinkInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    SymlinkInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                if inode.symlink_size() as usize > PAGE_SIZE {
                    return_errno_with_message!(
                        Errno::EINVAL,
                        "the symlink target is longer than a page"
                    );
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
                let mut body_bytes = vec![0u8; DeviceInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    DeviceInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::Device { inode }
            }
            InodeKind::ExtendedBlockDevice | InodeKind::ExtendedCharDevice => {
                let mut body_bytes = vec![0u8; LDeviceInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    LDeviceInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::ExtendedDevice { inode }
            }
            InodeKind::Fifo | InodeKind::Socket => {
                let mut body_bytes = vec![0u8; IpcInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    IpcInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::Ipc { inode }
            }
            InodeKind::ExtendedFifo | InodeKind::ExtendedSocket => {
                let mut body_bytes = vec![0u8; LIpcInode::SIZE];
                reader.read_exact(&mut body_bytes)?;
                let inode =
                    LIpcInode::decode(&body_bytes).expect("the body buffer is exactly its size");
                InodeBody::ExtendedIpc { inode }
            }
        };

        Ok(Self { header, body })
    }

    /// Check the record's fragment index and file size against the mount's fragment table.
    ///
    /// A directory and a regular file without a fragment pass unchanged;
    /// a file whose size is a block-size multiple cannot also carry a fragment,
    /// a fragment index at or past the table's count fails,
    /// and a fragment entry that cannot be read or decoded fails here too.
    pub(in squashfs) fn validate_fragment(
        &self,
        fragments: &FragmentTable,
        image: &Image,
        metadata_cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<()> {
        let file = match &self.body {
            InodeBody::Dir { .. }
            | InodeBody::ExtendedDir { .. }
            | InodeBody::Symlink { .. }
            | InodeBody::ExtendedSymlink { .. }
            | InodeBody::Device { .. }
            | InodeBody::ExtendedDevice { .. }
            | InodeBody::Ipc { .. }
            | InodeBody::ExtendedIpc { .. } => return Ok(()),
            InodeBody::File { .. } | InodeBody::ExtendedFile { .. } => self.file(),
        };
        if file.fragment_index() == RegInode::NO_FRAGMENT_MARKER {
            return Ok(());
        }

        let block_size = image.super_block().block_size();
        if (file.file_size() as usize).is_multiple_of(block_size) {
            return_errno_with_message!(
                Errno::EINVAL,
                "a fragmented file's size is a block-size multiple"
            );
        }

        if file.fragment_index() >= fragments.count() {
            return_errno_with_message!(
                Errno::EIO,
                "the fragment index is past the fragment table's count"
            );
        }

        // Resolve the entry now, so an unreadable or undecodable entry fails at stat/open
        // rather than at the first tail read (F-07/F-08).
        fragments.lookup(file.fragment_index(), image, metadata_cache, decompressor)?;

        Ok(())
    }

    /// Caller: SquashfsInode::metadata_impl, mode_impl, atime_impl, mtime_impl,
    /// ctime_impl. Callee: none.
    pub(in squashfs) fn header(&self) -> &InodeHeader {
        &self.header
    }

    /// Caller: SquashfsInode::type_impl. Callee: none.
    pub(in squashfs) fn body(&self) -> &InodeBody {
        &self.body
    }

    /// Caller: SquashfsInode::read_page_async, size_impl. Callee: none.
    pub(in squashfs) fn file(&self) -> FileBody<'_> {
        let file = match &self.body {
            InodeBody::File {
                reg_inode,
                block_list_position,
            } => Some(FileBody::Basic {
                inode: reg_inode,
                block_list_position: *block_list_position,
            }),
            InodeBody::ExtendedFile {
                lreg_inode,
                block_list_position,
            } => Some(FileBody::Extended {
                inode: lreg_inode,
                block_list_position: *block_list_position,
            }),
            InodeBody::Dir { .. }
            | InodeBody::ExtendedDir { .. }
            | InodeBody::Symlink { .. }
            | InodeBody::ExtendedSymlink { .. }
            | InodeBody::Device { .. }
            | InodeBody::ExtendedDevice { .. }
            | InodeBody::Ipc { .. }
            | InodeBody::ExtendedIpc { .. } => None,
        };

        file.expect("a directory inode has no file body")
    }

    /// Returns the directory body of a directory inode.
    pub(in squashfs) fn dir(&self) -> DirBody<'_> {
        let dir = match &self.body {
            InodeBody::Dir { dir_inode } => Some(DirBody::Basic { inode: dir_inode }),
            InodeBody::ExtendedDir {
                ldir_inode,
                index_position,
            } => Some(DirBody::Extended {
                inode: ldir_inode,
                index_position: *index_position,
            }),
            InodeBody::File { .. }
            | InodeBody::ExtendedFile { .. }
            | InodeBody::Symlink { .. }
            | InodeBody::ExtendedSymlink { .. }
            | InodeBody::Device { .. }
            | InodeBody::ExtendedDevice { .. }
            | InodeBody::Ipc { .. }
            | InodeBody::ExtendedIpc { .. } => None,
        };

        dir.expect("a file inode has no directory body")
    }

    /// Returns a symbolic link's body and the position of its first target byte.
    pub(in squashfs) fn symlink(&self) -> (&SymlinkInode, MetadataRef) {
        let symlink = match &self.body {
            InodeBody::Symlink {
                inode,
                target_position,
            }
            | InodeBody::ExtendedSymlink {
                inode,
                target_position,
            } => Some((inode, *target_position)),
            _ => None,
        };

        symlink.expect("a non-symlink inode has no target")
    }

    /// Reads the symbolic link's target bytes from the image.
    pub(in squashfs) fn symlink_target(
        &self,
        image: &Image,
        metadata_cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<Vec<u8>> {
        let (inode, target_position) = self.symlink();
        let mut reader = MetadataReader::new(image, metadata_cache, decompressor, target_position);
        let mut target = vec![0u8; inode.symlink_size() as usize];
        reader.read_exact(&mut target)?;

        Ok(target)
    }

    /// Returns the inode's xattr index, or `None` when the inode states none.
    ///
    /// A stated `0xffff_ffff` is the image's no-attribute marker and becomes `None`.
    /// A basic body states no index; an extended body states one in its fixed part,
    /// except an extended symbolic link, whose index follows the target bytes and so
    /// is read after skipping the target length.
    pub(in squashfs) fn xattr_index(
        &self,
        image: &Image,
        metadata_cache: &MetadataCache,
        decompressor: &Decompressor,
    ) -> Result<Option<u32>> {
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
                let mut reader =
                    MetadataReader::new(image, metadata_cache, decompressor, *target_position);
                let mut target = vec![0u8; inode.symlink_size() as usize];
                reader.read_exact(&mut target)?;
                let mut index_bytes = [0u8; size_of::<u32>()];
                reader.read_exact(&mut index_bytes)?;
                Some(u32::from_le_bytes(index_bytes))
            }
        };

        Ok(index.filter(|index| *index != u32::MAX))
    }

    /// Caller: SquashfsInode::type_impl. Callee: InodeHeader::inode_type.
    pub(in squashfs) fn kind(&self) -> InodeKind {
        InodeKind::from_inode_type(self.header.inode_type())
            .expect("the type word was checked when the record was read")
    }

    /// Caller: SquashfsInode::ino_impl, fs::Squashfs::root_inode_impl.
    /// Callee: InodeHeader::inode_number.
    pub(in squashfs) fn inode_number(&self) -> u64 {
        u64::from(self.header.inode_number())
    }
}
