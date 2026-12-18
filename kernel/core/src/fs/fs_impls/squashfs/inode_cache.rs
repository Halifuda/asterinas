// SPDX-License-Identifier: MPL-2.0

//! The inode cache of one mount: the inode instances it has handed out.

use crate::{fs::vfs::inode::Inode, prelude::*};

/// The inode cache of one mount: live inode instances held as weak references.
///
/// An inode with no other owner is freed; `insert` returns an existing live instance under
/// the same inode number, so racing callers share one instance per inode number.
pub(super) struct InodeCache {
    entries: Mutex<BTreeMap<u64, Weak<dyn Inode>>>,
}

impl InodeCache {
    pub(super) fn new() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn lookup(&self, inode_number: u64) -> Option<Arc<dyn Inode>> {
        self.entries
            .lock()
            .get(&inode_number)
            .and_then(|inode| inode.upgrade())
    }

    pub(super) fn insert(&self, inode_number: u64, inode: Arc<dyn Inode>) -> Arc<dyn Inode> {
        let mut entries = self.entries.lock();
        if let Some(winner) = entries.get(&inode_number).and_then(|inode| inode.upgrade()) {
            return winner;
        }

        entries.insert(inode_number, Arc::downgrade(&inode));
        inode
    }
}
