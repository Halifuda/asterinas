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
//! the block list of a regular file, begins; nothing separates them on the image.
//!
//! Reading a record is also the first place an inode is checked against the mount:
//! the id indexes it carries have to fit the id table the mount loaded,
//! and the permission bits must not restate the type the type word already names.
//! The resulting value is the `InodeRecord` the rest of the mount carries,
//! already validated against the superblock the mount accepted.

#![short_vis_path::add(squashfs)]

use super::{
    super::format::{
        inode::{DirInode, InodeHeader, InodeKind, RegInode},
        superblock::SuperBlock,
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
    /// Owner: InodeBody. Users: InodeRecord::body.
    Dir {
        /// Owner: InodeBody. Users: InodeRecord::body.
        dir_inode: DirInode,
    },
}

/// Produced by: InodeRecord::read. Users: SquashfsInode, fs::Squashfs.
#[derive(Clone)]
pub(in squashfs) struct InodeRecord {
    header: InodeHeader,
    body: InodeBody,
}

impl InodeRecord {
    /// Caller: fs::Squashfs::open, SquashfsInode::lookup_impl. Callee: InodeHeader::decode,
    /// RegInode::decode, DirInode::decode, InodeKind::from_inode_type.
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
            _ => {
                return_errno_with_message!(
                    Errno::EINVAL,
                    "the inode type is not read by this mount"
                );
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
        let reg_inode = match &self.body {
            InodeBody::Dir { .. } => return Ok(()),
            InodeBody::File { reg_inode, .. } => reg_inode,
        };
        if reg_inode.fragment_index() == RegInode::NO_FRAGMENT_MARKER {
            return Ok(());
        }

        let block_size = image.super_block().block_size();
        if (reg_inode.file_size() as usize).is_multiple_of(block_size) {
            return_errno_with_message!(
                Errno::EINVAL,
                "a fragmented file's size is a block-size multiple"
            );
        }

        if reg_inode.fragment_index() >= fragments.count() {
            return_errno_with_message!(
                Errno::EIO,
                "the fragment index is past the fragment table's count"
            );
        }

        // Resolve the entry now, so an unreadable or undecodable entry fails at stat/open
        // rather than at the first tail read (F-07/F-08).
        fragments.lookup(
            reg_inode.fragment_index(),
            image,
            metadata_cache,
            decompressor,
        )?;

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
    pub(in squashfs) fn file(&self) -> (&RegInode, MetadataRef) {
        let file = match &self.body {
            InodeBody::File {
                reg_inode,
                block_list_position,
            } => Some((reg_inode, *block_list_position)),
            InodeBody::Dir { .. } => None,
        };

        file.expect("a directory inode has no file body")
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
