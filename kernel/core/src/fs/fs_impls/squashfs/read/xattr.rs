// SPDX-License-Identifier: MPL-2.0

//! Listing and fetching one inode's extended attributes from the xattr data area.
//!
//! An inode names a group through the xattr id table; the group's records follow each other
//! in the data area until its entry count is used up, with no separator. This module walks
//! that run twice, once to list names and once to find one name's value, reading through
//! [`MetadataReader`] and keeping no name or value after the call. The count is the only
//! bound: a count past the records runs to the chain's end, where the read fails with EIO.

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

const XATTR_VALUE_LEN_LIMIT: usize = 1 << 31;

/// Holds the chunk every stored-byte copy reads through.
const STORED_COPY_CHUNK: usize = 512;

/// Receives the bytes a stored-byte copy reads, or throws them away.
enum StoredBytesSink<'w, 'a> {
    Skip,
    Writer(&'w mut VmWriter<'a>),
}

impl StoredBytesSink<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Skip => Ok(()),
            Self::Writer(writer) => {
                writer.write_fallible(&mut VmReader::from(bytes))?;
                Ok(())
            }
        }
    }
}

/// Copies stored bytes to the sink in `STORED_COPY_CHUNK`-byte chunks.
///
/// A value length is 32 bits and may reach 4 GiB, so it never sizes an allocation; a name
/// length is 16 bits and bounded by the entry header, so it may.
fn copy_stored_bytes(
    reader: &mut MetadataReader<'_>,
    sink: &mut StoredBytesSink<'_, '_>,
    len: usize,
) -> Result<()> {
    let mut chunk = [0u8; STORED_COPY_CHUNK];
    let mut remaining = len;
    while remaining > 0 {
        let take = remaining.min(STORED_COPY_CHUNK);
        reader.read_exact(&mut chunk[..take])?;
        sink.write(&chunk[..take])?;
        remaining -= take;
    }
    Ok(())
}

/// Reads the entry header that opens the next record.
fn next_entry_header(reader: &mut MetadataReader<'_>) -> Result<XattrEntryHeader> {
    let mut bytes = [0u8; XattrEntryHeader::SIZE];
    reader.read_exact(&mut bytes)?;
    Ok(XattrEntryHeader::decode(&bytes).expect("the entry header is four bytes"))
}

/// Reads the name that follows the entry header.
fn next_entry_name(reader: &mut MetadataReader<'_>, header: &XattrEntryHeader) -> Result<Vec<u8>> {
    let mut name = vec![0u8; header.stored_name_len()];
    reader.read_exact(&mut name)?;
    Ok(name)
}

/// Reads the value header that introduces the value's stored bytes.
fn next_value_header(reader: &mut MetadataReader<'_>) -> Result<XattrValueHeader> {
    let mut bytes = [0u8; XattrValueHeader::SIZE];
    reader.read_exact(&mut bytes)?;
    Ok(XattrValueHeader::decode(&bytes).expect("the value header is four bytes"))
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
            let header = next_entry_header(&mut reader)?;
            let name = next_entry_name(&mut reader, &header)?;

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
            let value_header = next_value_header(&mut reader)?;
            copy_stored_bytes(
                &mut reader,
                &mut StoredBytesSink::Skip,
                value_header.stored_value_len(),
            )?;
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
            let header = next_entry_header(&mut reader)?;
            let name = next_entry_name(&mut reader, &header)?;
            let value_header = next_value_header(&mut reader)?;

            // The reserved bits do not hide an entry from this walk; only the prefix
            // and the bare name are compared.
            let matched =
                header.prefix_name() == Some(prefix) && name.as_slice() == bare_name.as_bytes();
            if !matched {
                copy_stored_bytes(
                    &mut reader,
                    &mut StoredBytesSink::Skip,
                    value_header.stored_value_len(),
                )?;
                continue;
            }

            let (value_position, value_len) = if header.is_out_of_line() {
                let mut reference_bytes = [0u8; XattrRef::SIZE];
                reader.read_exact(&mut reference_bytes)?;
                let reference =
                    XattrRef::decode(&reference_bytes).expect("the reference is eight bytes");
                let position =
                    MetadataRef::from_xattr_ref(reference, self.group.xattr_table_start())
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
                let value_header = next_value_header(&mut value_reader)?;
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
            copy_stored_bytes(
                &mut value_reader,
                &mut StoredBytesSink::Writer(writer),
                value_len,
            )?;
            return Ok(value_len);
        }

        return_errno_with_message!(Errno::ENODATA, "the attribute is not in the group");
    }
}
