#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Compute: the spec of a permanent virtual machine and the facts placement
//! and validation read from it.

use canaveral_domain_cluster::{
    PermanentReservation, PermanentWork, ReportPermit, Resources, WorkloadKind,
};
use canaveral_domain_foundation::{
    architecture, attachments, ErrorCode, ImageRef, PermanentState, ProjectScope, SecretRef,
    Version, VolumeRef,
};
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
pub fn vm_workload_kind(boot: &VmBoot) -> WorkloadKind {
    match boot {
        VmBoot::Linux { .. } => WorkloadKind::General,
        VmBoot::Macos { .. } => WorkloadKind::MacosGuest,
        VmBoot::Windows { .. } => WorkloadKind::WindowsGuest,
    }
}

/// Whether a virtual machine spec is valid on its own: a bootable image for
/// a platform its architecture supports, and bounded attachments.
pub fn vm_valid(vm: &VmSpec) -> bool {
    let boot = match vm.boot {
        VmBoot::Linux { image } => !image.id.is_nil(),
        VmBoot::Macos { image } => !image.id.is_nil() && vm.architecture == "aarch64",
        VmBoot::Windows {
            install_media,
            uefi,
            vtpm,
        } => !install_media.id.is_nil() && uefi && vtpm && vm.architecture == "x86_64",
    };
    boot && architecture(&vm.architecture) && attachments(&vm.volumes, &vm.secrets)
}

/// The volumes a virtual machine attaches.
pub fn vm_volume_ids(vm: &VmSpec) -> BTreeSet<Uuid> {
    vm.volumes.iter().map(|volume| volume.id).collect()
}

/// Virtual machines have one workload and restart on every exit.
pub fn vm_exit_restarts(container: Option<u16>) -> Result<bool, ErrorCode> {
    match container {
        None => Ok(true),
        Some(_) => Err(ErrorCode::InvalidRequest),
    }
}

/// Committed facts a protected lease can bind to. Composition supplies these
/// from the execution view at one revision.
pub struct VmLeaseFacts {
    pub runnable: bool,
    pub permit: Option<ReportPermit>,
    pub reservation: Option<PermanentReservation>,
    pub reservation_revision: Option<Version>,
    pub project: ProjectScope,
    pub state: PermanentState,
    pub generation: Version,
    pub volumes_ready: bool,
}

impl VmLeaseFacts {
    pub fn binds(&self, project: ProjectScope, work: PermanentWork) -> bool {
        self.runnable
            && self.permit == Some(work.permit)
            && self.reservation
                == Some(PermanentReservation {
                    object: work.object,
                    replica: work.replica,
                    generation: work.generation(),
                    node: work.node(),
                })
            && self.reservation_revision == work.permit.reservation_revision
            && self.project == project
            && self.state != PermanentState::Deleting
            && self.generation == work.generation()
            && self.volumes_ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain_cluster::{NodeActor, PermanentProtection};
    use canaveral_domain_foundation::{Collection, Object, PermanentKind};

    #[test]
    fn a_protected_lease_binds_only_to_current_runnable_vm_facts() {
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        };
        let object = Object {
            collection: Collection::Permanent {
                project,
                resource_kind: PermanentKind::Vm,
            },
            id: Uuid::from_u128(3),
        };
        let node = NodeActor {
            node_id: Uuid::from_u128(4),
            incarnation: 2,
        };
        let permit = ReportPermit {
            id: 8,
            reservation_revision: Some(7),
            protection: PermanentProtection::Local,
            node,
            generation: 1,
        };
        let work = PermanentWork {
            object,
            replica: 0,
            permit,
        };
        let facts = VmLeaseFacts {
            runnable: true,
            permit: Some(permit),
            reservation: Some(PermanentReservation {
                object,
                replica: 0,
                generation: 1,
                node,
            }),
            reservation_revision: permit.reservation_revision,
            project,
            state: PermanentState::Desired,
            generation: 1,
            volumes_ready: true,
        };
        assert!(facts.binds(project, work));
        assert!(!facts.binds(project, PermanentWork { replica: 1, ..work }));
        assert!(!facts.binds(
            ProjectScope {
                project_id: Uuid::from_u128(5),
                ..project
            },
            work
        ));
        for stale in [
            VmLeaseFacts {
                runnable: false,
                ..facts
            },
            VmLeaseFacts {
                permit: Some(ReportPermit { id: 9, ..permit }),
                ..facts
            },
            VmLeaseFacts {
                reservation: None,
                ..facts
            },
            VmLeaseFacts {
                reservation_revision: Some(9),
                ..facts
            },
            VmLeaseFacts {
                state: PermanentState::Deleting,
                ..facts
            },
            VmLeaseFacts {
                generation: 2,
                ..facts
            },
            VmLeaseFacts {
                volumes_ready: false,
                ..facts
            },
        ] {
            assert!(!stale.binds(project, work));
        }
    }

    #[test]
    fn a_vm_exit_restarts_unless_it_names_a_container() {
        assert_eq!(vm_exit_restarts(None), Ok(true));
        assert_eq!(vm_exit_restarts(Some(0)), Err(ErrorCode::InvalidRequest));
    }
}
