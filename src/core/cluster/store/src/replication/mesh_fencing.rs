use super::{timeout, PeerIdentity, RenewalInstant, Replication};
use crate::{
    raft::{LogId, Prepared},
    records::Rows,
    SqliteStore,
};
use canaveral_domain::{
    persistence::{mesh_fences, Record, RecordKey, Transaction},
    Applied, ErrorCode, MeshDrainBounds, MeshFences, MeshReadBack, MeshRevision, MeshRevocation,
    NodeActor, NodeState, Outcome, StorageResult, StoreError,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{io, time::Duration};
use uuid::Uuid;

pub const MESH_LEASE_DURATION: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum MeshFenceCommand {
    Revoke(NodeActor),
    RevokeLost {
        target: NodeActor,
        loss: canaveral_domain::LeasePosition,
    },
    Replace(Box<super::replacement::ReplacementCommand>),
    ReplaceWithRecentHost {
        command: Box<super::replacement::ReplacementCommand>,
        observed_at: canaveral_domain::Timestamp,
    },
    ReleaseLostVm(Box<super::replacement::ReplacementCommand>),
    ReadBack {
        origin: PeerIdentity,
        survivor: NodeActor,
        through: u64,
    },
    /// Commits cleanup evidence. The caller must first confirm mesh exclusion
    /// through the gate, including read-back or deadline drain for every survivor.
    Cleaned {
        target: NodeActor,
        successor: NodeActor,
        successor_key: String,
    },
    /// D32 `Join` in an epoch a recovery started. Never proposed on a store
    /// of the initial epoch, and refused there at apply.
    Rejoin(Box<super::rejoin::RejoinCommand>),
    /// D32 `Promote`, with mesh exclusion for every revocation it closes.
    PromoteRejoined(Box<super::rejoin::PromoteCommand>),
}

fn actor(node: &canaveral_domain::Node) -> NodeActor {
    NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    }
}

/// Apply a committed mesh fence entry. Only the recovery rejoin commands
/// read the store's marker, so the other commands apply exactly as before.
pub(crate) fn apply_committed(
    tx: &Connection,
    rows: Rows<'_>,
    marker: crate::StoreMarker,
    position: LogId,
    command: MeshFenceCommand,
) -> StorageResult<Outcome> {
    match command {
        MeshFenceCommand::Rejoin(command) => {
            super::rejoin::apply_join(tx, rows, marker, position, *command)
        }
        MeshFenceCommand::PromoteRejoined(command) => {
            super::rejoin::apply_promote(tx, rows, marker, position, *command)
        }
        command => apply(tx, rows, position, command),
    }
}

pub(crate) fn apply(
    tx: &Connection,
    mut rows: Rows<'_>,
    position: LogId,
    command: MeshFenceCommand,
) -> StorageResult<Outcome> {
    let mut fences = mesh_fences(&rows)?;
    let refused = || Ok(Applied::Rejected(ErrorCode::Forbidden).into());
    match command {
        // Without the store's marker there is no epoch to check.
        MeshFenceCommand::Rejoin(_) | MeshFenceCommand::PromoteRejoined(_) => return refused(),
        MeshFenceCommand::RevokeLost { target, loss } => {
            if !canaveral_domain::persistence::protected_host_failover(&rows)? {
                return refused();
            }
            if !canaveral_domain::persistence::protected_host_loss(&rows, target)?
                .is_some_and(|record| record.closes_authority() && record.confirmation == loss)
            {
                return Ok(Applied::Rejected(ErrorCode::NotFound).into());
            }
            return apply(tx, rows, position, MeshFenceCommand::Revoke(target));
        }
        MeshFenceCommand::Replace(command) => {
            return super::replacement::apply(tx, rows, position, *command, false, None);
        }
        MeshFenceCommand::ReplaceWithRecentHost {
            command,
            observed_at,
        } => {
            return super::replacement::apply(
                tx,
                rows,
                position,
                *command,
                false,
                Some(observed_at),
            );
        }
        MeshFenceCommand::ReleaseLostVm(command) => {
            return super::replacement::apply(tx, rows, position, *command, true, None);
        }
        MeshFenceCommand::Revoke(target) => {
            if fences
                .revocations
                .values()
                .any(|fence| fence.target == target)
            {
                return Ok(Applied::Empty.into());
            }
            if fences.revocations.len() >= MeshFences::MAX_REVOCATIONS {
                return Ok(Applied::Rejected(ErrorCode::MeshFenceCapacity).into());
            }
            // A joint configuration, an outstanding membership operation,
            // voters and learners all stay outside this host-only path.
            if !super::loss_history::apply_eligible(
                tx,
                super::LossSubject {
                    node_id: target.node_id,
                    incarnation: target.incarnation,
                },
            )? {
                return refused();
            }
            let Some(node) = rows.node(target.node_id)? else {
                return refused();
            };
            if actor(&node) != target
                || node.cluster.roles.control
                || node.cluster.state == NodeState::Joining
            {
                return refused();
            }
            let membership: crate::raft::Membership =
                crate::database::raft_state(tx, crate::raft::MEMBERSHIP)?
                    .ok_or(StoreError::Corrupt)?;
            for (id, _) in membership.nodes() {
                if rows.node(*id)?.is_some_and(|member| {
                    member.cluster.identity.mesh_public_key == node.cluster.identity.mesh_public_key
                }) {
                    return refused();
                }
            }
            fences.revocations.insert(
                MeshRevision::at(position.index),
                MeshRevocation {
                    target,
                    public_key: node.cluster.identity.mesh_public_key.clone(),
                    cleaned: None,
                    recovery_incarnation: None,
                },
            );
        }
        MeshFenceCommand::ReadBack {
            origin,
            survivor,
            through,
        } => {
            let membership = crate::database::raft_state(tx, crate::raft::MEMBERSHIP)?
                .ok_or(StoreError::Corrupt)?;
            let Some(node) = rows.node(survivor.node_id)? else {
                return refused();
            };
            if !super::raft_voter(origin, &membership)
                || actor(&node) != survivor
                || node.cluster.state != NodeState::Active
                || through >= position.index
            {
                return refused();
            }
            if !fences.needs_ack(survivor, through) {
                return Ok(Applied::Empty.into());
            }
            if fences.read_back.len() >= MeshFences::MAX_READ_BACK
                && !fences.read_back.contains_key(&survivor.node_id)
            {
                return Ok(Applied::Rejected(ErrorCode::MeshFenceCapacity).into());
            }
            fences.read_back.insert(
                survivor.node_id,
                MeshReadBack {
                    incarnation: survivor.incarnation,
                    through,
                },
            );
        }
        MeshFenceCommand::Cleaned {
            target,
            successor,
            successor_key,
        } => {
            let Some(node) = rows.node(successor.node_id)? else {
                return refused();
            };
            if actor(&node) != successor
                || successor.node_id != target.node_id
                || successor.incarnation <= target.incarnation
                || node.cluster.state != NodeState::Active
                || node.cluster.identity.mesh_public_key != successor_key
                || fences
                    .revocations
                    .values()
                    .any(|fence| fence.public_key == successor_key)
            {
                return refused();
            }
            let Some(fence) = fences
                .revocations
                .values_mut()
                .find(|fence| fence.target == target)
            else {
                return refused();
            };
            if fence.cleaned.is_some() {
                return Ok(Applied::Empty.into());
            }
            fence.cleaned = Some(successor);
        }
    }
    rows.put(RecordKey::MeshFences, Record::MeshFences(fences))?;
    Ok(Applied::Empty.into())
}

/// Observation of one committed revocation. A sample is taken after a
/// linearizable read. An older mesh plan's challenge must predate that
/// revocation, so a full drain from this sample bounds every old grant.
/// The acknowledgement shortcut requires a report from every other recorded
/// node, including Removed and Joining rows. Any recorded incarnation above
/// one requires a full drain: an earlier incarnation of any survivor may
/// still hold a grant, and the current incarnation cannot acknowledge for it.
pub struct MeshExclusion {
    installation: Uuid,
    epoch: u64,
    pub revision: u64,
    pub pending: Vec<NodeActor>,
    // Older incarnations can still have an outstanding grant. A newer
    // incarnation's acknowledgement cannot cover them.
    older_incarnations: bool,
    observed: Option<RenewalInstant>,
}

pub(super) fn all_acknowledged(
    nodes: &[canaveral_domain::Node],
    fences: &MeshFences,
    target: NodeActor,
    revision: u64,
) -> bool {
    nodes.iter().all(|node| {
        node.cluster.incarnation == 1
            && (actor(node) == target || fences.acknowledged(actor(node), revision))
    })
}

pub(super) fn drained(bounds: MeshDrainBounds, start: RenewalInstant, now: RenewalInstant) -> bool {
    !start.origin.is_nil()
        && now.origin == start.origin
        && matches!(
            (now.elapsed_nanos.checked_sub(start.elapsed_nanos), bounds.wait_ns(MESH_LEASE_DURATION.as_nanos() as u64)),
            (Some(elapsed), Some(wait)) if elapsed >= wait
        )
}

impl MeshExclusion {
    pub fn all_acknowledged(&self) -> bool {
        self.pending.is_empty() && !self.older_incarnations
    }

    pub fn confirmed_since(&self, before: &Self, bounds: MeshDrainBounds) -> bool {
        self.installation == before.installation
            && self.epoch == before.epoch
            && self.revision == before.revision
            && (self.all_acknowledged()
                || before
                    .observed
                    .zip(self.observed)
                    .is_some_and(|(start, now)| drained(bounds, start, now)))
    }
}

impl Replication {
    pub(super) async fn write_mesh_fence(&self, command: MeshFenceCommand) -> io::Result<Outcome> {
        if matches!(
            command,
            MeshFenceCommand::ReleaseLostVm(_) | MeshFenceCommand::ReplaceWithRecentHost { .. }
        ) {
            self.require_vm_dispatch().await?;
        }
        self.require_voter().await?;
        self.allow_local(&[]).await?;
        let outcome = self
            .node()?
            .client_write(Prepared::MeshFence(Box::new(command)))
            .await
            .map_err(io::Error::other)?
            .data
            .ok_or_else(super::unavailable)?;
        if outcome == Outcome::V1(Applied::Rejected(ErrorCode::MeshFenceCapacity)) {
            tracing::warn!(
                condition = "mesh_fence_capacity",
                limit = MeshFences::MAX_REVOCATIONS,
                "mesh fencing journal cannot accept another entry"
            );
        }
        Ok(outcome)
    }
}

impl SqliteStore {
    /// Explicit, leader-local revocation for administration.
    pub async fn revoke_mesh(&self, target: NodeActor) -> StorageResult<Outcome> {
        self.write_mesh_fence(MeshFenceCommand::Revoke(target))
            .await
    }

    /// Trusted recovery entry point. The caller must have verified the
    /// successor's cleanup against the committed assignments and confirmed
    /// the target's mesh exclusion with the gate before calling.
    pub async fn confirm_mesh_cleanup(
        &self,
        target: NodeActor,
        successor: NodeActor,
        successor_key: String,
    ) -> StorageResult<Outcome> {
        self.write_mesh_fence(MeshFenceCommand::Cleaned {
            target,
            successor,
            successor_key,
        })
        .await
    }

    pub(super) async fn write_mesh_fence(
        &self,
        command: MeshFenceCommand,
    ) -> StorageResult<Outcome> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        timeout(lane, lane.write_mesh_fence(command)).await
    }

    /// Commit authenticated mesh worker read-back, through the leader if needed.
    pub async fn acknowledge_mesh(
        &self,
        survivor: NodeActor,
        through: u64,
    ) -> StorageResult<Outcome> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        timeout(lane, async {
            lane.require_voter().await?;
            if lane.local_leader().await? {
                return lane
                    .write_mesh_fence(MeshFenceCommand::ReadBack {
                        origin: lane.local,
                        survivor,
                        through,
                    })
                    .await;
            }
            let leader = lane.known_leader().await?;
            let response = lane
                .rpc(
                    &leader,
                    super::Request::MeshReadBack { survivor, through },
                    super::RPC_TIMEOUT,
                )
                .await?;
            match response {
                super::Response::Outcome(outcome) => Ok(outcome),
                _ => Err(super::unavailable()),
            }
        })
        .await
    }

    /// Read the exclusion required by replacement. Take a new observation
    /// after a clock discontinuity and a full drain after that observation.
    pub async fn mesh_exclusion(
        &self,
        target: NodeActor,
        sample_clock: impl FnOnce() -> Option<RenewalInstant>,
    ) -> StorageResult<Option<MeshExclusion>> {
        let Some(snapshot) = self.read_control_snapshot().await? else {
            return Ok(None);
        };
        let Some(revision) = snapshot
            .mesh_fences
            .revocations
            .iter()
            .find(|(_, fence)| fence.target == target)
            .map(|(revision, _)| revision.index)
        else {
            return Ok(None);
        };
        let pending = snapshot
            .nodes
            .iter()
            .map(actor)
            .filter(|&node| node != target && !snapshot.mesh_fences.acknowledged(node, revision))
            .collect();
        Ok(Some(MeshExclusion {
            installation: snapshot.installation_id,
            epoch: snapshot.epoch,
            revision,
            pending,
            older_incarnations: snapshot
                .nodes
                .iter()
                .any(|node| node.cluster.incarnation > 1),
            observed: sample_clock(),
        }))
    }
}
