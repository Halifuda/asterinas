// SPDX-License-Identifier: MPL-2.0

//! The five tables of the format and the reader that walks each: the inode, directory,
//! fragment, id, and xattr tables.

pub(super) mod dir;
pub(super) mod fragment;
pub(super) mod id;
pub(super) mod inode_record;
pub(super) mod xattr;
