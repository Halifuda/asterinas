// SPDX-License-Identifier: MPL-2.0

//! The `squashfs` registration entry.
//!
//! [`SquashfsType`] publishes the name `squashfs`,
//! declares that the filesystem needs a disk, and answers a mount request;
//! [`init`] installs it in the registry.

use aster_systree::SysNode;

use super::fs::Squashfs;
use crate::{
    fs::vfs::{
        file_system::FileSystem,
        registry::{self, FsCreationCtx, FsProperties, FsType},
    },
    prelude::*,
};

/// Users: SquashfsType::name.
pub(super) const SQUASHFS_NAME: &str = "squashfs";

/// Produced by: SQUASHFS_TYPE. Users: registry::register.
pub(super) struct SquashfsType;

/// Users: fs_type::init.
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

/// Caller: fs_impls::init. Callee: registry::register.
pub(in crate::fs::fs_impls) fn init() {
    registry::register(&SQUASHFS_TYPE).unwrap();
}
