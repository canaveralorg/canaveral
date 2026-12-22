//! Ephemeral environments as a person drives them: requests and leases in a
//! project, the policies and ceiling that bound them, and the queue.

use super::{decode_known, permanent::read_spec, resources::Page, Api, Failure, Refusal};
use canaveral_sdk::{
    types::{EphemeralPolicy, EphemeralSubmit},
    Body,
};
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use uuid::Uuid;

// `canaveral environment --organisation O --project P ...`
#[derive(Subcommand)]
pub(super) enum Environment {
    /// Submit a request from a JSON file in the EphemeralSubmit shape.
    Request {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    /// Explain where the request would be placed, or why it waits.
    Explain {
        id: Uuid,
    },
    /// Extend a granted lease.
    Renew {
        id: Uuid,
        #[arg(long)]
        generation: u64,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=86400))]
        ttl_seconds: u32,
    },
    /// Give a granted lease back.
    Release {
        id: Uuid,
        #[arg(long)]
        generation: u64,
    },
    /// Withdraw a request that is still waiting.
    Cancel {
        id: Uuid,
        #[arg(long)]
        generation: u64,
    },
    /// Read the project's ephemeral policy.
    Policy,
    /// Replace the project's ephemeral policy from a JSON file.
    SetPolicy {
        #[arg(long)]
        spec: PathBuf,
    },
}

// `canaveral org policy, set-policy, ceiling and set-ceiling`
#[derive(Subcommand)]
pub(super) enum OrgPolicy {
    /// Read the organisation's ephemeral policy.
    Policy { id: Uuid },
    /// Replace the organisation's ephemeral policy from a JSON file.
    SetPolicy {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
    /// Read the ceiling an operator set on the organisation.
    Ceiling { id: Uuid },
    /// Replace the organisation's ceiling from a JSON file, as an operator.
    SetCeiling {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
}

fn policy(path: &Path) -> Result<Body<EphemeralPolicy>, Failure> {
    let value = read_spec(path)?;
    decode_known::<EphemeralPolicy>(&value).ok_or(Failure::Api(Refusal::invalid_request()))?;
    Ok(Body::raw(value))
}

impl Environment {
    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Request { id, spec } => {
                let value = read_spec(&spec)?;
                decode_known::<EphemeralSubmit>(&value)
                    .ok_or(Failure::Api(Refusal::invalid_request()))?;
                client
                    .submit_ephemeral(org, project, id, Body::raw(value))
                    .untyped()
            }
            Self::List(page) => client.list_ephemeral(org, project, page.into()).untyped(),
            Self::Show { id } => client.get_ephemeral(org, project, id).untyped(),
            Self::Explain { id } => client.explain_ephemeral(org, project, id).untyped(),
            Self::Renew {
                id,
                generation,
                ttl_seconds,
            } => {
                let body = json!({"generation": generation, "ttlSeconds": ttl_seconds});
                client
                    .renew_ephemeral(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Release { id, generation } => {
                let body = json!({ "generation": generation });
                client
                    .release_ephemeral(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Cancel { id, generation } => {
                let body = json!({ "generation": generation });
                client
                    .cancel_ephemeral(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Policy => client.get_project_ephemeral_policy(org, project).untyped(),
            Self::SetPolicy { spec } => client
                .set_project_ephemeral_policy(org, project, policy(&spec)?)
                .untyped(),
        };
        api.send(call).await
    }
}

impl OrgPolicy {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Policy { id } => client.get_organisation_ephemeral_policy(id).untyped(),
            Self::SetPolicy { id, spec } => client
                .set_organisation_ephemeral_policy(id, policy(&spec)?)
                .untyped(),
            Self::Ceiling { id } => client.get_organisation_ephemeral_ceiling(id).untyped(),
            Self::SetCeiling { id, spec } => client
                .set_organisation_ephemeral_ceiling(id, policy(&spec)?)
                .untyped(),
        };
        api.send(call).await
    }
}
