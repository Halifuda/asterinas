// SPDX-License-Identifier: MPL-2.0

//! The mount's read path, borrowed for one call.
//!
//! A read needs the opened image, the metadata cache, the decompressor, and the data
//! cache together. Bundling them as one copyable value keeps a reader's signature to the
//! position it starts at, and keeps the bundle out of the structures that outlive a call.

#![short_vis_path::add(squashfs)]

use super::{
    data::data_cache::DataCache, decompress::Decompressor, image::Image,
    metadata_cache::MetadataCache,
};

/// The four borrowed parts every read of the image goes through.
#[derive(Clone, Copy)]
pub(in squashfs) struct ReadContext<'a> {
    image: &'a Image,
    metadata_cache: &'a MetadataCache,
    decompressor: &'a Decompressor,
    data_cache: &'a DataCache,
}

impl<'a> ReadContext<'a> {
    /// Binds one mount's read path for the duration of a call.
    pub(in squashfs) fn new(
        image: &'a Image,
        metadata_cache: &'a MetadataCache,
        decompressor: &'a Decompressor,
        data_cache: &'a DataCache,
    ) -> Self {
        Self {
            image,
            metadata_cache,
            decompressor,
            data_cache,
        }
    }

    /// Returns the opened image.
    pub(in squashfs) fn image(&self) -> &'a Image {
        self.image
    }

    /// Returns the metadata cache.
    pub(in squashfs) fn metadata_cache(&self) -> &'a MetadataCache {
        self.metadata_cache
    }

    /// Returns the decompressor.
    pub(in squashfs) fn decompressor(&self) -> &'a Decompressor {
        self.decompressor
    }

    /// Returns the data cache.
    pub(in squashfs) fn data_cache(&self) -> &'a DataCache {
        self.data_cache
    }
}
