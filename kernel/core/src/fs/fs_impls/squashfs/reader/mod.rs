// SPDX-License-Identifier: MPL-2.0

//! Reading an image: its bytes, its metadata stream, and the records built on them.
//!
//! Everything that reads the image lives here; the layer holds no VFS state.
//!
//! # Module map
//! | Submodule | Responsibility |
//! |---|---|
//! | `data` | The block lists and the decompressed blocks they name, with the index that shortens a walk |
//! | `decompress` | The mount's handle on decompression |
//! | `image` | [`Image`], the opened image and the bound every read obeys |
//! | `metadata` | Metadata refs and reads that cross block boundaries |
//! | `metadata_cache` | The bounded cache of decompressed metadata blocks, reclaimed by CLOCK |
//! | `tables` | The five tables and the one reader each: inode, directory, fragment, id, and xattr |

#![short_vis_path::add(squashfs)]

mod data;
mod decompress;
mod image;
mod metadata;
mod metadata_cache;
mod tables;

pub(in squashfs) use self::{
    data::{
        block_list::{BlockListCursor, DataBlockKind},
        data_cache::DataCache,
        meta_index::{BlockListStart, MetaIndex},
    },
    decompress::{Decompressor, GZIP_COMPRESSION_ID},
    image::Image,
    metadata::{MetadataReader, MetadataRef},
    metadata_cache::MetadataCache,
    tables::{
        dir::{DirCursor, DirWalkMode},
        fragment::FragmentTable,
        id::IdTable,
        inode_record::{DirBody, InodeBody, InodeRecord, SECTOR_SHIFT},
        xattr::{XattrGroupReader, XattrIdTable, XattrVisibility},
    },
};
