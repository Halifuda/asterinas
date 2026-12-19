// SPDX-License-Identifier: MPL-2.0

//! The on-disk records of a Squashfs 4.0 image.
//!
//! Every record describes a fixed-width on-disk value with no I/O, no allocation, and no state.
//! Plain `Pod` wire records are decoded directly by layout on the reader side (such as via
//! `MetadataReader::read_val`).
//! Records with format invariants or explicit decoders (`SuperBlock`, `FragmentEntry`,
//! `XattrIdTableHeader`, `XattrIdEntry`, `MetadataBlockHeader`, `SizeWord`, and `BlockListEntry`)
//! provide `decode` and return `None` on invalid input.
//! Multi-byte fields are little endian on the image; a `Pod` record's bytes are its fields,
//! and a transforming record decodes field by field.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | `block` | The length-and-compression word in front of every stored block |
//! | `dir` | Directory headers, directory entries, and directory index entries |
//! | `fragment` | The fragment entry |
//! | `inode` | The inode reference, the record header, and the inode record bodies |
//! | `metadata_ref` | The position of a byte inside a metadata stream |
//! | `superblock` | The 96-byte superblock and the geometry it states |
//! | `table_ref` | The eight-byte reference, decoded and built from its parts |
//! | `xattr` | The xattr id table, its id entries, and the attribute entries and values |

// The image is little endian, and a `Pod` record's bytes are its fields, so the host's
// byte order must match; a non-`Pod` record spells `from_le_bytes` at each field.
#[cfg(not(target_endian = "little"))]
compile_error!("Squashfs stores its records little endian; this target would misread them");

pub(super) mod block;
pub(super) mod dir;
pub(super) mod fragment;
pub(super) mod inode;
pub(super) mod metadata_ref;
pub(super) mod superblock;
pub(super) mod table_ref;
pub(super) mod xattr;
