//! Compute: the spec of a permanent virtual machine and the facts placement
//! and validation read from it.

use crate::{ImageRef, Resources, SecretRef, VolumeRef, WorkloadKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "platform",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum VmBoot {
    Linux {
        image: ImageRef,
    },
    Macos {
        image: ImageRef,
    },
    Windows {
        install_media: ImageRef,
        uefi: bool,
        vtpm: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmSpec {
    pub architecture: String,
    pub resources: Resources,
    pub boot: VmBoot,
    pub volumes: Vec<VolumeRef>,
    pub secrets: Vec<SecretRef>,
}

/// The workload kind a virtual machine places as, from its boot platform.
pub(crate) fn vm_workload_kind(boot: &VmBoot) -> WorkloadKind {
    match boot {
        VmBoot::Linux { .. } => WorkloadKind::General,
        VmBoot::Macos { .. } => WorkloadKind::MacosGuest,
        VmBoot::Windows { .. } => WorkloadKind::WindowsGuest,
    }
}

/// Whether a virtual machine spec is valid on its own: a bootable image for
/// a platform its architecture supports, and bounded attachments.
pub(crate) fn vm_valid(vm: &VmSpec) -> bool {
    let boot = match vm.boot {
        VmBoot::Linux { image } => !image.id.is_nil(),
        VmBoot::Macos { image } => !image.id.is_nil() && vm.architecture == "aarch64",
        VmBoot::Windows {
            install_media,
            uefi,
            vtpm,
        } => !install_media.id.is_nil() && uefi && vtpm && vm.architecture == "x86_64",
    };
    boot && crate::permanent::architecture(&vm.architecture)
        && crate::permanent::attachments(&vm.volumes, &vm.secrets)
}

/// The volumes a virtual machine attaches.
pub(crate) fn vm_volume_ids(vm: &VmSpec) -> BTreeSet<Uuid> {
    vm.volumes.iter().map(|volume| volume.id).collect()
}
