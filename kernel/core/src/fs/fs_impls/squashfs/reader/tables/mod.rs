// SPDX-License-Identifier: MPL-2.0

//! The five tables and the one reader each: the spec's inode, directory, fragment, id, and
//! xattr tables.

pub(super) mod dir;
pub(super) mod fragment;
pub(super) mod id;
pub(super) mod inode_record;
pub(super) mod xattr;
