// SPDX-License-Identifier: MPL-2.0

//! Directory lookup and listing for Squashfs inodes.

use core::cmp::Ordering;

use super::{
    super::{
        format::dir::MAX_NAME_LEN,
        fs::Squashfs,
        image::{DOT_ENTRY_OFFSET, DirBody, DirWalkMode, InodeRecord, OWN_ENTRIES_OFFSET},
    },
    SquashfsInode,
};
use crate::{
    fs::{file::InodeType, utils::DirentVisitor, vfs::inode::Inode},
    prelude::*,
};

impl SquashfsInode {
    pub(in super::super) fn lookup_impl(&self, name: &str) -> Result<Arc<dyn Inode>> {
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
            if let Some(inode) = fs.lookup_cached_inode(entry.inode_number()) {
                return Ok(inode);
            }

            let record = fs.read_checked_record(entry.inode_ref())?;
            // A bad xattr index makes the inode unusable here, as it does in stat and
            // the xattr paths, so a lookup by name fails with the same error.
            validate_xattr_index(&fs, &record)?;
            let inode_number = record.inode_number();
            let fs_weak = Arc::downgrade(&fs);
            let fs_error_record = fs.fs_error_record().clone();
            let inode = Arc::new_cyclic(|self_weak| {
                SquashfsInode::new(record, fs_weak.clone(), self_weak, fs_error_record)
                    .expect("the page cache is installed before its pages are read")
            });

            return Ok(fs.cache_inode(inode_number, inode));
        }

        Err(errno!(ENOENT, "the name is not in the directory"))
    }

    pub(in super::super) fn readdir_impl(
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
}

/// The result of visiting the synthesized `.` and `..` entries.
struct DotEntries {
    /// The external offset the listing has reached.
    next: usize,
    /// Whether both synthesized entries have been visited.
    complete: bool,
}

/// Validates the inode's xattr index, so a bad index fails at stat or open rather than at the
/// first getxattr.
fn validate_xattr_index(fs: &Squashfs, record: &InodeRecord) -> Result<()> {
    let context = fs.read_context();
    let Some(xattr_table) = fs.xattrs() else {
        return Ok(());
    };
    let Some(xattr_index) = record.xattr_index(context)? else {
        return Ok(());
    };
    xattr_table.lookup(xattr_index, context)?;
    Ok(())
}
