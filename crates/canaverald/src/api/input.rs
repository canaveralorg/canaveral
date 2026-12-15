use super::{
    body, cluster, compute, container, environment, identity, network, storage, Endpoint, Ids,
};
use crate::ApiResult;
use axum::{extract::Request, http::Method};
use canaveral_domain::*;

/// An owner adapter's decoded command, or the request given back when the
/// endpoint is not the owner's.
pub(super) type Decoded = Result<ApiResult<Mutation>, Box<Request>>;

input!(PermanentWrite { spec: serde_json::Value, manager: Option<PermanentManager> });
input!(PermanentManagementPut {
    manager: PermanentManager
});

pub(super) fn fingerprint(
    mutation: &Mutation,
    actor: Actor,
    version: Option<u64>,
) -> ApiResult<Fingerprint> {
    let canonical = match mutation {
        Mutation::RedeemSetup { display_name, .. } => {
            serde_json::to_vec(&(version, actor, display_name))
        }
        Mutation::VerifyHostname { route, .. } => serde_json::to_vec(&(version, route)),
        _ => serde_json::to_vec(&(version, mutation)),
    }
    .map_err(|_| ErrorCode::Internal)?;
    Ok(Fingerprint::of(&canonical))
}

pub(super) fn name(value: String) -> ApiResult<String> {
    if value.chars().count() > 128 || value.trim().is_empty() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(value)
}

pub(crate) fn timed(seconds: Option<u32>, mutation: Mutation) -> Mutation {
    Mutation::RelativeTime {
        seconds,
        mutation: Box::new(mutation),
    }
}

/// The command of a write. The owner adapters decode their own endpoints
/// first; the shared code decodes the rest.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: Ids,
    node: Option<canaveral_domain::Node>,
    request: Request,
) -> ApiResult<Mutation> {
    let request = match identity::mutation(endpoint, method, &ids, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    let request = match cluster::mutation(endpoint, method, &ids, node, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    let request = match network::mutation(endpoint, method, &ids, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    let request = match storage::mutation(endpoint, method, &ids, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    let request = match compute::mutation(endpoint, method, &ids, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    let request = match container::mutation(endpoint, method, &ids, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    let request = match environment::mutation(endpoint, method, &ids, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    // The remaining permanent resources (routes) share the decoding of the
    // virtual machines and services.
    let request = match permanent(endpoint, method, &ids, request).await {
        Ok(mutation) => return mutation,
        Err(request) => *request,
    };
    drop(request);
    match (endpoint, method) {
        (_, &Method::DELETE) => Ok(Mutation::Delete {
            object: endpoint.object(&ids)?,
        }),
        _ => Err(ErrorCode::Internal.into()),
    }
}

/// The command of a permanent resource write, shared by every permanent
/// kind. The request comes back for an endpoint that is not one.
pub(super) async fn permanent(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    use Endpoint::*;
    match (endpoint, method) {
        (PermanentItem(_), &Method::PUT | &Method::PATCH | &Method::DELETE)
        | (PermanentManagement(_), &Method::PUT) => {
            Ok(decode_permanent(endpoint, method, ids, request).await)
        }
        _ => Err(Box::new(request)),
    }
}

async fn decode_permanent(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> ApiResult<Mutation> {
    use Endpoint::*;
    Ok(match (endpoint, method) {
        (PermanentItem(_), &Method::PUT) => {
            let input: PermanentWrite = body(request).await?;
            Mutation::CreatePermanent {
                object: endpoint.object(ids)?,
                spec: Box::new(PermanentSpec::decode_write(input.spec)?),
                manager: input.manager.unwrap_or_default(),
            }
        }
        (PermanentItem(_), &Method::PATCH) => {
            let input: PermanentWrite = body(request).await?;
            Mutation::EditPermanent {
                object: endpoint.object(ids)?,
                patch: input.spec,
                manager: input.manager.unwrap_or_default(),
            }
        }
        (PermanentItem(_), &Method::DELETE) => Mutation::DeletePermanent {
            object: endpoint.object(ids)?,
        },
        (PermanentManagement(_), &Method::PUT) => Mutation::ManagePermanent {
            object: endpoint.object(ids)?,
            manager: body::<PermanentManagementPut>(request).await?.manager,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}
