// SPDX-License-Identifier: MPL-2.0

//! Reading an image: its bytes, its metadata stream, and the records built on them.
//!
//! Everything that reads the image lives here; the layer holds no VFS state.
//!
//! # Module map
//! | Submodule | Responsibility |
//! |---|---|
//! | `block_list` | A regular file's block list and the data blocks it names |
//! | `data_cache` | The bounded cache of decompressed data and fragment blocks |
//! | `decompress` | The mount's handle on decompression |
//! | `dir` | Walking a directory's content into entries |
//! | `fragment` | The fragment table and the fragment blocks it names |
//! | `id` | The id table that names owners and groups |
//! | `image` | [`Image`](image::Image), the opened image and the bound every read obeys |
//! | `inode_record` | Reading an inode record out of the metadata stream |
//! | `meta_index` | The index of a large file's block list, which shortens the walk to one block |
//! | `metadata` | Metadata refs and reads that cross block boundaries |
//! | `metadata_cache` | The bounded cache of decompressed metadata blocks, reclaimed by CLOCK |
//! | `xattr` | Walking one inode's attribute group for a listing or a value |
//! | `xattr_id` | The xattr id table that names an inode's group of attributes |

#![short_vis_path::add(squashfs)]

pub(in squashfs) mod block_list;
pub(in squashfs) mod data_cache;
pub(in squashfs) mod decompress;
pub(in squashfs) mod dir;
pub(in squashfs) mod fragment;
pub(in squashfs) mod id;
pub(in squashfs) mod image;
pub(in squashfs) mod inode_record;
pub(in squashfs) mod meta_index;
pub(in squashfs) mod metadata;
pub(in squashfs) mod metadata_cache;
pub(in squashfs) mod xattr;
pub(in squashfs) mod xattr_id;
