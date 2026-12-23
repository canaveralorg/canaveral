//! The changes of the Nodes and Node screens: a node's configuration, its
//! identity and its removal, the defaults for joining nodes, join tokens and
//! the control membership. Each builds the SDK's call as the command line
//! tool does, hands it to [`Mutations`] and says what to read again.

use canaveral_sdk::{
    compose_join_string, generate_credential,
    types::{
        ControlSetReport, Id, JoinMaterial, JoinToken, Node, NodeDefaults, NodeIdentityPatch,
        NodeUsage,
    },
    Body, CredentialKind, ErrorCode, JoinStringError, RemoveNodeOptions, Secret, Uuid,
};
use gpui_kit::{App, Entity};
use serde_json::{json, Value};

use super::{
    changes::{client, reads_again, report},
    live, Live, MutationId, MutationState, Mutations,
};
use crate::model::{
    errors::{self, Wording},
    forms::{self, BudgetForm},
};

/// Reads one entity again.
type Reload = Box<dyn Fn(&mut App)>;

/// Reads `live` again, as part of what a change reloads.
fn again<T: Send + 'static>(live: &Entity<Live<T>>) -> Reload {
    let live = live.clone();
    Box::new(move |cx| live.update(cx, |live, cx| live.reload(cx)))
}

/// Sends `call`, then reads every entity in `reload` again where
/// [`reads_again`] says so, including the supplied conflict code, and the
/// shared nodes too where `nodes`.
fn send<R: 'static>(
    call: canaveral_sdk::Call<R>,
    reload: Vec<Reload>,
    nodes: bool,
    conflict: Option<ErrorCode>,
    cx: &mut App,
) -> MutationId {
    Mutations::global(cx).update(cx, |mutations, cx| {
        mutations.send_then(
            call,
            move |state, cx| {
                if let MutationState::Failed(error) = state {
                    report(error, cx);
                }
                if reads_again(state, conflict.is_some())
                    || matches!(state, MutationState::Failed(error) if conflict.as_ref().is_some_and(|code| error.code() == Some(code)))
                {
                    for reload in &reload {
                        reload(cx);
                    }
                    if nodes {
                        live::reload_nodes(cx);
                    }
                }
            },
            cx,
        )
    })
}

/// Edits a node's name, roles or budgets: `editNode`, on the version that
/// `live` read, with only what changed. Then the node, its `usage`, which
/// reports the budgets, and the list are read again, also after a version
/// conflict.
pub fn edit_node(
    live: &Entity<Live<Node>>,
    usage: &Entity<Live<NodeUsage>>,
    node: &Node,
    name: &str,
    roles: &str,
    budgets: &BudgetForm<'_>,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let patch = forms::node_edit(node, name, roles, budgets)?;
    let call = client(cx)?.edit_node(node.id, node.version, patch);
    Ok(send(
        call,
        vec![again(live), again(usage)],
        true,
        Some(ErrorCode::VersionConflict),
        cx,
    ))
}

/// Replaces a node's public mesh key and endpoints: `rotateNodeIdentity`, on
/// the version that `live` read.
pub fn rotate_identity(
    live: &Entity<Live<Node>>,
    id: Id,
    version: u64,
    mesh_public_key: &str,
    endpoints: &str,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let (mesh_public_key, endpoints) = forms::identity(mesh_public_key, endpoints)?;
    let call = client(cx)?.rotate_node_identity(
        id,
        version,
        NodeIdentityPatch {
            endpoints,
            mesh_public_key,
        },
    );
    Ok(send(
        call,
        vec![again(live)],
        false,
        Some(ErrorCode::VersionConflict),
        cx,
    ))
}

/// Removes a node: `removeNode`, on the version that `live` read, with
/// reservations only where `force`. Then the node and the list are read
/// again.
pub fn remove_node(
    live: &Entity<Live<Node>>,
    id: Id,
    version: u64,
    force: bool,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.remove_node(id, version, RemoveNodeOptions { force: Some(force) });
    Ok(send(
        call,
        vec![again(live)],
        true,
        Some(ErrorCode::VersionConflict),
        cx,
    ))
}

/// Sets the defaults for joining nodes: `setNodeDefaults`, on the version that
/// `live` read.
pub fn set_node_defaults(
    live: &Entity<Live<NodeDefaults>>,
    current: &NodeDefaults,
    roles: &str,
    budgets: &BudgetForm<'_>,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let patch = forms::defaults_patch(current, roles, budgets)?;
    let call = client(cx)?.set_node_defaults(current.version, patch);
    Ok(send(
        call,
        vec![again(live)],
        false,
        Some(ErrorCode::VersionConflict),
        cx,
    ))
}

/// Makes a join token as `canaveral node token create` does: a new join
/// credential, composed with the join material that `material` read into the
/// join string, then `createJoinToken` with a new token ID, the credential and
/// the optional name, roles and lifetime. The join string comes back with the
/// change, to be shown once when it is done. Then the tokens are read again.
pub fn create_join_token(
    material: &Entity<Live<JoinMaterial>>,
    tokens: &Entity<Live<Vec<JoinToken>>>,
    name: &str,
    roles: &str,
    lifetime: &str,
    cx: &mut App,
) -> Result<(MutationId, Secret), Wording> {
    let name = forms::optional_name(name);
    let roles = forms::optional_roles(roles)?;
    let lifetime = forms::lifetime(lifetime)?;
    let material = material
        .read(cx)
        .state()
        .loaded()
        .cloned()
        .ok_or(errors::NOT_LOADED)?;
    // The SDK reads the endpoints as socket addresses; the joining node
    // checks the authorities.
    let material = serde_json::to_value(material)
        .ok()
        .and_then(|value| serde_json::from_value::<canaveral_sdk::JoinMaterial>(value).ok())
        .ok_or(errors::JOIN_MATERIAL_INVALID)?;
    let token =
        generate_credential(CredentialKind::Join).map_err(|_| errors::CREDENTIAL_UNAVAILABLE)?;
    let join_string =
        compose_join_string(material, token.expose()).map_err(|error| match error {
            JoinStringError::InvalidMaterial => errors::JOIN_MATERIAL_INVALID,
            JoinStringError::TooLarge => errors::JOIN_STRING_TOO_LARGE,
        })?;
    let mut body = json!({ "token": token.expose(), "name": name, "roles": roles });
    if let Some(lifetime) = lifetime {
        body["ttlSeconds"] = json!(lifetime);
    }
    let call = client(cx)?.create_join_token(Uuid::new_v4(), Body::raw(body));
    Ok((
        send(call, vec![again(tokens)], false, None, cx),
        join_string,
    ))
}

/// Revokes a join token: `revokeJoinToken`, on its version. Then the tokens
/// are read again, also after a version conflict.
pub fn revoke_join_token(
    tokens: &Entity<Live<Vec<JoinToken>>>,
    id: Id,
    version: u64,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.revoke_join_token(id, version);
    Ok(send(
        call,
        vec![again(tokens)],
        false,
        Some(ErrorCode::VersionConflict),
        cx,
    ))
}

/// A step of a control membership change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Membership {
    /// Prepares the change, given as JSON, against the committed control set.
    Prepare(String),
    /// Applies the waiting change.
    Apply,
    /// Archives the checkpoint that the waiting change needs.
    Archive,
    /// Withdraws the waiting change.
    Withdraw,
}

/// Takes a step of a control membership change: `manageControlMembership`,
/// built from the control set that `live` read. A prepare is a new operation
/// against the committed control set; every later step reuses the waiting
/// change's operation ID, as the contract asks. Then the control set and the
/// nodes are read again, also after a refusal of a stale position.
pub fn manage_control(
    live: &Entity<Live<ControlSetReport>>,
    report: &ControlSetReport,
    step: Membership,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let current = &report.current;
    let (body, operation) = match step {
        Membership::Prepare(change) => {
            let change: Value =
                serde_json::from_str(&change).map_err(|_| errors::CHANGE_NOT_JSON)?;
            let expected = json!({
                "index": current.index, "leader": current.leader, "term": current.term,
            });
            (
                json!({ "action": "prepare", "expectedRevision": expected, "change": change }),
                None,
            )
        }
        step => {
            let pending = report.pending.as_ref().ok_or(errors::NO_PENDING_INTENT)?;
            let body = match step {
                Membership::Apply => {
                    json!({ "action": "apply", "expectedRevision": pending.expected_revision })
                }
                Membership::Archive => {
                    let position = pending
                        .checkpoint_required
                        .as_ref()
                        .ok_or(errors::NO_CHECKPOINT_REQUIRED)?;
                    json!({ "action": "archive", "position": position })
                }
                _ => json!({ "action": "withdraw", "intentPosition": pending.intent_position }),
            };
            (body, Some(pending.operation_id))
        }
    };
    let mut call = client(cx)?.manage_control_membership(Body::raw(body));
    if let Some(operation) = operation {
        call = call.operation_id(operation);
    }
    Ok(send(
        call,
        vec![again(live)],
        true,
        Some(ErrorCode::OperationConflict),
        cx,
    ))
}
