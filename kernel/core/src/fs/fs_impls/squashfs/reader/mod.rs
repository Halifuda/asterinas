// SPDX-License-Identifier: MPL-2.0

//! Reading an image: its bytes, its metadata stream, and the records built on them.
//!
//! Everything that reads the image lives here; the layer holds no VFS state.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`context`] | The mount's read path, borrowed for one call |
//! | [`data`] | The block lists, their decompressed blocks, and the index that shortens a walk |
//! | [`decompress`] | The mount's handle on decompression |
//! | [`image`] | [`Image`], the opened image and the bound every read obeys |
//! | [`metadata`] | The reads that cross metadata block boundaries |
//! | [`metadata_cache`] | The bounded cache of decompressed metadata blocks, reclaimed by CLOCK |
//! | [`tables`] | The five tables, each with the reader that walks it |

mod context;
mod data;
mod decompress;
mod image;
mod metadata;
mod metadata_cache;
mod tables;

pub(super) use self::{
    context::ReadContext,
    data::{
        block_list::{BlockListCursor, DataBlockKind},
        data_cache::DataCache,
        meta_index::{BlockListStart, MetaIndex},
    },
    decompress::Decompressor,
    image::Image,
    metadata::MetadataReader,
    metadata_cache::MetadataCache,
    tables::{
        dir::{DOT_ENTRY_OFFSET, DirWalkMode, OWN_ENTRIES_OFFSET},
        fragment::FragmentTable,
        id::IdTable,
        inode_record::{DirBody, InodeBody, InodeRecord, SECTOR_SHIFT},
        xattr::{XattrGroupReader, XattrIdTable, XattrVisibility},
    },
};
