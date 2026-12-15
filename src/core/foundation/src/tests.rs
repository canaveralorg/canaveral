//! The JSON of every Foundation value, as the replay goldens hold it.

use super::*;
use serde::{de::DeserializeOwned, Serialize};
use uuid::Uuid;

const ORGANISATION: Uuid = Uuid::from_u128(1);
const PROJECT: Uuid = Uuid::from_u128(2);
const SCOPE: ProjectScope = ProjectScope {
    organisation_id: ORGANISATION,
    project_id: PROJECT,
};
const ORG: &str = "00000000-0000-0000-0000-000000000001";
const PRJ: &str = "00000000-0000-0000-0000-000000000002";
const NODE: NodeActor = NodeActor {
    node_id: ORGANISATION,
    incarnation: 3,
};

fn round_trip<T>(value: T, json: &str)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(serde_json::to_string(&value).unwrap(), json);
    assert_eq!(serde_json::from_str::<T>(json).unwrap(), value);
}

fn project() -> String {
    format!(r#""project":{{"organisationId":"{ORG}","projectId":"{PRJ}"}}"#)
}

#[test]
fn collections_keep_their_tagged_shape() {
    let project = project();
    let node = format!(r#""node":{{"nodeId":"{ORG}","incarnation":3}}"#);
    for (collection, json) in [
        (Collection::Nodes, r#"{"kind":"nodes"}"#.to_owned()),
        (
            Collection::JoinTokens,
            r#"{"kind":"join_tokens"}"#.to_owned(),
        ),
        (
            Collection::Permanent {
                project: SCOPE,
                resource_kind: PermanentKind::Vm,
            },
            format!(r#"{{"kind":"permanent",{project},"resourceKind":"vm"}}"#),
        ),
        (
            Collection::Volumes { project: SCOPE },
            format!(r#"{{"kind":"volumes",{project}}}"#),
        ),
        (
            Collection::LiveVolumes { project: SCOPE },
            format!(r#"{{"kind":"live_volumes",{project}}}"#),
        ),
        (
            Collection::VolumeReferences {
                project: SCOPE,
                volume_id: PROJECT,
            },
            format!(r#"{{"kind":"volume_references",{project},"volumeId":"{PRJ}"}}"#),
        ),
        (
            Collection::VolumeEngineFloors {
                node_id: ORGANISATION,
            },
            format!(r#"{{"kind":"volume_engine_floors","nodeId":"{ORG}"}}"#),
        ),
        (
            Collection::PermanentReconcile,
            r#"{"kind":"permanent_reconcile"}"#.to_owned(),
        ),
        (
            Collection::HostnameReconcile,
            r#"{"kind":"hostname_reconcile"}"#.to_owned(),
        ),
        (
            Collection::PermanentRuns { node: NODE },
            format!(r#"{{"kind":"permanent_runs",{node}}}"#),
        ),
        (
            Collection::PermanentLive {
                project: SCOPE,
                resource_kind: PermanentKind::Route,
            },
            format!(r#"{{"kind":"permanent_live",{project},"resourceKind":"route"}}"#),
        ),
        (
            Collection::Ephemeral { project: SCOPE },
            format!(r#"{{"kind":"ephemeral",{project}}}"#),
        ),
        (
            Collection::EphemeralWaiting,
            r#"{"kind":"ephemeral_waiting"}"#.to_owned(),
        ),
        (
            Collection::EphemeralTerminal,
            r#"{"kind":"ephemeral_terminal"}"#.to_owned(),
        ),
        (
            Collection::EphemeralHoldDeadline,
            r#"{"kind":"ephemeral_hold_deadline"}"#.to_owned(),
        ),
        (
            Collection::EphemeralRank {
                organisation_id: None,
            },
            r#"{"kind":"ephemeral_rank","organisationId":null}"#.to_owned(),
        ),
        (
            Collection::EphemeralRank {
                organisation_id: Some(ORGANISATION),
            },
            format!(r#"{{"kind":"ephemeral_rank","organisationId":"{ORG}"}}"#),
        ),
        (
            Collection::EphemeralShapes { project: SCOPE },
            format!(r#"{{"kind":"ephemeral_shapes",{project}}}"#),
        ),
        (
            Collection::EphemeralShapeQueue {
                project: SCOPE,
                shape: PROJECT,
            },
            format!(r#"{{"kind":"ephemeral_shape_queue",{project},"shape":"{PRJ}"}}"#),
        ),
        (
            Collection::EphemeralPriority {
                project: SCOPE,
                priority: 7,
            },
            format!(r#"{{"kind":"ephemeral_priority",{project},"priority":7}}"#),
        ),
        (
            Collection::Organisations,
            r#"{"kind":"organisations"}"#.to_owned(),
        ),
        (
            Collection::OrganisationMembers {
                organisation_id: ORGANISATION,
            },
            format!(r#"{{"kind":"organisation_members","organisationId":"{ORG}"}}"#),
        ),
        (
            Collection::Projects {
                organisation_id: ORGANISATION,
            },
            format!(r#"{{"kind":"projects","organisationId":"{ORG}"}}"#),
        ),
        (
            Collection::ProjectMembers { project: SCOPE },
            format!(r#"{{"kind":"project_members",{project}}}"#),
        ),
        (
            Collection::ProjectKeys { project: SCOPE },
            format!(r#"{{"kind":"project_keys",{project}}}"#),
        ),
        (
            Collection::SetupCredentials {
                organisation_id: ORGANISATION,
            },
            format!(r#"{{"kind":"setup_credentials","organisationId":"{ORG}"}}"#),
        ),
    ] {
        round_trip(collection, &json);
    }
}

#[test]
fn objects_and_scopes_keep_their_shape() {
    let project = project();
    round_trip(
        Object {
            collection: Collection::ProjectKeys { project: SCOPE },
            id: PROJECT,
        },
        &format!(r#"{{"collection":{{"kind":"project_keys",{project}}},"id":"{PRJ}"}}"#),
    );
    assert_eq!(
        Collection::ProjectKeys { project: SCOPE }.project(),
        Some(SCOPE)
    );
    assert_eq!(Collection::Nodes.organisation(), None);
}

#[test]
fn node_actor_and_permanent_kind_keep_their_shape() {
    round_trip(NODE, &format!(r#"{{"nodeId":"{ORG}","incarnation":3}}"#));
    for (kind, json, path) in [
        (PermanentKind::Vm, r#""vm""#, "vms"),
        (PermanentKind::Service, r#""service""#, "services"),
        (PermanentKind::Route, r#""route""#, "routes"),
    ] {
        round_trip(kind, json);
        assert_eq!(kind.path(), path);
    }
}

#[test]
fn fingerprints_and_cursors_are_transparent() {
    let fingerprint = Fingerprint::of(b"intent");
    let bytes = fingerprint.bytes();
    let json = format!("[{}]", bytes.map(|byte| byte.to_string()).join(","));
    round_trip(fingerprint, &json);
    assert_eq!(fingerprint.into_bytes(), bytes);
    round_trip(Cursor(42), "42");
}

#[test]
fn errors_keep_their_codes_and_problem_bodies() {
    round_trip(ErrorCode::NotFound, r#""not_found""#);
    assert!(ErrorCode::ALL.contains(&ErrorCode::LossRetentionFull));
    assert_eq!(
        serde_json::to_string(&Problem::from(ErrorCode::NotFound)).unwrap(),
        r#"{"type":"urn:canaveral:problem:not_found","title":"Not found","status":404,"code":"not_found"}"#
    );
    assert_eq!(
        serde_json::to_string(&Problem::from(ErrorCode::BudgetCpuExceeded)).unwrap(),
        r#"{"type":"urn:canaveral:problem:budget_cpu_exceeded","title":"Budget and headroom exceed node CPU","status":422,"code":"budget_cpu_exceeded","field":"/budgets"}"#
    );
}
