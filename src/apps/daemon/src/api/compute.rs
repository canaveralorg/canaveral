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
