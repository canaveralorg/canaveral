//! Compute's HTTP adapter: the operations of `src/core/compute/domain/api/compute.yaml`.
//!
//! The six virtual machine operations. They run on the shared permanent
//! resource code in `api.rs` and `input.rs`, bound here for
//! `PermanentKind::Vm`; power stays with Access's lifecycle capabilities.

use super::{input::Decoded, Binding, Endpoint, Ids, Read};
use crate::ApiResult;
use axum::{extract::Request, http::Method};
use canaveral_api::OperationId;
use canaveral_domain::*;

pub(super) const BINDINGS: &[Binding] = &[
    (
        OperationId::ListVms,
        Endpoint::PermanentList(PermanentKind::Vm),
    ),
    (
        OperationId::GetVm,
        Endpoint::PermanentItem(PermanentKind::Vm),
    ),
    (
        OperationId::CreateVm,
        Endpoint::PermanentItem(PermanentKind::Vm),
    ),
    (
        OperationId::EditVm,
        Endpoint::PermanentItem(PermanentKind::Vm),
    ),
    (
        OperationId::DeleteVm,
        Endpoint::PermanentItem(PermanentKind::Vm),
    ),
    (
        OperationId::ManageVm,
        Endpoint::PermanentManagement(PermanentKind::Vm),
    ),
];

/// Endpoints served outside `query` and `mutation`: none.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[];

/// Compute's reads. `None` for an endpoint Compute does not read.
pub(super) fn query(endpoint: Endpoint, ids: &Ids) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::PermanentList(PermanentKind::Vm) => Read::List,
        Endpoint::PermanentItem(PermanentKind::Vm) => {
            Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?)))
        }
        _ => return Ok(None),
    }))
}

/// Compute's commands. The request comes back for an endpoint Compute does
/// not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    match endpoint {
        Endpoint::PermanentItem(PermanentKind::Vm)
        | Endpoint::PermanentManagement(PermanentKind::Vm) => {
            super::input::permanent(endpoint, method, ids, request).await
        }
        _ => Err(Box::new(request)),
    }
}

/// Preserve the public create fingerprint while choosing the committed placement class.
pub(super) async fn protect_vm_create(
    store: &impl Store,
    mutation: Mutation,
) -> ApiResult<Mutation> {
    let Mutation::CreatePermanent {
        object,
        spec,
        manager,
    } = mutation
    else {
        return Ok(mutation);
    };
    if spec.cluster_vm()
        && store
            .protected_vm_dispatch_available()
            .await
            .map_err(|_| ErrorCode::Unavailable)?
    {
        Ok(Mutation::CreateClusterVm {
            object,
            spec,
            manager,
        })
    } else {
        Ok(Mutation::CreatePermanent {
            object,
            spec,
            manager,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::testing::compute::{vm_object, vm_spec};
    use uuid::Uuid;

    struct DispatchGate(bool);

    impl Store for DispatchGate {
        async fn protected_vm_dispatch_available(&self) -> StorageResult<bool> {
            Ok(self.0)
        }

        async fn propose(&self, _: Command) -> StorageResult<Outcome> {
            unreachable!("classification does not commit")
        }

        async fn read(&self, _: Query) -> ReadResult<Versioned<View>> {
            unreachable!("classification only needs the dispatch gate")
        }

        async fn changes(&self, _: Scope, _: Cursor) -> ReadResult<Batch> {
            unreachable!("classification does not watch")
        }
    }

    #[tokio::test]
    async fn create_selects_cluster_placement_only_for_eligible_vms_after_activation() {
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(12),
            project_id: Uuid::from_u128(13),
        };
        let object = vm_object(project, Uuid::from_u128(14));
        let create = |spec| Mutation::CreatePermanent {
            object,
            spec: Box::new(spec),
            manager: PermanentManager::Direct,
        };
        let spec = vm_spec("x86_64");
        assert!(matches!(
            protect_vm_create(&DispatchGate(false), create(spec.clone())).await,
            Ok(Mutation::CreatePermanent { .. })
        ));
        assert!(matches!(
            protect_vm_create(&DispatchGate(true), create(spec.clone())).await,
            Ok(Mutation::CreateClusterVm { .. })
        ));
        let PermanentConfig::Vm(mut vm) = spec.workload.clone() else {
            unreachable!();
        };
        vm.volumes.push(VolumeRef {
            id: Uuid::from_u128(15),
        });
        let with_volume = PermanentSpec {
            workload: PermanentConfig::Vm(vm.clone()),
            ..spec.clone()
        };
        vm.volumes.clear();
        vm.boot = VmBoot::Macos {
            image: ImageRef {
                id: Uuid::from_u128(16),
            },
        };
        let macos = PermanentSpec {
            workload: PermanentConfig::Vm(vm),
            ..spec
        };
        for local in [with_volume, macos] {
            assert!(matches!(
                protect_vm_create(&DispatchGate(true), create(local)).await,
                Ok(Mutation::CreatePermanent { .. })
            ));
        }
    }
}
