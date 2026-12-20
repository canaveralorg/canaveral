use super::{mesh_fencing, LeaderCommandAuthority, LossSubject, RenewalInstant};
use crate::{database::sql_error, raft::LogId, records::Rows, SqliteStore};
use canaveral_domain::{
    persistence::{
        lab_loss_timing, loss_timing_profile, lost_vm_needs_release, mesh_fences,
        protected_host_failover, protected_host_loss, release_lost_vm, replace_stateless_vm,
        replacement_receipt,
    },
    Actor, Applied, ErrorCode, LeaseBinding, LeasePosition, LossTimingProfile, NodeActor,
    NodeState, Outcome, Query, QueryKind, StorageResult, StoreError, View,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplacementStep {
    Disabled,
    ControlMember,
    LossNotConfirmed,
    UnqualifiedProfile,
    MeshBoundsUnavailable,
    Revoked,
    WaitingForMesh,
    Placed,
    Released,
    Complete,
    Refused(ErrorCode),
}

#[derive(Default)]
pub struct ReplacementObservation {
    sample: Option<DrainObservation>,
}

#[derive(Clone, Copy)]
struct DrainObservation {
    authority: LeaderCommandAuthority,
    revocation: u64,
    profile_version: u64,
    continuity: u64,
    start: RenewalInstant,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ReplacementCommand {
    authority: LeaderCommandAuthority,
    target: NodeActor,
    loss: LeasePosition,
    revocation: u64,
    profile_version: u64,
    source: Uuid,
    mesh: MeshProof,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum MeshProof {
    Acknowledged,
    Drained {
        start: RenewalInstant,
        end: RenewalInstant,
    },
}

pub(super) fn qualified_profile(rows: &Rows<'_>) -> StorageResult<Option<LossTimingProfile>> {
    let lab = lab_loss_timing(rows)?;
    Ok(loss_timing_profile(rows)?.filter(|profile| profile.provenance.qualifies(lab)))
}

fn subject(target: NodeActor) -> LossSubject {
    LossSubject {
        node_id: target.node_id,
        incarnation: target.incarnation,
    }
}

fn rejected(code: ErrorCode) -> Outcome {
    Applied::Rejected(code).into()
}

pub(crate) fn apply(
    tx: &Connection,
    mut rows: Rows<'_>,
    position: LogId,
    command: ReplacementCommand,
    release_only: bool,
    observed_at: Option<canaveral_domain::Timestamp>,
) -> StorageResult<Outcome> {
    let ReplacementCommand {
        authority,
        target,
        loss,
        revocation,
        profile_version,
        source,
        mesh,
    } = command;
    if let Some(receipt) = replacement_receipt(&rows, source)? {
        return Ok(
            if !release_only && receipt.loss == loss && receipt.revocation == revocation {
                Applied::StatelessReplacement(receipt).into()
            } else {
                rejected(ErrorCode::OperationConflict)
            },
        );
    }
    if !protected_host_failover(&rows)?
        || position.committed_leader_id().term != authority.term
        || position.committed_leader_id().node_id != authority.leader.node_id
        || !super::loss_history::apply_eligible(tx, subject(target))?
        || !rows.node(target.node_id)?.is_some_and(|node| {
            node.cluster.incarnation == target.incarnation
                && node.cluster.state == NodeState::Active
                && !node.cluster.roles.control
        })
    {
        return Ok(rejected(ErrorCode::Forbidden));
    }
    if !protected_host_loss(&rows, target)?
        .is_some_and(|record| record.closes_authority() && record.confirmation == loss)
    {
        return Ok(rejected(ErrorCode::NotFound));
    }
    let Some(profile) =
        qualified_profile(&rows)?.filter(|profile| profile.version == profile_version)
    else {
        return Ok(rejected(ErrorCode::PreconditionRequired));
    };
    let fences = mesh_fences(&rows)?;
    if !fences
        .at(revocation)
        .any(|(_, fence)| fence.target == target)
    {
        return Ok(rejected(ErrorCode::VersionConflict));
    }
    let excluded = match mesh {
        MeshProof::Acknowledged => {
            let observation = canaveral_domain::read_view(
                &rows,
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
            mesh_fencing::all_acknowledged(&nodes, &fences, target, revocation)
        }
        // Replicas validate the arithmetic and trust the leader to sample
        // the start after observing the committed revocation.
        MeshProof::Drained { start, end } => profile
            .mesh_drain
            .is_some_and(|bounds| mesh_fencing::drained(bounds, start, end)),
    };
    if !excluded {
        return Ok(rejected(ErrorCode::VersionConflict));
    }
    let mut admission = None;
    rows.visit_lease_inventory(|entry| {
        let candidate = entry.admission();
        if candidate.execution.execution_generation != source {
            return Ok(true);
        }
        if !entry.retired()
            && candidate.execution.node == target
            && candidate.execution.installation_id == authority.leader.installation_id
            && candidate.execution.epoch == authority.leader.epoch
            && candidate.binding == LeaseBinding::Vm
        {
            admission = Some(candidate);
        }
        Ok(false)
    })?;
    let Some(admission) = admission else {
        return Ok(rejected(ErrorCode::PermanentPlacementStale));
    };
    tx.execute_batch("SAVEPOINT stateless_replacement")
        .map_err(sql_error)?;
    rows.track_command_writes();
    let result = if release_only {
        release_lost_vm(&mut rows, admission)?.map(|()| Applied::Empty)
    } else {
        replace_stateless_vm(&mut rows, admission, loss, revocation, observed_at)?
            .map(Applied::StatelessReplacement)
    };
    match result {
        Ok(applied) => {
            super::renewal::retire(tx, rows.retired_vms().iter().copied())?;
            tx.execute_batch("RELEASE stateless_replacement")
                .map_err(sql_error)?;
            Ok(applied.into())
        }
        Err(code) => {
            tx.execute_batch("ROLLBACK TO stateless_replacement; RELEASE stateless_replacement")
                .map_err(sql_error)?;
            Ok(rejected(code))
        }
    }
}

impl SqliteStore {
    pub async fn stateless_replacement_receipt(
        &self,
        source: Uuid,
    ) -> StorageResult<Option<canaveral_domain::StatelessReplacement>> {
        self.database
            .snapshot(move |rows| replacement_receipt(rows, source))
            .await
    }

    /// Drive one committed boundary at a time. Only the drain observation is
    /// volatile. A new process or leader takes a fresh sample before waiting.
    pub async fn advance_stateless_replacement(
        &self,
        target: NodeActor,
        observation: &mut ReplacementObservation,
    ) -> StorageResult<ReplacementStep> {
        self.advance_replacement(target, observation, None).await
    }

    /// Proposes a replacement using a wall-clock sample from the current leader.
    /// Replicas use the recorded sample with their committed host contacts.
    pub async fn advance_stateless_replacement_at(
        &self,
        target: NodeActor,
        observation: &mut ReplacementObservation,
        observed_at: canaveral_domain::Timestamp,
    ) -> StorageResult<ReplacementStep> {
        self.advance_replacement(target, observation, Some(observed_at))
            .await
    }

    async fn advance_replacement(
        &self,
        target: NodeActor,
        observation: &mut ReplacementObservation,
        observed_at: Option<canaveral_domain::Timestamp>,
    ) -> StorageResult<ReplacementStep> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        if !self.protected_host_failover().await? {
            return Ok(ReplacementStep::Disabled);
        }
        let authority = self
            .leader_command_authority()
            .await
            .map_err(|_| StoreError::Unavailable)?;
        let Some(snapshot) = self.read_control_snapshot().await? else {
            return Err(StoreError::Unavailable);
        };
        if snapshot.peers.contains_key(&target.node_id) {
            return Ok(ReplacementStep::ControlMember);
        }
        let (loss, profile, source) = self
            .database
            .snapshot(move |rows| {
                let loss =
                    protected_host_loss(rows, target)?.filter(|record| record.closes_authority());
                let profile = qualified_profile(rows)?;
                let mut source = None;
                rows.visit_lease_inventory(|entry| {
                    let admission = entry.admission();
                    if !entry.retired()
                        && admission.execution.node == target
                        && admission.binding == LeaseBinding::Vm
                    {
                        let Some(release_only) = lost_vm_needs_release(rows, admission)? else {
                            return Ok(true);
                        };
                        if source.is_none() || release_only {
                            source = Some((admission.execution.execution_generation, release_only));
                        }
                        return Ok(!release_only);
                    }
                    Ok(true)
                })?;
                Ok((loss, profile, source))
            })
            .await?;
        let Some(loss) = loss else {
            return Ok(ReplacementStep::LossNotConfirmed);
        };
        let Some(profile) = profile else {
            return Ok(ReplacementStep::UnqualifiedProfile);
        };
        let Some((source, release_only)) = source else {
            return Ok(ReplacementStep::Complete);
        };
        let Some(revocation) = snapshot
            .mesh_fences
            .revocations
            .iter()
            .find(|(_, fence)| fence.target == target)
            .map(|(revision, _)| revision.index)
        else {
            let command = mesh_fencing::MeshFenceCommand::RevokeLost {
                target,
                loss: loss.confirmation,
            };
            return match self.write_mesh_fence(command).await? {
                Outcome::V1(Applied::Empty) => Ok(ReplacementStep::Revoked),
                Outcome::V1(Applied::Rejected(code)) => Ok(ReplacementStep::Refused(code)),
                _ => Err(StoreError::Corrupt),
            };
        };
        let mesh = if mesh_fencing::all_acknowledged(
            &snapshot.nodes,
            &snapshot.mesh_fences,
            target,
            revocation,
        ) {
            MeshProof::Acknowledged
        } else {
            let Some(bounds) = profile.mesh_drain else {
                return Ok(ReplacementStep::Refused(ErrorCode::PreconditionRequired));
            };
            let clock = self
                .database
                .renewal_clock()
                .sample(lane.options.gate.as_ref());
            let Some(now) = clock.now else {
                observation.sample = None;
                return Ok(ReplacementStep::WaitingForMesh);
            };
            let Some(start) = observation
                .sample
                .filter(|prior| {
                    prior.authority == authority
                        && prior.revocation == revocation
                        && prior.profile_version == profile.version
                        && prior.continuity == clock.generation
                        && prior.start.origin == now.origin
                        && prior.start.elapsed_nanos <= now.elapsed_nanos
                })
                .map(|prior| prior.start)
            else {
                observation.sample = Some(DrainObservation {
                    authority,
                    revocation,
                    profile_version: profile.version,
                    continuity: clock.generation,
                    start: now,
                });
                return Ok(ReplacementStep::WaitingForMesh);
            };
            if !mesh_fencing::drained(bounds, start, now) {
                return Ok(ReplacementStep::WaitingForMesh);
            }
            MeshProof::Drained { start, end: now }
        };
        let command = Box::new(ReplacementCommand {
            authority,
            target,
            loss: loss.confirmation,
            revocation,
            profile_version: profile.version,
            source,
            mesh,
        });
        let command = match (release_only, observed_at) {
            (true, _) => mesh_fencing::MeshFenceCommand::ReleaseLostVm(command),
            (false, Some(observed_at)) if lane.vm_dispatch_enabled().await? => {
                mesh_fencing::MeshFenceCommand::ReplaceWithRecentHost {
                    command,
                    observed_at,
                }
            }
            (false, _) => mesh_fencing::MeshFenceCommand::Replace(command),
        };
        match self.write_mesh_fence(command).await? {
            Outcome::V1(Applied::Empty) if release_only => Ok(ReplacementStep::Released),
            Outcome::V1(Applied::StatelessReplacement(_)) => Ok(ReplacementStep::Placed),
            Outcome::V1(Applied::Rejected(code)) => Ok(ReplacementStep::Refused(code)),
            _ => Err(StoreError::Corrupt),
        }
    }
}
