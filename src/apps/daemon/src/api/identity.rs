//! Identity's HTTP adapter: the operations of `src/core/access/identity/api/identity.yaml`.
//!
//! Accounts, sessions, setup credentials, organisations, projects, members,
//! project keys, grant candidates and the lease key credential. The shared
//! code in `api.rs` keeps the order of the checks, paging, timing headers and
//! response shaping; this module decodes Identity's reads and commands.

use super::{
    body, input::name, input::timed, input::Decoded, page_size, required, source, Binding,
    Endpoint, Ids, Read, State,
};
use crate::{
    auth::{self, token_verifier, Credentials},
    cursor::Position,
    now, ApiResult,
};
use axum::{
    body::Body,
    extract::Request,
    http::{request::Parts, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use canaveral_api::OperationId;
use canaveral_domain::*;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

pub(super) const BINDINGS: &[Binding] = &[
    (OperationId::IssueLeaseKey, Endpoint::LeaseKey),
    (OperationId::ListOrganisations, Endpoint::Organisations),
    (OperationId::GetOrganisation, Endpoint::Organisation),
    (OperationId::CreateOrganisation, Endpoint::Organisation),
    (OperationId::EditOrganisation, Endpoint::Organisation),
    (
        OperationId::ListOrganisationMembers,
        Endpoint::OrganisationMembers,
    ),
    (
        OperationId::GetOrganisationMember,
        Endpoint::OrganisationMember,
    ),
    (
        OperationId::CreateOrganisationMember,
        Endpoint::OrganisationMember,
    ),
    (
        OperationId::EditOrganisationMember,
        Endpoint::OrganisationMember,
    ),
    (
        OperationId::DeleteOrganisationMember,
        Endpoint::OrganisationMember,
    ),
    (OperationId::ListSetupAudit, Endpoint::SetupCredentials),
    (OperationId::GetSetupAudit, Endpoint::SetupCredential),
    (OperationId::IssueSetupCredential, Endpoint::SetupCredential),
    (OperationId::IssueFirstOwnerSetup, Endpoint::FirstOwnerSetup),
    (OperationId::ListProjects, Endpoint::Projects),
    (OperationId::GetProject, Endpoint::Project),
    (OperationId::CreateProject, Endpoint::Project),
    (OperationId::EditProject, Endpoint::Project),
    (OperationId::DeleteProject, Endpoint::Project),
    (OperationId::ListProjectMembers, Endpoint::ProjectMembers),
    (OperationId::GetProjectMember, Endpoint::ProjectMember),
    (OperationId::CreateProjectMember, Endpoint::ProjectMember),
    (OperationId::EditProjectMember, Endpoint::ProjectMember),
    (OperationId::DeleteProjectMember, Endpoint::ProjectMember),
    (OperationId::ListProjectKeys, Endpoint::Keys),
    (OperationId::GetProjectKey, Endpoint::Key),
    (OperationId::CreateProjectKey, Endpoint::Key),
    (OperationId::DeleteProjectKey, Endpoint::Key),
    (OperationId::ListGrantCandidates, Endpoint::GrantCandidates),
    (OperationId::GetMe, Endpoint::Me),
    (OperationId::EditMe, Endpoint::Me),
    (OperationId::RedeemSetup, Endpoint::Setup),
    (OperationId::SignIn, Endpoint::Login),
    (OperationId::SignOut, Endpoint::Logout),
];

/// Endpoints whose unreadable credentials are answered with 404, so a caller
/// cannot learn that the project exists.
pub(super) const HIDES_AUTHENTICATION_FAILURE: &[Endpoint] = &[Endpoint::GrantCandidates];

/// Endpoints served outside `query` and `mutation`: sign-in, setup
/// redemption and the lease key claim, each called from its own point in
/// the shared dispatch.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[Endpoint::Login, Endpoint::Setup, Endpoint::LeaseKey];

const MAX_LEASE_CLAIM_ATTEMPTS: usize = 3;

/// Identity's reads. `None` for an endpoint Identity does not read.
pub(super) async fn query<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    ids: &Ids,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::Me => Read::Query(QueryKind::Me),
        Endpoint::GrantCandidates => {
            Read::Response(grant_candidates(state, actor, ids, query).await?)
        }
        Endpoint::Organisations
        | Endpoint::OrganisationMembers
        | Endpoint::Projects
        | Endpoint::ProjectMembers
        | Endpoint::Keys
        | Endpoint::SetupCredentials => Read::List,
        Endpoint::Organisation
        | Endpoint::OrganisationMember
        | Endpoint::SetupCredential
        | Endpoint::Project
        | Endpoint::ProjectMember
        | Endpoint::Key => Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?))),
        _ => return Ok(None),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CandidateList {
    organisation_id: Uuid,
    cursor: Option<String>,
    #[serde(default = "page_size")]
    limit: u16,
}

async fn grant_candidates<S: Store>(
    state: &State<S>,
    actor: Actor,
    ids: &Ids,
    query: Option<&str>,
) -> ApiResult<Response> {
    let params: CandidateList = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let project = ProjectScope {
        organisation_id: params.organisation_id,
        project_id: required(ids.project_id)?,
    };
    let owner = state.owner(actor).await.map_err(|error| {
        if error.0.status() == 401 {
            ErrorCode::NotFound.into()
        } else {
            error
        }
    })?;
    let after = match params.cursor {
        Some(token) => match state.sealer.open(owner, &token) {
            Ok(Position::GrantCandidates {
                project: bound,
                after,
            }) if bound == project => Some(after),
            _ => {
                // A caller who cannot see this project gets the same 404
                // regardless of the supplied cursor.
                state
                    .read(
                        actor,
                        QueryKind::GrantCandidates {
                            project,
                            after: None,
                            limit: 1,
                        },
                    )
                    .await?;
                return Err(ErrorCode::CursorExpired.into());
            }
        },
        None => None,
    };
    let reply = state
        .read(
            actor,
            QueryKind::GrantCandidates {
                project,
                after,
                limit: params.limit,
            },
        )
        .await?;
    let View::GrantCandidates(page) = reply.value else {
        return Err(ErrorCode::Internal.into());
    };
    let next = page
        .next_after
        .map(|after| {
            state
                .sealer
                .seal(owner, Position::GrantCandidates { project, after })
        })
        .transpose()?;
    Ok(Json(json!({"items": page.items, "nextCursor": next})).into_response())
}

input!(Name { name: String });
input!(StatePatch {
    state: OrganisationState
});
input!(OrgRole {
    role: OrganisationRole
});
input!(ProjectRolePatch { role: ProjectRole });
input!(DisplayName {
    display_name: String
});
input!(Redeem {
    token: String,
    display_name: String,
    password: String
});
input!(Accept { token: String });

#[derive(Deserialize)]
#[serde(untagged)]
enum SetupInput {
    NewAccount(Redeem),
    ExistingAccount(Accept),
}

input!(Grant {
    id: Uuid,
    token: String,
    ttl_seconds: Option<u32>
});
input!(OrgPut {
    name: String,
    first_owner_id: Uuid,
    setup: Option<Grant>
});
input!(OrgMemberPut {
    role: OrganisationRole,
    setup: Grant
});
input!(SetupPut {
    member_id: Uuid,
    token: String,
    ttl_seconds: Option<u32>,
    note: Option<String>
});
input!(FirstOwnerSetupPut {
    id: Uuid,
    token: String,
    ttl_seconds: Option<u32>,
    note: Option<String>
});
input!(ProjectPut {
    name: String,
    first_owner_id: Uuid
});
input!(ProjectMemberPut {
    organisation_member_id: Uuid,
    role: ProjectRole
});
input!(KeyPut { name: String, actions: Vec<KeyAction>, token: String });

impl Grant {
    fn prepare(self) -> ApiResult<SetupGrant> {
        Ok(SetupGrant {
            id: self.id,
            verifier: token_verifier(
                CredentialKind::Setup,
                &self.token,
                ErrorCode::InvalidRequest,
            )?,
            expires_at: 0,
        })
    }
}

/// Identity's commands. The request comes back for an endpoint Identity
/// does not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    use Endpoint::*;
    match (endpoint, method) {
        (Logout, &Method::DELETE)
        | (OrganisationMember | Project | ProjectMember | Key, &Method::DELETE)
        | (Me, &Method::PATCH)
        | (Organisation, &Method::PUT | &Method::PATCH)
        | (OrganisationMember, &Method::PUT | &Method::PATCH)
        | (SetupCredential, &Method::PUT)
        | (FirstOwnerSetup, &Method::PUT)
        | (Project, &Method::PUT | &Method::PATCH)
        | (ProjectMember, &Method::PUT | &Method::PATCH)
        | (Key, &Method::PUT) => Ok(decode(endpoint, method, ids, request).await),
        _ => Err(Box::new(request)),
    }
}

async fn decode(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> ApiResult<Mutation> {
    use Endpoint::*;
    Ok(match (endpoint, method) {
        (Logout, &Method::DELETE) => Mutation::SignOut,
        (_, &Method::DELETE) => Mutation::Delete {
            object: endpoint.object(ids)?,
        },
        (Me, &Method::PATCH) => Mutation::EditMe {
            display_name: name(body::<DisplayName>(request).await?.display_name)?,
        },
        (Organisation, &Method::PUT) => {
            let OrgPut {
                name: value,
                first_owner_id,
                setup,
            } = body(request).await?;
            let duration = setup.as_ref().map(|grant| grant.ttl_seconds);
            let mutation = Mutation::CreateOrganisation {
                organisation_id: ids.organisation()?,
                name: name(value)?,
                first_owner_id,
                setup: setup.map(Grant::prepare).transpose()?,
            };
            match duration {
                Some(seconds) => timed(seconds, mutation),
                None => mutation,
            }
        }
        (Organisation, &Method::PATCH) => Mutation::EditOrganisation {
            organisation_id: ids.organisation()?,
            state: body::<StatePatch>(request).await?.state,
        },
        (OrganisationMember, &Method::PUT) => {
            let OrgMemberPut { role, setup } = body(request).await?;
            timed(
                setup.ttl_seconds,
                Mutation::CreateOrganisationMember {
                    organisation_id: ids.organisation()?,
                    member_id: required(ids.organisation_member_id)?,
                    role,
                    setup: setup.prepare()?,
                },
            )
        }
        (OrganisationMember, &Method::PATCH) => Mutation::EditOrganisationMember {
            organisation_id: ids.organisation()?,
            member_id: required(ids.organisation_member_id)?,
            role: body::<OrgRole>(request).await?.role,
        },
        (SetupCredential, &Method::PUT) => {
            let SetupPut {
                member_id,
                token,
                ttl_seconds,
                note,
            } = body(request).await?;
            if let Some(note) = note.as_deref() {
                validate_setup_note(note)?;
            }
            let setup = Grant {
                id: required(ids.setup_id)?,
                token,
                ttl_seconds,
            }
            .prepare()?;
            timed(
                ttl_seconds,
                Mutation::IssueSetup {
                    organisation_id: ids.organisation()?,
                    member_id,
                    setup,
                    note,
                },
            )
        }
        (FirstOwnerSetup, &Method::PUT) => {
            let FirstOwnerSetupPut {
                id,
                token,
                ttl_seconds,
                note,
            } = body(request).await?;
            if let Some(note) = note.as_deref() {
                validate_setup_note(note)?;
            }
            timed(
                ttl_seconds,
                Mutation::IssueFirstOwnerSetup {
                    organisation_id: ids.organisation()?,
                    setup: Grant {
                        id,
                        token,
                        ttl_seconds,
                    }
                    .prepare()?,
                    note,
                },
            )
        }
        (Project, &Method::PUT) => {
            let ProjectPut {
                name: value,
                first_owner_id,
            } = body(request).await?;
            Mutation::CreateProject {
                project: ids.project()?,
                name: name(value)?,
                first_owner_id,
            }
        }
        (Project, &Method::PATCH) => Mutation::EditProject {
            project: ids.project()?,
            name: name(body::<Name>(request).await?.name)?,
        },
        (ProjectMember, &Method::PUT) => {
            let ProjectMemberPut {
                organisation_member_id,
                role,
            } = body(request).await?;
            Mutation::CreateProjectMember {
                project: ids.project()?,
                member_id: required(ids.project_member_id)?,
                organisation_member_id,
                role,
            }
        }
        (ProjectMember, &Method::PATCH) => Mutation::EditProjectMember {
            project: ids.project()?,
            member_id: required(ids.project_member_id)?,
            role: body::<ProjectRolePatch>(request).await?.role,
        },
        (Key, &Method::PUT) => {
            let KeyPut {
                name: value,
                actions,
                token,
            } = body(request).await?;
            Mutation::CreateProjectKey {
                project: ids.project()?,
                key_id: required(ids.key_id)?,
                name: name(value)?,
                actions,
                verifier: token_verifier(
                    CredentialKind::ProjectKey,
                    &token,
                    ErrorCode::InvalidRequest,
                )?,
            }
        }
        _ => return Err(ErrorCode::Internal.into()),
    })
}

/// signIn, after the shared Origin and authentication checks.
pub(super) async fn sign_in<S: Store + 'static>(
    state: &Arc<State<S>>,
    credentials: &Credentials,
    ids: &Ids,
    request: Request,
    operation_id: Uuid,
) -> ApiResult<Response> {
    // Browser cookies may be left over from an expired session. They
    // carry no authority on this password endpoint and still need Origin.
    if credentials.actor != Actor::Anonymous && !credentials.cookie {
        return Err(ErrorCode::InvalidCredentials.into());
    }
    let ip = source(&request);
    auth::sign_in(state, request, ip, required(ids.session_id)?, operation_id).await
}

/// redeemSetup: the command and the actor it runs as.
pub(super) async fn redeem_setup<S: Store>(
    state: &State<S>,
    request: Request,
    actor: Actor,
) -> ApiResult<(Actor, Mutation)> {
    let ip = source(&request);
    redeem(state, request, actor, ip).await
}

pub(super) async fn redeem<S: Store>(
    state: &State<S>,
    req: Request,
    actor: Actor,
    source: std::net::IpAddr,
) -> ApiResult<(Actor, Mutation)> {
    if !state
        .rate
        .lock()
        .map_err(|_| ErrorCode::Internal)?
        .setup(source, std::time::Instant::now())
    {
        return Err(ErrorCode::RateLimited.into());
    }
    let input = body(req).await?;
    let Redeem {
        token,
        display_name,
        password,
    } = match input {
        SetupInput::NewAccount(input) => input,
        SetupInput::ExistingAccount(Accept { token }) => {
            let verifier =
                token_verifier(CredentialKind::Setup, &token, ErrorCode::InvalidCredentials)?;
            return Ok((actor, Mutation::AcceptSetup { verifier }));
        }
    };
    let verifier = token_verifier(CredentialKind::Setup, &token, ErrorCode::InvalidCredentials)?;
    if !(12..=MAX_PASSWORD_BYTES).contains(&password.len()) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let display_name = name(display_name)?;
    let setup_actor = Actor::Setup(verifier);
    if !matches!(
        state.read(setup_actor, QueryKind::CheckSetup).await?.value,
        View::SetupUsable
    ) {
        return Err(ErrorCode::Internal.into());
    }
    let permit = Arc::clone(&state.setup_slots)
        .try_acquire_owned()
        .map_err(|_| ErrorCode::Unavailable)?;
    let password = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::prepare(&password)
    })
    .await
    .map_err(|_| ErrorCode::Internal)?
    .map_err(|_| ErrorCode::Internal)?;
    Ok((
        setup_actor,
        Mutation::RedeemSetup {
            account_id: verifier.setup_account_id(),
            display_name,
            password,
        },
    ))
}

/// The claim names the request generation it acts on, as cancel, renew and
/// release do.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseKeyClaim {
    generation: u64,
}

/// issueLeaseKey, after the shared lease prelude in the Access adapter has
/// read the lease path and checked Origin.
pub(super) async fn issue_lease_key<S: Store + 'static>(
    state: &Arc<State<S>>,
    parts: Parts,
    body: Body,
    scope: LeaseScope,
) -> ApiResult<Response> {
    let headers = &parts.headers;
    let credentials = auth::authenticate(headers)?;
    if credentials.cookie {
        auth::origin(headers, &state.config.origin, true)?;
    }
    let id = auth::single_header(headers, "operation-id", ErrorCode::InvalidRequest)?
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or(ErrorCode::InvalidRequest)?;
    let LeaseKeyClaim { generation } = super::body(Request::from_parts(parts, body)).await?;
    let token = auth::generate(CredentialKind::LeaseKey)?;
    let verifier = auth::token_verifier(CredentialKind::LeaseKey, &token, ErrorCode::Internal)?;
    // The receipt binds the request's scope and principal. The generated
    // verifier and the expected previous digest stay outside the intent hash.
    let intent = serde_json::to_vec(&("issue_lease_key", scope, generation))
        .map_err(|_| ErrorCode::Internal)?;
    let fingerprint = Fingerprint::of(&intent);
    state.access_authority.sample_clock().await?;
    let previous = claim_precondition(state, credentials.actor, scope).await?;
    for attempt in 1..=MAX_LEASE_CLAIM_ATTEMPTS {
        let result = state
            .propose(CommandV2 {
                actor: credentials.actor,
                at: now(),
                operation: Some(Operation { id, fingerprint }),
                if_match: None,
                mutation: Mutation::IssueLeaseKey {
                    scope,
                    generation,
                    previous,
                    verifier,
                },
            })
            .await;
        match result {
            Ok(Applied::Empty) => {
                return Ok(
                    (StatusCode::CREATED, Json(json!({ "leaseKey": token }))).into_response()
                );
            }
            Err(error) if error.0 == ErrorCode::LeaseKeyClaimRaced => {
                if attempt == MAX_LEASE_CLAIM_ATTEMPTS {
                    return Err(error);
                }
                state.access_authority.sample_clock().await?;
                if claim_precondition(state, credentials.actor, scope).await? != previous {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
            Ok(_) => return Err(ErrorCode::Internal.into()),
        }
    }
    Err(ErrorCode::LeaseKeyClaimRaced.into())
}

async fn claim_precondition<S: Store>(
    state: &State<S>,
    actor: Actor,
    scope: LeaseScope,
) -> ApiResult<Option<Fingerprint>> {
    match state
        .read(actor, QueryKind::LeaseKeyPrevious { scope })
        .await
    {
        Ok(view) => match view.value {
            View::LeaseKeyPrevious(previous) => Ok(previous),
            _ => Err(ErrorCode::Internal.into()),
        },
        // Replicated apply records normal refusals for this operation ID.
        Err(error) if error.0 == ErrorCode::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
