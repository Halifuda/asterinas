// SPDX-License-Identifier: MPL-2.0

//! Listing and fetching one inode's extended attributes from the xattr data area.
//!
//! An inode names its attributes through the xattr id table, and one id entry names
//! a group: a starting position, a count, and the group's stored byte count.
//! The group's records follow each other in the xattr data area until the count is
//! used up, with no separator between them.
//! This module walks that run twice, once to list names and once to find one name's
//! value; both walks read through `MetadataReader` and keep no name or value after
//! the call.
//! The group facts come from `XattrGroup`, which the id table produced, so this
//! module never looks up an id index itself.
//! The count is the only bound on the walk: the image never cross-checks it against
//! the group's stored bytes, so a count larger than the records runs to the metadata
//! chain's end, where the read fails with `EIO`.
//!
//! # Listing
//!
//! ```text
//! list(visibility, writer)
//!   |
//!   v
//! size_query = writer.avail() == 0    // fixed once, before the first entry
//!   |
//!   v
//! MetadataReader::new(group.entry_list_position())
//!   |
//!   v
//! per entry, count = group.entry_count():
//!   read 4 bytes -> entry header: type word | name length
//!   read name length bytes -> the bare name
//!   |
//!   +- prefix outside 0..=2, or bits 9-15 set -> skip the name output
//!   +- visibility User and prefix trusted. -> skip the name output
//!   +- visibility Trusted -> user., trusted., and security. are all visible
//!   +- visible entry -> length = prefix length + name length + 1
//!   |    +- size_query -> add the length to the total, write nothing
//!   |    +- length > writer.avail() -> ERANGE before the name is written
//!   |    +- otherwise -> write prefix, name, NUL
//!   |
//!   v
//! read 4 bytes -> value header: stored length   <-- both paths meet here
//! skip stored length bytes -> the value, or the 8-byte out-of-line reference
//!   ... side: skipped and visible entries read the value header and skip the
//!              stored bytes alike, so the next entry stays aligned
//!   ... side: the skip uses the stored length as stated; an out-of-line entry
//!              states 8 so the next entry stays aligned
//!   |
//!   v
//! return the bytes written, or the total length when nothing was written
//! ```
//!
//! # Getting one value
//!
//! ```text
//! get(full_name, writer)
//!   |
//!   v
//! split the full name at its prefix: user. / trusted. / security.
//!   |  the bare name is the rest of the full name
//!   v
//! per entry:
//!   read 4 bytes -> entry header
//!   read the name -> compare prefix and bare name byte for byte
//!   |
//!   +- no match -> skip the value header and stored bytes, read the next entry
//!   +- match -> stop here, regardless of bits 9-15
//!   |
//!   v
//! read 4 bytes -> value header: stored length
//!   |
//!   +- inline -> the value length is the stored length, then that many bytes follow
//!   +- out-of-line (bit 8) -> ignore the stored length and read the next 8 bytes as
//!      an XattrRef counted from the xattr data area's position:
//!        MetadataRef::from_xattr_ref(reference, group.xattr_table_start())
//!          -> None is bad image bytes -> EIO
//!          -> MetadataReader at that position
//!          -> 4-byte stored length, then that many value bytes
//!   |
//!   v
//! writer.avail() == 0 -> return the value length, write nothing
//! value length > writer.avail() -> ERANGE
//! copy the value -> return its length
//!   ... side: no entry matches -> ENODATA
//! ```
//!
//! The image defines only the `user.`, `trusted.`, and `security.` prefixes.
//! `system.` would reach this walk because the VFS accepts it, and with no handler
//! in the image such a lookup would run out of entries and end in `ENODATA`.
//! Linux returns `EOPNOTSUPP` at its handler lookup, so `get_xattr_impl` refuses
//! `XattrNamespace::System` before this reader is asked.
//! Any other prefix cannot name an entry through the VFS; if one reaches the walk
//! anyway, no prefix matches and the walk ends in `ENODATA`.
//! Reserved type bits do not hide an entry from the value lookup: the listing skips
//! it, but the value lookup ignores bits 9-15: it compares the low 8 bits and the
//! bare name, and reads bit 8 only to choose the value form.
//!
//! The reader borrows the image, one decompression handle, and the shared metadata
//! cache for the length of one call; it holds no image of its own and caches nothing.

#![short_vis_path::add(squashfs)]

use super::{
    super::format::xattr::{XATTR_TRUSTED_PREFIX, XattrEntryHeader, XattrRef, XattrValueHeader},
    decompress::Decompressor,
    image::Image,
    metadata::{MetadataReader, MetadataRef},
    metadata_cache::MetadataCache,
    xattr_id::XattrGroup,
};
use crate::prelude::*;

/// Users: XattrGroupReader::get.
const XATTR_VALUE_LEN_LIMIT: usize = 1 << 31;

/// Skips stored bytes in 512-byte chunks, so an image-stated length never sizes an
/// allocation.
fn skip_stored_bytes(reader: &mut MetadataReader<'_>, len: usize) -> Result<()> {
    let mut chunk = [0u8; 512];
    let mut remaining = len;
    while remaining > 0 {
        let take = remaining.min(chunk.len());
        reader.read_exact(&mut chunk[..take])?;
        remaining -= take;
    }
    Ok(())
}

/// Copies stored bytes to the writer in 512-byte chunks.
fn write_stored_bytes(
    reader: &mut MetadataReader<'_>,
    writer: &mut VmWriter,
    len: usize,
) -> Result<()> {
    let mut chunk = [0u8; 512];
    let mut remaining = len;
    while remaining > 0 {
        let take = remaining.min(chunk.len());
        reader.read_exact(&mut chunk[..take])?;
        writer.write_fallible(&mut VmReader::from(&chunk[..take]))?;
        remaining -= take;
    }
    Ok(())
}

/// Selects which prefixes a listing makes visible.
///
/// It keeps the namespace decision above this layer: the VFS passes one namespace
/// per call, and a caller without `CAP_SYS_ADMIN` must not see `trusted.*`.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) enum XattrVisibility {
    /// Shows `user.*` and `security.*` and hides `trusted.*`.
    User,
    /// Shows every prefix.
    Trusted,
}

/// Walks one inode's xattr group for a listing or a single value.
///
/// Holds the group's position, count, and data-area start, and borrows the mount's
/// metadata read path for one call, so no name or value outlives the call.
pub(in squashfs) struct XattrGroupReader<'a> {
    group: XattrGroup,
    image: &'a Image,
    metadata_cache: &'a MetadataCache,
    decompressor: &'a Decompressor,
}

impl<'a> XattrGroupReader<'a> {
    /// Binds one group to the mount's read path.
    pub(in squashfs) fn new(
        group: XattrGroup,
        image: &'a Image,
        metadata_cache: &'a MetadataCache,
        decompressor: &'a Decompressor,
    ) -> Self {
        Self {
            group,
            image,
            metadata_cache,
            decompressor,
        }
    }

    /// Lists the names visible under `visibility` and returns the bytes written.
    ///
    /// A writer with no space at the start of the call receives nothing and the
    /// return value is the total length the names need; any other writer too small
    /// for the next name fails with `ERANGE` before that name is written.
    pub(in squashfs) fn list(
        &self,
        visibility: XattrVisibility,
        writer: &mut VmWriter,
    ) -> Result<usize> {
        let size_query = writer.avail() == 0;
        let mut reader = MetadataReader::new(
            self.image,
            self.metadata_cache,
            self.decompressor,
            self.group.entry_list_position(),
        );
        let mut total = 0;

        for _ in 0..self.group.entry_count() {
            let mut header_bytes = [0u8; XattrEntryHeader::SIZE];
            reader.read_exact(&mut header_bytes)?;
            let header =
                XattrEntryHeader::decode(&header_bytes).expect("the entry header is four bytes");

            let mut name = vec![0u8; header.stored_name_len()];
            reader.read_exact(&mut name)?;

            if let Some(prefix) = header.prefix_name().filter(|_| !header.has_reserved_bits()) {
                let visible = match visibility {
                    XattrVisibility::User => prefix != XATTR_TRUSTED_PREFIX,
                    XattrVisibility::Trusted => true,
                };
                if visible {
                    let needed = prefix.len() + name.len() + 1;
                    if size_query {
                        total += needed;
                    } else if needed > writer.avail() {
                        return_errno_with_message!(
                            Errno::ERANGE,
                            "the xattr list buffer is too small"
                        );
                    } else {
                        writer.write_fallible(&mut VmReader::from(prefix.as_bytes()))?;
                        writer.write_fallible(&mut VmReader::from(name.as_slice()))?;
                        writer.write_val(&0u8)?;
                        total += needed;
                    }
                }
            }

            // Both the skipped and the visible entries consume the value, or the next
            // entry would start inside it.
            let mut value_header_bytes = [0u8; XattrValueHeader::SIZE];
            reader.read_exact(&mut value_header_bytes)?;
            let value_header = XattrValueHeader::decode(&value_header_bytes)
                .expect("the value header is four bytes");
            skip_stored_bytes(&mut reader, value_header.stored_value_len())?;
        }

        Ok(total)
    }

    /// Writes one attribute's value and returns its length.
    ///
    /// A writer with no space receives nothing and the return value is the value's
    /// length; a writer too small for the value fails with `ERANGE`.
    pub(in squashfs) fn get(&self, full_name: &str, writer: &mut VmWriter) -> Result<usize> {
        // The VFS hands over a full name whose first component is the prefix.
        let prefix_len = full_name.find('.').map_or(full_name.len(), |dot| dot + 1);
        let (prefix, bare_name) = full_name.split_at(prefix_len);

        let mut reader = MetadataReader::new(
            self.image,
            self.metadata_cache,
            self.decompressor,
            self.group.entry_list_position(),
        );

        for _ in 0..self.group.entry_count() {
            let mut header_bytes = [0u8; XattrEntryHeader::SIZE];
            reader.read_exact(&mut header_bytes)?;
            let header =
                XattrEntryHeader::decode(&header_bytes).expect("the entry header is four bytes");

            let mut name = vec![0u8; header.stored_name_len()];
            reader.read_exact(&mut name)?;

            let mut value_header_bytes = [0u8; XattrValueHeader::SIZE];
            reader.read_exact(&mut value_header_bytes)?;
            let value_header = XattrValueHeader::decode(&value_header_bytes)
                .expect("the value header is four bytes");

            // The reserved bits do not hide an entry from this walk; only the prefix
            // and the bare name are compared.
            let matched =
                header.prefix_name() == Some(prefix) && name.as_slice() == bare_name.as_bytes();
            if !matched {
                skip_stored_bytes(&mut reader, value_header.stored_value_len())?;
                continue;
            }

            let (value_position, value_len) = if header.is_out_of_line() {
                let mut reference_bytes = [0u8; XattrRef::SIZE];
                reader.read_exact(&mut reference_bytes)?;
                let reference =
                    XattrRef::decode(&reference_bytes).expect("the reference is eight bytes");
                let position =
                    MetadataRef::from_xattr_ref(&reference, self.group.xattr_table_start())
                        .ok_or_else(|| {
                            Error::with_message(
                                Errno::EIO,
                                "the out-of-line reference does not resolve",
                            )
                        })?;

                let mut value_reader = MetadataReader::new(
                    self.image,
                    self.metadata_cache,
                    self.decompressor,
                    position,
                );
                let mut value_bytes = [0u8; XattrValueHeader::SIZE];
                value_reader.read_exact(&mut value_bytes)?;
                let value_header =
                    XattrValueHeader::decode(&value_bytes).expect("the value header is four bytes");
                (value_reader.position(), value_header.stored_value_len())
            } else {
                (reader.position(), value_header.stored_value_len())
            };

            if value_len >= XATTR_VALUE_LEN_LIMIT {
                return_errno_with_message!(Errno::EIO, "the xattr value does not fit an int");
            }
            if writer.avail() == 0 {
                return Ok(value_len);
            }
            if value_len > writer.avail() {
                return_errno_with_message!(Errno::ERANGE, "the xattr value buffer is too small");
            }

            let mut value_reader = MetadataReader::new(
                self.image,
                self.metadata_cache,
                self.decompressor,
                value_position,
            );
            write_stored_bytes(&mut value_reader, writer, value_len)?;
            return Ok(value_len);
        }

        return_errno_with_message!(Errno::ENODATA, "the attribute is not in the group");
    }
}
