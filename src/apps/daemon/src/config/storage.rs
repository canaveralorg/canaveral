//! Composition of the storage host. The local volume engine and
//! substitutions enter the host through the same storage port. Linux
//! control hosts can drive their own detached copies. The service worker
//! owns the separate attachment and writer lifecycle.

use crate::storage_host::{StorageHost, VolumeDriver};
use canaveral_domain::NodeActor;

/// Register a storage driver with the storage host of `node`.
pub fn storage_host<D: VolumeDriver>(node: NodeActor, driver: D) -> StorageHost<D> {
    StorageHost::new(node, driver)
}

/// Register the local volume engine on its private root.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn local_storage_host(
    node: NodeActor,
    root: std::path::PathBuf,
    limits: canaveral_volume::Limits,
) -> StorageHost<crate::storage_host::local::LocalVolumeDriver> {
    storage_host(
        node,
        crate::storage_host::local::LocalVolumeDriver::new(root, limits),
    )
}

#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
#[path = "storage_worker.rs"]
mod worker;

#[cfg(test)]
#[path = "storage_substitution.rs"]
mod substitution;
