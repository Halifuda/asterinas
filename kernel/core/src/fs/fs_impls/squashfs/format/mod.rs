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
//! | `dir` | Directory headers and directory entries |
//! | `fragment` | The fragment entry and the index entry that names its metadata block |
//! | `inode` | The inode reference, the record header, and the inode record bodies |
//! | `superblock` | The 96-byte superblock and the geometry it states |
//! | `table_ref` | The eight-byte encoding that table-relative references share |
//! | `xattr` | The xattr id table, its id entries, and the attribute entries and values |

#![short_vis_path::add(squashfs)]

pub(in squashfs) mod block;
pub(in squashfs) mod dir;
pub(in squashfs) mod fragment;
pub(in squashfs) mod inode;
pub(in squashfs) mod superblock;
pub(in squashfs) mod table_ref;
pub(in squashfs) mod xattr;

/// Assert that the fields of a record tile it without a gap or an overlap.
///
/// Fields are given as `(position, width)` pairs in record order. The first starts at
/// byte zero, each later one starts where the previous ends, and the last ends at
/// `<Record>::SIZE`. A broken layout fails to compile, naming the constants that disagree.
macro_rules! assert_tiles {
    ($record:ty, $(($pos:expr, $width:expr)),+ $(,)?) => {
        assert_tiles!(@walk $record, 0, $(($pos, $width)),+);
    };
    (@walk $record:ty, $end:expr, ($pos:expr, $width:expr) $(, ($rest_pos:expr, $rest_width:expr))* $(,)?) => {
        ostd::const_assert!($end == $pos);
        assert_tiles!(@walk $record, $pos + $width $(, ($rest_pos, $rest_width))*);
    };
    (@walk $record:ty, $end:expr $(,)?) => {
        ostd::const_assert!($end == <$record>::SIZE);
    };
}

pub(in squashfs) use assert_tiles;
