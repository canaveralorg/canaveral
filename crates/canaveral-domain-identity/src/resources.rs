//! The Identity owner's resources: organisations, projects, their members
//! and keys, accounts, sessions and the actor of a command.

use crate::{NodeActor, ProjectScope, Timestamp, Verifier, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganisationRole {
    Owner,
    Member,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    Owner,
    Member,
    Viewer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum KeyAction {
    #[serde(rename = "project:read")]
    ProjectRead,
    #[serde(rename = "ephemeral:use")]
    EphemeralUse,
    #[serde(rename = "permanent:write")]
    PermanentWrite,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganisationState {
    Active,
    Disabled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerSetup {
    Pending,
    Complete,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Organisation {
    pub id: Uuid,
    pub name: String,
    pub state: OrganisationState,
    pub created_at: Timestamp,
    pub version: Version,
    pub member_count: u64,
    pub project_count: u64,
    pub owner_setup: OwnerSetup,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganisationProjection {
    pub id: Uuid,
    pub name: String,
    pub state: OrganisationState,
    pub created_at: Timestamp,
    pub member_count: u64,
    pub project_count: u64,
    pub owner_setup: OwnerSetup,
}

impl From<Organisation> for OrganisationProjection {
    fn from(org: Organisation) -> Self {
        Self {
            id: org.id,
            name: org.name,
            state: org.state,
            created_at: org.created_at,
            member_count: org.member_count,
            project_count: org.project_count,
            owner_setup: org.owner_setup,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganisationMember {
    pub id: Uuid,
    pub organisation_id: Uuid,
    pub account_id: Option<Uuid>,
    /// Filled on views, outcomes and watch upserts. Absent in member records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub role: OrganisationRole,
    pub created_at: Timestamp,
    pub version: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: Uuid,
    pub project: ProjectScope,
    pub name: String,
    pub created_at: Timestamp,
    pub version: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMember {
    pub id: Uuid,
    pub project: ProjectScope,
    pub organisation_member_id: Uuid,
    /// Filled on views, outcomes and watch upserts. Absent in grant records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub role: ProjectRole,
    pub created_at: Timestamp,
    pub version: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectKey {
    pub id: Uuid,
    pub project: ProjectScope,
    pub name: String,
    pub actions: Vec<KeyAction>,
    pub created_at: Timestamp,
    pub version: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupAudit {
    pub id: Uuid,
    pub organisation_id: Uuid,
    pub member_id: Uuid,
    pub created_by: Uuid,
    pub redeemed_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub redeemed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub version: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: Uuid,
    pub display_name: String,
    pub operator: bool,
    pub created_at: Timestamp,
    pub version: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: Uuid,
    pub account_id: Uuid,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "ActorWire", into = "ActorWire")]
pub enum Actor {
    Anonymous,
    Session(Verifier),
    ProjectKey(Verifier),
    Setup(Verifier),
    Join(Verifier),
    Node(NodeActor),
    Internal,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum ActorWire {
    Anonymous,
    Session { verifier: Verifier },
    ProjectKey { verifier: Verifier },
    Setup { verifier: Verifier },
    Join { verifier: Verifier },
    Node { node_id: Uuid, incarnation: u64 },
    Internal,
}

impl From<Actor> for ActorWire {
    fn from(actor: Actor) -> Self {
        match actor {
            Actor::Anonymous => Self::Anonymous,
            Actor::Session(verifier) => Self::Session { verifier },
            Actor::ProjectKey(verifier) => Self::ProjectKey { verifier },
            Actor::Setup(verifier) => Self::Setup { verifier },
            Actor::Join(verifier) => Self::Join { verifier },
            Actor::Node(NodeActor {
                node_id,
                incarnation,
            }) => Self::Node {
                node_id,
                incarnation,
            },
            Actor::Internal => Self::Internal,
        }
    }
}

impl From<ActorWire> for Actor {
    fn from(wire: ActorWire) -> Self {
        match wire {
            ActorWire::Anonymous => Self::Anonymous,
            ActorWire::Session { verifier } => Self::Session(verifier),
            ActorWire::ProjectKey { verifier } => Self::ProjectKey(verifier),
            ActorWire::Setup { verifier } => Self::Setup(verifier),
            ActorWire::Join { verifier } => Self::Join(verifier),
            ActorWire::Node {
                node_id,
                incarnation,
            } => Self::Node(NodeActor {
                node_id,
                incarnation,
            }),
            ActorWire::Internal => Self::Internal,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupGrant {
    pub id: Uuid,
    pub verifier: Verifier,
    pub expires_at: Timestamp,
}
