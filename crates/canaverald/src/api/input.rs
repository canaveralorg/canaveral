use super::{body, cluster, identity, network, required, Endpoint, Ids};
use crate::ApiResult;
use axum::{extract::Request, http::Method};
use canaveral_domain::*;
use uuid::Uuid;

/// An owner adapter's decoded command, or the request given back when the
/// endpoint is not the owner's.
pub(super) type Decoded = Result<ApiResult<Mutation>, Box<Request>>;

input!(EphemeralRenew {
    ttl_seconds: u32,
    generation: u64
});
input!(EphemeralGeneration { generation: u64 });
input!(EphemeralSubmit {
    kind: EphemeralKind,
    image: String,
    image_source: ImageSource,
    architecture: String,
    workload_kind: WorkloadKind,
    resources: Resources,
    duration_seconds: u32,
    access: std::collections::BTreeSet<NetworkAccess>,
    priority: u8,
    preemptible: bool,
    queue_ttl_seconds: Option<u32>,
});
input!(VolumeGrow { size_bytes: u64 });
input!(VolumeRecoveryInput {
    copy_id: Uuid,
    epoch: u64
});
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
    use Endpoint::*;
    Ok(match (endpoint, method) {
        (ClearVolumeHold, &Method::PUT) | (DiscardVolumeCopy, &Method::PUT) => {
            let input: VolumeRecoveryInput = body(request).await?;
            let object = endpoint.object(&ids)?;
            if matches!(endpoint, ClearVolumeHold) {
                Mutation::ClearVolumeHold {
                    object,
                    copy_id: input.copy_id,
                    epoch: input.epoch,
                }
            } else {
                Mutation::DiscardVolumeCopy {
                    object,
                    copy_id: input.copy_id,
                    epoch: input.epoch,
                }
            }
        }
        (Volume, &Method::PUT) => Mutation::CreateVolume {
            object: endpoint.object(&ids)?,
            spec: body::<VolumeSpec>(request).await?,
        },
        (Volume, &Method::PATCH) => Mutation::GrowVolume {
            object: endpoint.object(&ids)?,
            size_bytes: body::<VolumeGrow>(request).await?.size_bytes,
        },
        (Volume, &Method::DELETE) => Mutation::DeleteVolume {
            object: endpoint.object(&ids)?,
        },
        (PermanentItem(_), &Method::PUT) => {
            let input: PermanentWrite = body(request).await?;
            Mutation::CreatePermanent {
                object: endpoint.object(&ids)?,
                spec: Box::new(PermanentSpec::decode_write(input.spec)?),
                manager: input.manager.unwrap_or_default(),
            }
        }
        (PermanentItem(_), &Method::PATCH) => {
            let input: PermanentWrite = body(request).await?;
            Mutation::EditPermanent {
                object: endpoint.object(&ids)?,
                patch: input.spec,
                manager: input.manager.unwrap_or_default(),
            }
        }
        (PermanentItem(_), &Method::DELETE) => Mutation::DeletePermanent {
            object: endpoint.object(&ids)?,
        },
        (PermanentManagement(_), &Method::PUT) => Mutation::ManagePermanent {
            object: endpoint.object(&ids)?,
            manager: body::<PermanentManagementPut>(request).await?.manager,
        },
        (EphemeralRequest, &Method::PUT) => {
            let input: EphemeralSubmit = body(request).await?;
            timed(
                input.queue_ttl_seconds,
                Mutation::SubmitEphemeral {
                    project: ids.project()?,
                    request_id: required(ids.request_id)?,
                    spec: EphemeralSpec {
                        kind: input.kind,
                        image: input.image,
                        image_source: input.image_source,
                        architecture: input.architecture,
                        workload_kind: input.workload_kind,
                        resources: input.resources,
                        duration_seconds: input.duration_seconds,
                        access: input.access,
                        priority: input.priority,
                        preemptible: input.preemptible,
                        queue_deadline: 0,
                    },
                },
            )
        }
        (CancelEphemeral, &Method::PUT) => Mutation::CancelEphemeral {
            project: ids.project()?,
            request_id: required(ids.request_id)?,
            generation: body::<EphemeralGeneration>(request).await?.generation,
        },
        (RenewEphemeral, &Method::PUT) => {
            let input: EphemeralRenew = body(request).await?;
            timed(
                Some(input.ttl_seconds),
                Mutation::RenewEphemeral {
                    project: ids.project()?,
                    request_id: required(ids.request_id)?,
                    generation: input.generation,
                    deadline: 0,
                },
            )
        }
        (ReleaseEphemeral, &Method::PUT) => Mutation::ReleaseEphemeral {
            project: ids.project()?,
            request_id: required(ids.request_id)?,
            generation: body::<EphemeralGeneration>(request).await?.generation,
        },
        (OrganisationEphemeralCeiling, &Method::PUT) => Mutation::SetEphemeralCeiling {
            organisation_id: ids.organisation()?,
            policy: body(request).await?,
        },
        (OrganisationEphemeralPolicy, &Method::PUT) => Mutation::SetEphemeralPolicy {
            scope: EphemeralScope::Organisation {
                organisation_id: ids.organisation()?,
            },
            policy: body(request).await?,
        },
        (ProjectEphemeralPolicy, &Method::PUT) => Mutation::SetEphemeralPolicy {
            scope: EphemeralScope::Project {
                project: ids.project()?,
            },
            policy: body(request).await?,
        },
        (_, &Method::DELETE) => Mutation::Delete {
            object: endpoint.object(&ids)?,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}
