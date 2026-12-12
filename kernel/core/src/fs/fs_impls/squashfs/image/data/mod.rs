// SPDX-License-Identifier: MPL-2.0

//! Data blocks, fragment blocks, and the index that finds them quickly.
//!
//! The block lists name the bytes; [`data_cache`] decompresses and holds them.

pub(super) mod block_list;
pub(super) mod data_cache;
pub(super) mod meta_index;
