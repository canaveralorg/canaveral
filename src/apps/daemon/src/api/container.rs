//! Container's HTTP adapter: the operations of `src/core/compute/backends/container/domain/api/container.yaml`.
//!
//! The six service operations and the service output read. They run on the
//! shared permanent resource code in `api.rs` and `input.rs`, bound here for
//! `PermanentKind::Service`; `output` answers getService when the caller asks
//! for a replica's output. The node-protocol output messages
//! (`container_output::Read` and `Tail`) are not part of the contract.

mod output;

use super::{input::Decoded, Binding, Endpoint, Ids, Read, State};
use crate::ApiResult;
use axum::{extract::Request, http::Method};
use canaveral_api::OperationId;
use canaveral_domain::*;

pub(super) const BINDINGS: &[Binding] = &[
    (
        OperationId::ListServices,
        Endpoint::PermanentList(PermanentKind::Service),
    ),
    (
        OperationId::GetService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::CreateService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::EditService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::DeleteService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::ManageService,
        Endpoint::PermanentManagement(PermanentKind::Service),
    ),
];

/// Endpoints served outside `query` and `mutation`: none.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[];

/// Container's reads. `None` for an endpoint Container does not read.
pub(super) async fn query<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    ids: &Ids,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::PermanentList(PermanentKind::Service) => Read::List,
        Endpoint::PermanentItem(PermanentKind::Service) => {
            Read::Response(output::get(state, actor, endpoint.object(ids)?, query).await?)
        }
        _ => return Ok(None),
    }))
}

/// Container's commands. The request comes back for an endpoint Container
/// does not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    match endpoint {
        Endpoint::PermanentItem(PermanentKind::Service)
        | Endpoint::PermanentManagement(PermanentKind::Service) => {
            super::input::permanent(endpoint, method, ids, request).await
        }
        _ => Err(Box::new(request)),
    }
}
