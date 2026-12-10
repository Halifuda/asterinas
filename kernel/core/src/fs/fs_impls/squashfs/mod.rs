// SPDX-License-Identifier: MPL-2.0

//! A read-only Squashfs 4.0 implementation.
//!
//! A Squashfs image packs a whole directory tree into one compressed byte range on a
//! block device: metadata blocks hold the inode and directory tables, and file data lives
//! in blocks whose lengths a per-file list names. Nothing is writable, so every VFS
//! operation either reads the image or refuses.
//!
//! Layers depend one way only: the VFS calls down into the readers, which call the format.
//!
//! # Data model
//!
//! One mount is one `Squashfs` value over one opened image. The image and the metadata cache
//! feed the table readers in [`reader`], and each reader returns records from [`format`].
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`format`] | The on-disk records, decoded from bytes without I/O or allocation |
//! | [`fs`] | The filesystem state one instance owns and the validation a mount performs |
//! | [`fs_type`] | The `squashfs` registration entry |
//! | [`impl_for_vfs`] | The `FileSystem`, `Inode`, and `FileOps` implementations |
//! | [`inode`] | One inode's state and the page cache behind a regular file |
//! | [`inode_cache`] | The per-mount inode cache that keeps one inode object per image record |
//! | [`reader`] | Reading the image, its metadata stream, and the records built on them |

mod format;
mod fs;
mod fs_type;
mod impl_for_vfs;
mod inode;
mod inode_cache;
mod reader;

pub(in crate::fs::fs_impls) use self::fs_type::init;
