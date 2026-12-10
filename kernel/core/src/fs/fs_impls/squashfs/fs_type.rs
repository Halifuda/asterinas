// SPDX-License-Identifier: MPL-2.0

//! The `squashfs` registration entry.
//!
//! [`SquashfsType`] publishes the name `squashfs` and declares that the filesystem needs a disk.
//! It answers a mount request, and [`init`] installs it in the registry.

use aster_systree::SysNode;

use super::fs::Squashfs;
use crate::{
    fs::vfs::{
        file_system::FileSystem,
        registry::{self, FsCreationCtx, FsProperties, FsType},
    },
    prelude::*,
};

/// The name the type registers and is mounted by.
pub(super) const SQUASHFS_NAME: &str = "squashfs";

/// The `squashfs` filesystem type: it names itself, asks for a disk, and opens the image on
/// a mount request.
pub(super) struct SquashfsType;

/// The one value the registry holds; lookups and mounts reach the type through it.
pub(super) static SQUASHFS_TYPE: SquashfsType = SquashfsType;

impl FsType for SquashfsType {
    type Key = ();

    fn name(&self) -> &'static str {
        SQUASHFS_NAME
    }

    fn properties(&self) -> FsProperties {
        FsProperties::NEED_DISK
    }

    fn create(&self, fs_creation_ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        let device = fs_creation_ctx.resolve_block_device()?.clone();
        Squashfs::open(device).map(|fs| fs as Arc<dyn FileSystem>)
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> {
        None
    }
}

/// Registers the type, panicking if the registry already holds the name.
pub(in crate::fs::fs_impls) fn init() {
    registry::register(&SQUASHFS_TYPE).unwrap();
}
