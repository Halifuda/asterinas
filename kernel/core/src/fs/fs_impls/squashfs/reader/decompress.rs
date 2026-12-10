// SPDX-License-Identifier: MPL-2.0

//! Where the mount's decompression lives.
//!
//! A Squashfs image stores every block independently, so a reader needs one operation: a
//! mount-wide handle that turns a stored block into the bytes it was written from. This
//! mount decompresses gzip blocks with `miniz_oxide`; each payload is a complete zlib
//! stream, and nothing else about the codec leaks into this module.

#![short_vis_path::add(squashfs)]

use miniz_oxide::{
    DataFormat, MZFlush, MZStatus,
    inflate::stream::{InflateState, inflate},
};

use crate::prelude::*;

/// Name the one compression id whose blocks reach the decompressor.
///
/// The mount rejects every other id, and an uncompressed block is copied by
/// its reader instead of being decompressed.
pub(in squashfs) const GZIP_COMPRESSION_ID: u16 = 1;

/// The mount's decompressor: the compression id it accepts and the operation that inflates one
/// stored block.
pub(in squashfs) struct Decompressor {
    compression_id: u16,
}

impl Decompressor {
    /// Creates the handle that inflates blocks stored with `compression_id`.
    pub(in squashfs) fn new(compression_id: u16) -> Self {
        Self { compression_id }
    }

    pub(in squashfs) fn decompress(&self, stored: &[u8], out: &mut [u8]) -> Result<usize> {
        debug_assert!(
            self.compression_id == GZIP_COMPRESSION_ID,
            "only a gzip block reaches the decompressor"
        );

        // Each call inflates independently: a Squashfs block carries its own zlib stream.
        let mut state = InflateState::new_boxed(DataFormat::Zlib);
        let mut input = stored;
        let mut written = 0;
        loop {
            let result = inflate(&mut state, input, &mut out[written..], MZFlush::None);
            input = &input[result.bytes_consumed..];
            written += result.bytes_written;

            match result.status {
                Ok(MZStatus::StreamEnd) => return Ok(written),
                Ok(MZStatus::Ok) => {}
                // A Squashfs block carries no preset dictionary, so this is a corrupt block.
                Ok(MZStatus::NeedDict) | Err(_) => {
                    return_errno_with_message!(Errno::EIO, "the stored block does not inflate")
                }
            }
            if result.bytes_consumed == 0 && result.bytes_written == 0 {
                return_errno_with_message!(
                    Errno::EIO,
                    "the stored block ends before its stream does"
                );
            }
        }
    }
}
