// SPDX-License-Identifier: MPL-2.0

//! The on-disk records of a Squashfs 4.0 image.
//!
//! Every record decodes a fixed-width value from bytes the caller already holds: no I/O,
//! no allocation, no state, and a decode either hands back a checked value or returns
//! `None`. Multi-byte fields are little endian on the image; a `Pod` record's bytes are
//! its fields, and a transforming record decodes field by field.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | `block` | The length-and-compression word in front of every stored block |
//! | `dir` | Directory headers, directory entries, and directory index entries |
//! | `fragment` | The fragment entry and the index entry that names its metadata block |
//! | `inode` | The inode reference, the record header, and the inode record bodies |
//! | `metadata_ref` | The position of a byte inside a metadata stream |
//! | `superblock` | The 96-byte superblock and the geometry it states |
//! | `table_ref` | The eight-byte reference, decoded and built from its parts |
//! | `xattr` | The xattr id table, its id entries, and the attribute entries and values |

#![short_vis_path::add(squashfs)]

// The image's records are little endian, and a `Pod` record's bytes are its fields, so
// the host's byte order has to be the image's. A record that is not `Pod` still spells
// out `from_le_bytes` at each field, so its byte order does not depend on the host.
#[cfg(not(target_endian = "little"))]
compile_error!("Squashfs stores its records little endian; this target would misread them");

pub(in squashfs) mod block;
pub(in squashfs) mod dir;
pub(in squashfs) mod fragment;
pub(in squashfs) mod inode;
pub(in squashfs) mod metadata_ref;
pub(in squashfs) mod superblock;
pub(in squashfs) mod table_ref;
pub(in squashfs) mod xattr;
