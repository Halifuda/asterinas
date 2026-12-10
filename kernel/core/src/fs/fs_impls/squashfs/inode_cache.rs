// SPDX-License-Identifier: MPL-2.0

//! The inode cache of one mount: the inode instances it has handed out.
//!
//! One image record can be reached through several directory entries, and the VFS
//! attaches state to the inode object rather than to the record, so this cache keeps at
//! most one live instance per inode number. Entries are weak, so it never keeps an inode,
//! its page cache, or the mount alive, and it dies with the mount.

#![short_vis_path::add(squashfs)]

use alloc::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};

use crate::{fs::vfs::inode::Inode, prelude::*};

pub(in squashfs) struct InodeCache {
    entries: Mutex<BTreeMap<u64, Weak<dyn Inode>>>,
}

impl InodeCache {
    pub(in squashfs) fn new() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    pub(in squashfs) fn lookup(&self, inode_number: u64) -> Option<Arc<dyn Inode>> {
        self.entries
            .lock()
            .get(&inode_number)
            .and_then(|inode| inode.upgrade())
    }

    pub(in squashfs) fn insert(&self, inode_number: u64, inode: Arc<dyn Inode>) -> Arc<dyn Inode> {
        let mut entries = self.entries.lock();
        if let Some(winner) = entries.get(&inode_number).and_then(|inode| inode.upgrade()) {
            return winner;
        }

        entries.insert(inode_number, Arc::downgrade(&inode));
        inode
    }
}
