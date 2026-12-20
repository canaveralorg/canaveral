//! Committed survivor rejoin after recovery by approval (D32): the store's
//! leader-local Raft paths for the domain's `Join` and `Promote`.
//!
//! Both commands travel in the existing mesh fence entry wrapper and apply
//! only in an epoch a recovery started. A store of the initial epoch never
//! proposes one, and applying one there refuses, so initial-epoch logs,
//! snapshots and formats stay byte-identical. Nothing calls these paths in
//! production while `RECOVERY_ENTRY` keeps publication refused, because no
//! store of a later epoch can exist.
//!
//! Apply binds each command to the committing entry: its leader and term
//! must be the command's authority, that authority must be a voter of the
//! exact applied roster in the store's installation and current epoch, and
//! the entry must lie in that epoch. Promotion also carries one mesh
//! exclusion proof for every open revocation it closes, each bound to that
//! revocation's journal position, incarnation and key, and checked against
//! the committed qualified timing profile at apply.

use super::{
    admission, control_state, mesh_fencing, replacement, timeout, LeaderCommandAuthority,
    LogPosition, RenewalInstant, Revision,
};
use crate::{
    database::{raft_state, sql_error},
    raft::{LogId, Membership, MEMBERSHIP},
    records::Rows,
    SqliteStore, StoreMarker,
};
use canaveral_domain::{
    persistence::{
        installation_epoch, installation_row, mesh_fences, promote_rejoined_node, rejoin_node,
        RejoinCertificate, RejoinCleanup, RejoinRequest,
    },
    Actor, Applied, ErrorCode, MeshFences, NodeActor, Outcome, Query, QueryKind, StorageResult,
    StoreError, View, INITIAL_EPOCH,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) use super::replacement::MeshProof;

/// A rejoin request whose sender the caller authenticated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedRejoin(RejoinRequest);

impl AuthenticatedRejoin {
    /// The caller must have received `request` over the authenticated join
    /// path and proved there that the sender holds the private keys of
    /// `request.enrolment_public_key` and `request.mesh_public_key`. The
    /// store cannot check either proof. It checks the enrolment key against
    /// the committed node row, so a node without a recorded enrolment key
    /// (a former control node, for example) cannot rejoin here.
    pub fn from_authenticated(request: RejoinRequest) -> Self {
        Self(request)
    }
}

/// A cleanup report together with the incarnation that sent it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedRejoinCleanup {
    sender: NodeActor,
    cleanup: RejoinCleanup,
}

impl AuthenticatedRejoinCleanup {
    /// The caller must have authenticated `sender` as this exact returning
    /// incarnation, holding the private keys of the report's mesh and
    /// enrolment keys, on the channel the report arrived on, and must pass
    /// the received report unchanged. The store refuses a report whose
    /// sender differs from the incarnation it names.
    pub fn from_authenticated(sender: NodeActor, cleanup: RejoinCleanup) -> Self {
        Self { sender, cleanup }
    }
}

/// The certificate the local control CA issued for the returning
/// incarnation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssuedRejoinCertificate(RejoinCertificate);

impl IssuedRejoinCertificate {
    /// The caller must have issued this certificate from this node's
    /// current control CA, for the exact returning incarnation and its fresh
    /// mesh key, and must not hand it to the node before promotion commits.
    /// Apply refuses an issuer other than the committing leader or one whose
    /// CA is not that leader's recorded CA.
    pub fn from_issued(certificate: RejoinCertificate) -> Self {
        Self(certificate)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RejoinCommand {
    pub(crate) authority: LeaderCommandAuthority,
    pub(crate) request: RejoinRequest,
}

/// One revocation that promotion closes, as the leader observed it, with
/// the evidence that its key is excluded from the mesh.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClosedRevocation {
    /// The revocation's journal position.
    pub(crate) revocation: u64,
    pub(crate) target: NodeActor,
    pub(crate) public_key: String,
    pub(crate) mesh: MeshProof,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PromoteCommand {
    pub(crate) authority: LeaderCommandAuthority,
    pub(crate) cleanup: RejoinCleanup,
    pub(crate) certificate: RejoinCertificate,
    pub(crate) profile_version: u64,
    /// In journal order. A list, not a map: the log's untagged entry
    /// wrapper cannot decode integer map keys.
    pub(crate) closes: Vec<ClosedRevocation>,
}

/// Where a promotion stands after one call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RejoinPromotionStep {
    /// The store is of the initial epoch; nothing was proposed.
    InitialEpoch,
    /// The sender is not the incarnation the report names; nothing was
    /// proposed.
    SenderMismatch,
    /// No committed timing profile qualifies for this deployment.
    UnqualifiedProfile,
    /// A revocation needs a drain and the qualified profile has no mesh
    /// drain bounds.
    MeshBoundsUnavailable,
    /// A drain is in progress or its start was just sampled.
    WaitingForMesh,
    /// The promotion committed, or had already committed.
    Promoted,
    Refused(ErrorCode),
}

/// The volatile drain start of one promotion. A new process or leader
/// starts a fresh drain.
#[derive(Default)]
pub struct RejoinPromotionObservation {
    sample: Option<PromotionDrain>,
}

#[derive(Clone)]
struct PromotionDrain {
    authority: LeaderCommandAuthority,
    node: NodeActor,
    revocations: BTreeMap<u64, (NodeActor, String)>,
    profile_version: u64,
    continuity: u64,
    start: RenewalInstant,
}

/// Revocations of an earlier incarnation of `node` that no cleanup has
/// closed: exactly the set the domain's promotion closes.
fn open_revocations(fences: &MeshFences, node: NodeActor) -> BTreeMap<u64, (NodeActor, String)> {
    fences
        .revocations
        .iter()
        .filter(|(_, fence)| {
            fence.target.node_id == node.node_id
                && fence.target.incarnation < node.incarnation
                && fence.cleaned.is_none()
        })
        // A shared cut has at most one slot for each node. After filtering
        // by node ID the index uniquely names the fence and its read-back.
        .map(|(revision, fence)| (revision.index, (fence.target, fence.public_key.clone())))
        .collect()
}

fn rejected(code: ErrorCode) -> Outcome {
    Applied::Rejected(code).into()
}

/// The committing entry carries the command's authority, a voter of the
/// exact applied, stable roster, in this installation and in the recovery
/// epoch the store is in.
fn committed_authority(
    tx: &Connection,
    rows: &Rows<'_>,
    marker: StoreMarker,
    position: LogId,
    authority: LeaderCommandAuthority,
) -> StorageResult<Option<Membership>> {
    if marker.epoch <= INITIAL_EPOCH || installation_epoch(rows)? != marker.epoch {
        return Ok(None);
    }
    if !installation_row(rows)?
        .is_some_and(|installation| installation.id == marker.installation_id)
    {
        return Ok(None);
    }
    let state = control_state(tx)?;
    let epochs = state.epochs();
    let leader = authority.leader;
    let committed = position.committed_leader_id();
    if epochs.current() != marker.epoch
        || !epochs.wrote(marker.epoch, LogPosition::from_log_id(&position))
        || state.pending.is_some()
        || leader.installation_id != marker.installation_id
        || leader.epoch != marker.epoch
        || leader.incarnation == 0
        || committed.term != authority.term
        || committed.node_id != leader.node_id
    {
        return Ok(None);
    }
    let membership: Membership = raft_state(tx, MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;
    if membership.log_id().map(Revision::from_log_id) != Some(authority.membership)
        || membership.get_joint_config().len() != 1
        || !admission::voter(leader, &membership)
    {
        return Ok(None);
    }
    Ok(Some(membership))
}

/// Run a domain step under its own savepoint: a refusal leaves nothing.
fn savepoint(
    tx: &Connection,
    rows: &mut Rows<'_>,
    step: impl FnOnce(&mut Rows<'_>) -> StorageResult<Result<NodeActor, ErrorCode>>,
) -> StorageResult<Outcome> {
    tx.execute_batch("SAVEPOINT recovery_rejoin")
        .map_err(sql_error)?;
    match step(rows) {
        Ok(Ok(_)) => {
            tx.execute_batch("RELEASE recovery_rejoin")
                .map_err(sql_error)?;
            Ok(Applied::Empty.into())
        }
        Ok(Err(code)) => {
            tx.execute_batch("ROLLBACK TO recovery_rejoin; RELEASE recovery_rejoin")
                .map_err(sql_error)?;
            Ok(rejected(code))
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn apply_join(
    tx: &Connection,
    mut rows: Rows<'_>,
    marker: StoreMarker,
    position: LogId,
    command: RejoinCommand,
) -> StorageResult<Outcome> {
    let RejoinCommand { authority, request } = command;
    let Some(membership) = committed_authority(tx, &rows, marker, position, authority)? else {
        return Ok(rejected(ErrorCode::Forbidden));
    };
    // A Raft member keeps its place through membership; the returning node
    // regains a control role only through a later membership change.
    if membership.get_node(&request.node.node_id).is_some() {
        return Ok(rejected(ErrorCode::Forbidden));
    }
    savepoint(tx, &mut rows, |rows| {
        rejoin_node(rows, &request, position.index)
    })
}

pub(crate) fn apply_promote(
    tx: &Connection,
    mut rows: Rows<'_>,
    marker: StoreMarker,
    position: LogId,
    command: PromoteCommand,
) -> StorageResult<Outcome> {
    let PromoteCommand {
        authority,
        cleanup,
        certificate,
        profile_version,
        closes,
    } = command;
    let Some(membership) = committed_authority(tx, &rows, marker, position, authority)? else {
        return Ok(rejected(ErrorCode::Forbidden));
    };
    if membership.get_node(&cleanup.node.node_id).is_some() {
        return Ok(rejected(ErrorCode::Forbidden));
    }
    // The leader-local path issues the certificate from the leader's own CA.
    if certificate.issuer.node_id != authority.leader.node_id {
        return Ok(rejected(ErrorCode::UntrustedCertificateIssuer));
    }
    let Some(profile) =
        replacement::qualified_profile(&rows)?.filter(|profile| profile.version == profile_version)
    else {
        return Ok(rejected(ErrorCode::PreconditionRequired));
    };
    // Every revocation the promotion closes, and no other, is proven
    // excluded, each at its own position, incarnation and key.
    let fences = mesh_fences(&rows)?;
    let open = open_revocations(&fences, cleanup.node);
    if open.len() != closes.len()
        || !open
            .iter()
            .zip(&closes)
            .all(|((&index, (target, key)), proof)| {
                index == proof.revocation && *target == proof.target && *key == proof.public_key
            })
    {
        return Ok(rejected(ErrorCode::VersionConflict));
    }
    let mut nodes = None;
    for proof in &closes {
        let revision = proof.revocation;
        let excluded = match proof.mesh {
            MeshProof::Acknowledged => {
                if nodes.is_none() {
                    nodes = Some(local_nodes(&rows)?);
                }
                mesh_fencing::all_acknowledged(
                    nodes.as_deref().unwrap_or_default(),
                    &fences,
                    proof.target,
                    revision,
                )
            }
            // Replicas validate the arithmetic and trust the leader to have
            // sampled the start after observing every committed revocation.
            MeshProof::Drained { start, end } => profile
                .mesh_drain
                .is_some_and(|bounds| mesh_fencing::drained(bounds, start, end)),
        };
        if !excluded {
            return Ok(rejected(ErrorCode::VersionConflict));
        }
    }
    savepoint(tx, &mut rows, |rows| {
        promote_rejoined_node(rows, &cleanup, &certificate)
    })
}

fn local_nodes(rows: &Rows<'_>) -> StorageResult<Vec<canaveral_domain::Node>> {
    let observation = canaveral_domain::read_view(
        rows,
        Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LocalCluster,
        },
    )?
    .map_err(|_| StoreError::Corrupt)?;
    let View::LocalCluster { nodes, .. } = observation.value else {
        return Err(StoreError::Corrupt);
    };
    Ok(nodes)
}

impl SqliteStore {
    /// `Join` (D32): take an older-epoch survivor back as its next
    /// incarnation, in quarantine, through a Raft entry this leader
    /// proposes. Only a store of an epoch a recovery started proposes it; a
    /// store of the initial epoch refuses with `Forbidden` and appends
    /// nothing. The earlier incarnation's assignments and network slices
    /// must already be released or moved. Returns the committed outcome.
    pub async fn rejoin_survivor(&self, request: AuthenticatedRejoin) -> StorageResult<Outcome> {
        if self.marker().epoch <= INITIAL_EPOCH {
            return Ok(rejected(ErrorCode::Forbidden));
        }
        let authority = self.leader_command_authority().await?;
        self.write_mesh_fence(mesh_fencing::MeshFenceCommand::Rejoin(Box::new(
            RejoinCommand {
                authority,
                request: request.0,
            },
        )))
        .await
    }

    /// `Clean` and `Promote` (D32), one committed boundary at a time. Every
    /// revocation of the node's earlier incarnations that promotion closes
    /// needs mesh exclusion: committed read-back from every recorded node
    /// or a full drain under the committed, qualified mesh drain bounds,
    /// sampled on this leader's clock after it read the revocations. Only
    /// the drain start in `observation` is volatile.
    pub async fn advance_rejoin_promotion(
        &self,
        cleanup: &AuthenticatedRejoinCleanup,
        certificate: &IssuedRejoinCertificate,
        observation: &mut RejoinPromotionObservation,
    ) -> StorageResult<RejoinPromotionStep> {
        let marker = self.marker();
        if marker.epoch <= INITIAL_EPOCH {
            return Ok(RejoinPromotionStep::InitialEpoch);
        }
        if cleanup.sender != cleanup.cleanup.node {
            return Ok(RejoinPromotionStep::SenderMismatch);
        }
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        let authority = self.leader_command_authority().await?;
        let Some(snapshot) = self.read_control_snapshot().await? else {
            return Err(StoreError::Unavailable);
        };
        if snapshot.epoch != marker.epoch || snapshot.installation_id != marker.installation_id {
            return Err(StoreError::Unavailable);
        }
        let Some(profile) = self
            .database
            .snapshot(replacement::qualified_profile)
            .await?
        else {
            return Ok(RejoinPromotionStep::UnqualifiedProfile);
        };
        let node = cleanup.cleanup.node;
        let open = open_revocations(&snapshot.mesh_fences, node);
        let acknowledged = |revision: u64, target: NodeActor| {
            mesh_fencing::all_acknowledged(&snapshot.nodes, &snapshot.mesh_fences, target, revision)
        };
        let mut drained = None;
        if !open
            .iter()
            .all(|(&revision, (target, _))| acknowledged(revision, *target))
        {
            let Some(bounds) = profile.mesh_drain else {
                return Ok(RejoinPromotionStep::MeshBoundsUnavailable);
            };
            let clock = self
                .database
                .renewal_clock()
                .sample(lane.options.gate.as_ref());
            let Some(now) = clock.now else {
                observation.sample = None;
                return Ok(RejoinPromotionStep::WaitingForMesh);
            };
            let Some(start) = observation
                .sample
                .as_ref()
                .filter(|prior| {
                    prior.authority == authority
                        && prior.node == node
                        && prior.revocations == open
                        && prior.profile_version == profile.version
                        && prior.continuity == clock.generation
                        && prior.start.origin == now.origin
                        && prior.start.elapsed_nanos <= now.elapsed_nanos
                })
                .map(|prior| prior.start)
            else {
                observation.sample = Some(PromotionDrain {
                    authority,
                    node,
                    revocations: open,
                    profile_version: profile.version,
                    continuity: clock.generation,
                    start: now,
                });
                return Ok(RejoinPromotionStep::WaitingForMesh);
            };
            if !mesh_fencing::drained(bounds, start, now) {
                return Ok(RejoinPromotionStep::WaitingForMesh);
            }
            drained = Some(MeshProof::Drained { start, end: now });
        }
        let closes = open
            .iter()
            .map(|(&revision, (target, public_key))| {
                let mesh = match &drained {
                    Some(proof) if !acknowledged(revision, *target) => proof.clone(),
                    _ => MeshProof::Acknowledged,
                };
                ClosedRevocation {
                    revocation: revision,
                    target: *target,
                    public_key: public_key.clone(),
                    mesh,
                }
            })
            .collect();
        let command = PromoteCommand {
            authority,
            cleanup: cleanup.cleanup.clone(),
            certificate: certificate.0.clone(),
            profile_version: profile.version,
            closes,
        };
        let outcome = timeout(
            lane,
            lane.write_mesh_fence(mesh_fencing::MeshFenceCommand::PromoteRejoined(Box::new(
                command,
            ))),
        )
        .await?;
        observation.sample = None;
        match outcome {
            Outcome::V1(Applied::Empty) => Ok(RejoinPromotionStep::Promoted),
            Outcome::V1(Applied::Rejected(code)) => Ok(RejoinPromotionStep::Refused(code)),
            _ => Err(StoreError::Corrupt),
        }
    }
}

#[cfg(test)]
impl SqliteStore {
    /// Commit a rejoin entry exactly as given, so tests can show what apply
    /// refuses on actual replicated storage.
    pub(crate) async fn propose_rejoin_entry(
        &self,
        command: mesh_fencing::MeshFenceCommand,
    ) -> StorageResult<Outcome> {
        self.write_mesh_fence(command).await
    }
}
