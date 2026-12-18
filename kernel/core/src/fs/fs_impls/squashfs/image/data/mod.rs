// SPDX-License-Identifier: MPL-2.0

//! Data blocks, fragment blocks, and the [`meta_index`] that finds them quickly.
//!
//! The block lists name the bytes; [`meta_index`] shortens a long list's walk, and
//! [`data_cache`] decompresses and holds the blocks.

pub(super) mod block_list;
pub(super) mod data_cache;
pub(super) mod meta_index;
