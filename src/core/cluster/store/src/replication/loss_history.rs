use super::{
    Configuration, ConsensusGate, GateDecision, GateState, LeaderCommand, LeaderCommandAuthority,
    LeaderCommandPhase, LogPosition, PeerIdentity, RenewalCutoff, RenewalInstant, Replication,
};
use crate::{
    database::{decode, encode, raft_state, save_raft_state, sql_error, sql_index},
    raft::{Entry, LogId, Membership, Payload, Prepared, Vote, MEMBERSHIP, VOTE},
    records::Rows,
    Database, SqliteStore,
};
use canaveral_domain::{Actor, Command, Fingerprint, Outcome, StorageResult, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::io;
use uuid::Uuid;

const ANCHOR: &str = "loss_anchor";
const COMMITTED: &str = "loss_committed";

/// Exact identity of a retained Raft entry in this store format.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EntryIdentity {
    pub position: LogPosition,
    pub digest: Fingerprint,
}

/// Configuration checked against the locally pinned stable roster at append.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AssignedConfiguration {
    pub installation_id: Uuid,
    pub epoch: u64,
    pub entry: EntryIdentity,
    pub predecessor: EntryIdentity,
    pub configuration: Configuration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LossSubject {
    pub node_id: Uuid,
    pub incarnation: u64,
}

impl From<canaveral_domain::NodeActor> for LossSubject {
    fn from(node: canaveral_domain::NodeActor) -> Self {
        Self {
            node_id: node.node_id,
            incarnation: node.incarnation,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HistoricalLossPin {
    pub subject: LossSubject,
    pub assigned: AssignedConfiguration,
}

/// Most unresolved pins a [`LossPinSummary`] lists.
pub const LOSS_PIN_SUMMARY_LIMIT: usize = 8;

/// One unresolved local slot: the log index and the host it would declare
/// lost. It omits the assigned configuration and the entry digest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LossPinSlot {
    pub index: u64,
    pub subject: LossSubject,
}

/// This replica's unresolved historical loss pins, read in one statement.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LossPinSummary {
    /// Every unresolved pin, including overwritten entries at one index.
    pub count: u64,
    /// The oldest pins by index then digest, at most [`LOSS_PIN_SUMMARY_LIMIT`].
    pub oldest: Vec<LossPinSlot>,
}

/// Origin-local data for checking the complete protected inventory and its
/// conservative elapsed bound. The clock samples never travel in Raft entries.
pub struct LossAdmission<'a> {
    pub assigned: &'a AssignedConfiguration,
    pub phase: LeaderCommandPhase,
    pub subject: LossSubject,
    pub installation: RenewalInstant,
    pub sampled_at: RenewalInstant,
    pub cutoff_revision: u64,
    pub grant_cutoff: Option<RenewalCutoff>,
}

/// Replica-identical context for applying an accepted loss confirmation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LossApplyEvidence {
    pub installation_id: Uuid,
    pub epoch: u64,
    pub membership: super::Revision,
    pub subject: LossSubject,
    pub operation_id: Uuid,
    pub intent: EntryIdentity,
    pub confirmation: EntryIdentity,
}

pub(crate) fn apply_evidence(
    tx: &Connection,
    db: &Database,
    id: LogId,
    predecessor: super::LogPosition,
    request: &LeaderCommand,
    subject: LossSubject,
) -> StorageResult<LossApplyEvidence> {
    let encoded: Vec<u8> = tx
        .query_row(
            "SELECT evidence FROM loss_positions WHERE position = ?1 AND confirmation",
            [sql_index(id.index)?],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or(StoreError::Corrupt)?;
    let assigned: AssignedConfiguration = decode(&encoded)?;
    let bytes = super::persistence::log_bytes(tx, id.index)?.ok_or(StoreError::Corrupt)?;
    let entry = entry_identity(id, &bytes);
    let marker = db.marker();
    if assigned.entry != entry
        || assigned.predecessor.position != predecessor
        || assigned.installation_id != marker.installation_id
        || assigned.epoch != marker.epoch
        || assigned.configuration.revision != Some(request.authority.membership)
    {
        return Err(StoreError::Corrupt);
    }
    let Command::V2(body) = request.command();
    let operation = body
        .operation
        .as_ref()
        .filter(|operation| !operation.id.is_nil())
        .ok_or(StoreError::Corrupt)?;
    Ok(LossApplyEvidence {
        installation_id: assigned.installation_id,
        epoch: assigned.epoch,
        membership: request.authority.membership,
        subject,
        operation_id: operation.id,
        intent: assigned.predecessor,
        confirmation: entry,
    })
}

/// Local leader attribution from the durable Raft commit frontier.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LossCommitEvidence {
    pub confirmation: EntryIdentity,
    pub issuer: PeerIdentity,
    pub committing_term: u64,
    pub membership: super::Revision,
    pub committed_through: LogPosition,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Anchor {
    authority: LeaderCommandAuthority,
    installation: RenewalInstant,
    observed: RenewalInstant,
    barrier: LogPosition,
    cutoff_revision: u64,
    admitted: Option<(EntryIdentity, EntryIdentity)>,
}

#[derive(Serialize)]
struct TimedAdmission {
    installation: RenewalInstant,
    sampled_at: RenewalInstant,
    cutoff_revision: u64,
    grant_cutoff: Option<RenewalCutoff>,
}

fn continuous(prior: RenewalInstant, now: RenewalInstant) -> bool {
    prior.origin == now.origin && prior.elapsed_nanos <= now.elapsed_nanos
}

pub(super) fn anchor(tx: &Connection) -> StorageResult<Option<Anchor>> {
    Ok(raft_state(tx, ANCHOR)?.flatten())
}

pub(super) fn save_anchor(tx: &Connection, anchor: Option<Anchor>) -> StorageResult<()> {
    save_raft_state(tx, ANCHOR, &anchor)
}

/// Test fixture: a loss installation anchored at `at` by `authority`.
#[cfg(test)]
pub(crate) fn save_test_anchor(
    tx: &Connection,
    authority: LeaderCommandAuthority,
    at: RenewalInstant,
) -> StorageResult<()> {
    save_anchor(
        tx,
        Some(Anchor {
            authority,
            installation: at,
            observed: at,
            barrier: LogPosition {
                term: authority.term,
                leader: authority.leader.node_id,
                index: authority.membership.index,
            },
            cutoff_revision: 0,
            admitted: None,
        }),
    )
}

/// Test access: the installation sample of the durable loss anchor, if any.
#[cfg(test)]
pub(crate) fn anchored_installation(tx: &Connection) -> StorageResult<Option<RenewalInstant>> {
    Ok(anchor(tx)?.map(|anchor| anchor.installation))
}

/// Test access: the authority of the durable loss anchor, if any.
#[cfg(test)]
pub(crate) fn anchored_authority(tx: &Connection) -> StorageResult<Option<LeaderCommandAuthority>> {
    Ok(anchor(tx)?.map(|anchor| anchor.authority))
}

pub(super) fn save_preflight(
    connection: &Connection,
    mut next: Option<Anchor>,
    allowed: bool,
) -> StorageResult<()> {
    if !allowed {
        next = next.map(|mut anchor| {
            anchor.admitted = None;
            anchor
        });
    }
    if next != anchor(connection)? {
        save_anchor(connection, next)?;
    }
    Ok(())
}

pub(crate) fn classified<'a>(
    gate: &dyn ConsensusGate,
    entry: &'a Entry,
) -> Option<(&'a LeaderCommand, LeaderCommandPhase, LossSubject)> {
    let (request, phase) = match &entry.payload {
        Payload::Normal(Prepared::LeaderIntent(request)) => (request, LeaderCommandPhase::Intent),
        Payload::Normal(Prepared::LeaderConfirmation { intent, request }) => (
            request,
            LeaderCommandPhase::Confirmation { intent: *intent },
        ),
        _ => return None,
    };
    Some((request, phase, gate.loss_subject(request.command())?))
}

pub(crate) fn has_operation(command: &Command) -> bool {
    let Command::V2(body) = command;
    body.operation
        .as_ref()
        .is_some_and(|operation| !operation.id.is_nil())
}

impl Replication {
    pub(super) async fn prepare_loss(
        &self,
        authority: LeaderCommandAuthority,
        command: Option<Command>,
    ) -> io::Result<()> {
        use openraft::ReadPolicy;
        if self.command_authority().await? != authority {
            return Err(super::unavailable());
        }
        let roster = self.signing_roster().await.map_err(|_| super::refused())?;
        let node = self.node()?;
        // A break observed during the quorum read requires another barrier.
        let interval = self
            .database
            .renewal_clock()
            .begin_loss_barrier(self.options.gate.as_ref())
            .ok_or_else(super::refused)?;
        let (barrier, _) = node
            .get_read_log_id(ReadPolicy::ReadIndex)
            .await
            .map_err(|_| super::unavailable())?;
        let barrier = *barrier.log_id();
        let boundary = LogPosition::from_log_id(&barrier);
        if boundary.term != authority.term || boundary.leader != authority.leader.node_id {
            return Err(super::unavailable());
        }
        node.wait(None)
            .applied_index_at_least(Some(boundary.index), "loss installation boundary")
            .await
            .map_err(|_| super::unavailable())?;
        if self.command_authority().await? != authority
            || !node
                .with_raft_state(move |state| super::renewal::agrees(state, &roster))
                .await
                .map_err(|_| super::unavailable())?
        {
            return Err(super::unavailable());
        }
        let db = self.database.clone();
        let installed = self
            .database
            .run(move |handle| {
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let gate = db.gate().ok_or(StoreError::Unavailable)?.1.as_ref();
                let observation = db.renewal_clock().sample(gate);
                let now = observation
                    .now
                    .filter(|_| observation.generation == interval);
                let (cutoff_revision, cutoff, has_grant) =
                    super::renewal::loss_cutoff(&tx, now, true)?;
                let now = now.filter(|sample| {
                    !has_grant || cutoff.is_some_and(|grant| continuous(grant.at, *sample))
                });
                let previous = anchor(&tx)?.filter(|prior| {
                    observation.installed
                        && prior.authority == authority
                        && now.is_some_and(|sample| continuous(prior.observed, sample))
                });
                if previous.is_none() && now.is_some() {
                    super::loss_inventory::install(&tx)?;
                }
                if let (Some(now), Some(command)) = (now, command.as_ref()) {
                    let rows = Rows::new(
                        &tx,
                        #[cfg(test)]
                        None,
                    );
                    if let Some(position) = super::loss_inventory::inert_position(&rows, command)? {
                        super::loss_inventory::start_reconfirmation(&tx, position, now)?;
                    }
                }
                let next = now.map(|observed| {
                    let installation = previous.map_or(observed, |prior| prior.installation);
                    Anchor {
                        authority,
                        installation,
                        observed,
                        barrier: boundary,
                        cutoff_revision,
                        admitted: None,
                    }
                });
                save_anchor(&tx, next)?;
                tx.commit().map_err(sql_error)?;
                db.renewal_clock().mark_installed(observation.generation);
                Ok(next.is_some())
            })
            .await
            .map_err(crate::raft::io_error)?;
        if !installed {
            return Err(super::refused());
        }
        Ok(())
    }

    /// An intact installation needs only a local clock sample. Installing
    /// a missing or invalid anchor, like the first half of a loss, takes
    /// the same authority check, membership lock and store budget as
    /// `execute_leader_command`, and a failure invalidates the anchor just
    /// as a failed admission does. Contention on the membership lock returns
    /// before the barrier and leaves the anchor as it was.
    pub(super) async fn prepare_loss_wait(
        &self,
        authority: LeaderCommandAuthority,
    ) -> StorageResult<()> {
        if self.database.gate().is_none()
            || super::timeout(self, self.command_authority()).await? != authority
        {
            return Err(StoreError::Unavailable);
        }
        // Probing the wait grants no authority. A healthy repeat does not
        // take the membership lane or run another quorum round. Even if the
        // term or clock changes after this read, a real loss must still pass
        // its own barrier and validate the anchor under the membership lock.
        let db = self.database.clone();
        let installed = self
            .database
            .run(move |handle| {
                let Some(prior) =
                    anchor(&handle.connection)?.filter(|prior| prior.authority == authority)
                else {
                    return Ok(false);
                };
                let gate = db.gate().ok_or(StoreError::Unavailable)?.1.as_ref();
                let observation = db.renewal_clock().sample(gate);
                Ok(observation.installed
                    && observation
                        .now
                        .is_some_and(|now| continuous(prior.observed, now)))
            })
            .await?;
        if installed {
            return Ok(());
        }
        let _membership = self
            .membership_operation
            .try_lock()
            .map_err(|_| StoreError::Unavailable)?;
        let prepared = super::transport::deadline(
            self.clock(),
            super::RPC_TIMEOUT,
            self.prepare_loss(authority, None),
        )
        .await;
        if prepared.is_err() {
            self.database
                .run(|handle| save_anchor(&handle.connection, None))
                .await?;
            return Err(StoreError::Unavailable);
        }
        Ok(())
    }
}

fn timed_admission(
    tx: &Connection,
    db: &Database,
    request: &LeaderCommand,
    assigned: &AssignedConfiguration,
    phase: LeaderCommandPhase,
    subject: LossSubject,
    preflight: bool,
) -> StorageResult<Option<TimedAdmission>> {
    let Some(mut anchor) = anchor(tx)? else {
        return Ok(None);
    };
    let gate = db.gate().ok_or(StoreError::Unavailable)?.1.as_ref();
    let observation = db.renewal_clock().sample(gate);
    let Some(now) = observation.now.filter(|_| observation.installed) else {
        save_anchor(tx, None)?;
        return Ok(None);
    };
    if !continuous(anchor.observed, now) {
        save_anchor(tx, None)?;
        return Ok(None);
    }
    let (revision, cutoff, has_grant) = super::renewal::loss_cutoff(tx, Some(now), false)?;
    let identity = (assigned.entry, assigned.predecessor);
    if anchor.authority != request.authority
        || revision != anchor.cutoff_revision
        || revision == u64::MAX
        || (has_grant && cutoff.is_none_or(|cutoff| !continuous(cutoff.at, now)))
        || anchor.barrier.index > assigned.predecessor.position.index
        || anchor.barrier.term != assigned.predecessor.position.term
        || anchor.barrier.leader != assigned.predecessor.position.leader
        || (!preflight && anchor.admitted != Some(identity))
    {
        return Ok(None);
    }
    let rows = Rows::new(
        tx,
        #[cfg(test)]
        None,
    );
    let installation =
        if let Some(position) = super::loss_inventory::inert_position(&rows, request.command())? {
            let Some(start) = super::loss_inventory::reconfirmation(tx, position)?
                .filter(|&start| continuous(start, now))
            else {
                return Ok(None);
            };
            start
        } else {
            anchor.installation
        };
    let admission = LossAdmission {
        assigned,
        phase,
        subject,
        installation,
        sampled_at: now,
        cutoff_revision: revision,
        grant_cutoff: cutoff,
    };
    if !super::loss_inventory::drained(tx, &rows, gate, &admission, request.command())?
        || !super::loss_inventory::maintenance_drained(
            tx,
            &rows,
            gate,
            &admission,
            request.command(),
        )?
        || !gate.authorize_timed_loss(&admission, request.command(), &rows)
    {
        return Ok(None);
    }
    anchor.observed = now;
    anchor.admitted = preflight.then_some(identity);
    save_anchor(tx, Some(anchor))?;
    Ok(Some(TimedAdmission {
        installation: admission.installation,
        sampled_at: now,
        cutoff_revision: revision,
        grant_cutoff: cutoff,
    }))
}

pub(crate) fn entry_identity(id: LogId, bytes: &[u8]) -> EntryIdentity {
    EntryIdentity {
        position: LogPosition::from_log_id(&id),
        digest: Fingerprint::of(bytes),
    }
}

/// Run under the guarded SQLite writer for both rollback preflight and append.
/// The enclosing commit controls when the evidence and pin become visible.
pub(crate) fn admit(
    tx: &Connection,
    db: &Database,
    gate: &dyn ConsensusGate,
    previous: Option<LogId>,
    entries: &[Entry],
    vote: Option<Vote>,
) -> StorageResult<bool> {
    let mut classified = entries
        .iter()
        .enumerate()
        .filter_map(|(offset, entry)| {
            let (request, phase, subject) = classified(gate, entry)?;
            Some((offset, entry, request, phase, subject))
        })
        .peekable();
    if classified.peek().is_none() {
        return Ok(true);
    }
    if entries.iter().any(|entry| {
        matches!(
            entry.payload,
            Payload::Membership(_)
                | Payload::Control(..)
                | Payload::Normal(Prepared::MembershipIntent(_) | Prepared::MembershipAbort { .. })
        )
    }) {
        return Ok(false);
    }
    // The origin may require a local opt-in and a pinned roster. A follower
    // verifies a replicated loss against the applied membership instead.
    let preflight = vote.is_some();
    let vote = match vote {
        Some(vote) => vote,
        None => raft_state(tx, VOTE)?.ok_or(StoreError::Unavailable)?,
    };
    let marker = db.marker();
    let configuration = if vote.leader_id().node_id == marker.node_id {
        super::renewal::authority_configuration(tx, db)?
    } else {
        super::renewal::replicated_loss_configuration(tx, db)?
    };
    let Some(configuration) = configuration else {
        return Ok(false);
    };
    let rows = Rows::new(
        tx,
        #[cfg(test)]
        None,
    );
    for (offset, entry, request, phase, subject) in classified {
        let Command::V2(body) = request.command();
        if body.actor != Actor::Internal
            || !has_operation(request.command())
            || !loss_apply_eligible(tx, subject, request.authority)?
            || configuration.peers.contains_key(&subject.node_id)
            || configuration.revision != Some(request.authority.membership)
            || !configuration
                .voter_sets
                .iter()
                .all(|voters| voters.contains(&request.authority.leader.node_id))
            || configuration
                .peers
                .get(&request.authority.leader.node_id)
                .map(|peer| peer.identity)
                != Some(request.authority.leader)
            || request.authority.leader.installation_id != marker.installation_id
            || request.authority.leader.epoch != marker.epoch
            || request.authority.term != entry.log_id.committed_leader_id().term
            || request.authority.leader.node_id != entry.log_id.committed_leader_id().node_id
            || !vote.is_committed()
            || vote.leader_id().term < request.authority.term
            || (vote.leader_id().term == request.authority.term
                && vote.leader_id().node_id != request.authority.leader.node_id)
        {
            return Ok(false);
        }
        let Some(prior) = previous else {
            return Ok(false);
        };
        if offset != 0
            || crate::raft::last_applied(tx)? != Some(prior)
            || prior.index.checked_add(1) != Some(entry.log_id.index)
        {
            return Ok(false);
        }
        let Some(predecessor) = super::persistence::entry_identity_at(tx, prior)? else {
            return Ok(false);
        };
        if !gate.validate_loss_target(subject, request.command(), &rows) {
            return Ok(false);
        }
        if let LeaderCommandPhase::Confirmation { intent } = phase {
            if super::promises::holds_target(tx, subject)?
                || intent != predecessor.position
                || !super::confirmed(
                    tx,
                    entry.log_id,
                    marker,
                    intent,
                    request,
                    super::pending(tx)?.as_ref(),
                )?
            {
                return Ok(false);
            }
        }
        let assigned = AssignedConfiguration {
            installation_id: marker.installation_id,
            epoch: marker.epoch,
            entry: entry_identity(entry.log_id, &encode(entry)?),
            predecessor,
            configuration: configuration.clone(),
        };
        let timing = if vote.leader_id().node_id == marker.node_id {
            if phase == LeaderCommandPhase::Intent
                && !super::loss_retention::can_start(tx, entry.log_id.index)?
            {
                return Ok(false);
            }
            // An inherited entry on a successor is never a fresh local append.
            if request.authority.leader.node_id != marker.node_id
                || request.authority.term != vote.leader_id().term
            {
                return Ok(false);
            }
            let Some(timing) =
                timed_admission(tx, db, request, &assigned, phase, subject, preflight)?
            else {
                return Ok(false);
            };
            Some(encode(&timing)?)
        } else {
            None
        };
        if gate
            .authorize_loss_append(
                &assigned,
                phase,
                subject,
                request.command(),
                &mut GateState::new(tx),
            )
            .map_err(|_| StoreError::Unavailable)?
            != GateDecision::Allow
        {
            return Ok(false);
        }
        let position = sql_index(entry.log_id.index)?;
        let confirmation = matches!(phase, LeaderCommandPhase::Confirmation { .. });
        tx.execute(
            "INSERT INTO loss_positions (position, evidence, confirmation, timing) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(position) DO UPDATE SET evidence = excluded.evidence, confirmation = excluded.confirmation, timing = excluded.timing, commit_evidence = NULL",
            params![position, encode(&assigned)?, confirmation, timing],
        ).map_err(sql_error)?;
        if confirmation {
            pin_confirmation(tx, marker.node_id, HistoricalLossPin { subject, assigned })?;
        }
    }
    Ok(true)
}

pub(super) fn pin_confirmation(
    tx: &Connection,
    local: Uuid,
    pin: HistoricalLossPin,
) -> StorageResult<()> {
    if pin
        .assigned
        .configuration
        .voter_sets
        .iter()
        .any(|voters| voters.contains(&local))
    {
        let position = sql_index(pin.assigned.entry.position.index)?;
        let digest = pin.assigned.entry.digest.bytes();
        tx.execute(
            "INSERT INTO loss_pins VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
            params![position, digest.as_slice(), encode(&pin)?],
        )
        .map_err(sql_error)?;
    }
    Ok(())
}

pub(crate) fn truncate_evidence(tx: &Connection, keep: Option<u64>) -> StorageResult<()> {
    match keep {
        Some(keep) => tx.execute(
            "DELETE FROM loss_positions WHERE position > ?1",
            [sql_index(keep)?],
        ),
        None => tx.execute("DELETE FROM loss_positions", []),
    }
    .map_err(sql_error)?;
    Ok(())
}

pub(crate) fn discard_evidence(tx: &Connection, through: u64) -> StorageResult<()> {
    tx.execute(
        "DELETE FROM loss_positions WHERE position <= ?1",
        [sql_index(through)?],
    )
    .map_err(sql_error)?;
    Ok(())
}

pub(crate) fn pins_in(tx: &Connection, first: u64, last: u64) -> StorageResult<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM loss_pins WHERE position BETWEEN ?1 AND ?2)",
        [sql_index(first)?, sql_index(last)?],
        |row| row.get(0),
    )
    .map_err(sql_error)
}

pub(super) fn pins_target(tx: &Connection, target: LossSubject) -> StorageResult<bool> {
    let mut statement = tx
        .prepare("SELECT evidence FROM loss_pins")
        .map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let pin: HistoricalLossPin = decode(&row.get::<_, Vec<u8>>(0).map_err(sql_error)?)?;
        if pin.subject == target {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Only contiguous committed local apply resolves a slot, including conflicts.
pub(crate) fn resolve(tx: &Connection, position: u64) -> StorageResult<()> {
    tx.execute(
        "DELETE FROM loss_pins WHERE position = ?1",
        [sql_index(position)?],
    )
    .map_err(sql_error)?;
    Ok(())
}

pub(crate) fn recover_committed(tx: &Connection) -> StorageResult<Option<LogId>> {
    raft_state(tx, COMMITTED)
}

pub(crate) fn commit_pending(tx: &Connection) -> StorageResult<bool> {
    let floor = recover_committed(tx)?
        .max(crate::raft::last_applied(tx)?)
        .map_or(Ok(-1), |id| sql_index(id.index))?;
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM loss_positions WHERE confirmation AND position > ?1)",
        [floor],
        |row| row.get(0),
    )
    .map_err(sql_error)
}

pub(crate) fn startup(tx: &Connection, db: &Database) -> StorageResult<()> {
    if anchor(tx)?.is_some() {
        save_anchor(tx, None)?;
    }
    db.set_loss_commit_pending(commit_pending(tx)?);
    db.set_loss_prefix_held(super::loss_retention::blocks_compaction(tx, u64::MAX)?);
    Ok(())
}

/// OpenRaft counts durable, per-voter matches in its active leadership
/// session before invoking this callback. Persist its exact frontier before
/// apply so a restart can recover the same committed range.
pub(crate) fn committed(
    tx: &Connection,
    db: &Database,
    upto: LogId,
) -> StorageResult<(bool, bool)> {
    let floor = recover_committed(tx)?
        .max(crate::raft::last_applied(tx)?)
        .map_or(Ok(-1), |id| sql_index(id.index))?;
    let mut statement = tx.prepare(
        "SELECT evidence FROM loss_positions WHERE confirmation AND position > ?1 AND position <= ?2 ORDER BY position",
    ).map_err(sql_error)?;
    let rows = statement
        .query_map(params![floor, sql_index(upto.index)?], |row| {
            row.get::<_, Vec<u8>>(0)
        })
        .map_err(sql_error)?;
    let through = LogPosition::from_log_id(&upto);
    let vote: Option<Vote> = raft_state(tx, VOTE)?;
    let local = db.marker();
    let local_frontier = vote.is_some_and(|vote| {
        vote.is_committed()
            && vote.leader_id().term == through.term
            && vote.leader_id().node_id == through.leader
            && through.leader == local.node_id
    });
    let mut covered = false;
    for row in rows {
        let assigned: AssignedConfiguration = decode(&row.map_err(sql_error)?)?;
        let index = assigned.entry.position.index;
        let entry = super::persistence::log_bytes(tx, index)?.ok_or(StoreError::Corrupt)?;
        let log_id = decode::<Entry>(&entry)?.log_id;
        if assigned.entry != entry_identity(log_id, &entry) {
            return Err(StoreError::Corrupt);
        }
        let confirmation = assigned.entry;
        if local_frontier {
            let issuer = assigned
                .configuration
                .peers
                .get(&local.node_id)
                .ok_or(StoreError::Corrupt)?
                .identity;
            let evidence = LossCommitEvidence {
                confirmation,
                issuer,
                committing_term: through.term,
                membership: assigned.configuration.revision.ok_or(StoreError::Corrupt)?,
                committed_through: through,
            };
            tx.execute(
                "UPDATE loss_positions SET commit_evidence = ?1 WHERE position = ?2",
                params![encode(&evidence)?, sql_index(confirmation.position.index)?],
            )
            .map_err(sql_error)?;
        }
        covered = true;
    }
    if covered {
        save_raft_state(tx, COMMITTED, &upto)?;
    }
    Ok((commit_pending(tx)?, covered))
}

pub(crate) fn loss_apply_eligible(
    tx: &Connection,
    subject: LossSubject,
    authority: LeaderCommandAuthority,
) -> StorageResult<bool> {
    let membership: Membership = raft_state(tx, MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;
    let control = super::control::control_state(tx)?;
    // The committed joint entry records whether this is a lease-aware
    // transition. The loss is tied to that exact prefix and its Raft quorum.
    let eligible = match membership.get_joint_config().as_slice() {
        [_] => control.pending.is_none() || super::control::trusted(&membership),
        [old, new] => {
            control.seal_required
                && old.contains(&authority.leader.node_id)
                && new.contains(&authority.leader.node_id)
        }
        _ => false,
    };
    Ok(eligible && subject_is_host(&membership, subject))
}

pub(crate) fn apply_eligible(tx: &Connection, subject: LossSubject) -> StorageResult<bool> {
    let membership: Membership = raft_state(tx, MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;
    Ok(subject_is_host(&membership, subject)
        && membership.get_joint_config().len() == 1
        && super::control::control_state(tx)?.pending.is_none())
}

fn subject_is_host(membership: &Membership, subject: LossSubject) -> bool {
    !subject.node_id.is_nil()
        && subject.incarnation != 0
        && membership.get_node(&subject.node_id).is_none()
}

impl SqliteStore {
    /// Recover local append evidence by exact identity. Overwritten, compacted
    /// and snapshot-only positions return None. This read confers no authority.
    pub async fn assigned_configuration(
        &self,
        entry: EntryIdentity,
    ) -> StorageResult<Option<AssignedConfiguration>> {
        self.database
            .run(move |handle| {
                let bytes: Option<Vec<u8>> = handle
                    .connection
                    .query_row(
                        "SELECT evidence FROM loss_positions WHERE position = ?1",
                        [sql_index(entry.position.index)?],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sql_error)?;
                let evidence = bytes
                    .as_deref()
                    .map(decode::<AssignedConfiguration>)
                    .transpose()?;
                Ok(evidence.filter(|evidence| evidence.entry == entry))
            })
            .await
    }

    /// Read this replica's unresolved historical loss pins at an index.
    /// A suffix overwrite can leave more than one historical entry here.
    pub async fn historical_loss_pins(&self, index: u64) -> StorageResult<Vec<HistoricalLossPin>> {
        self.database
            .run(move |handle| {
                let mut query = handle
                    .connection
                    .prepare("SELECT evidence FROM loss_pins WHERE position = ?1 ORDER BY digest")
                    .map_err(sql_error)?;
                let rows = query
                    .query_map([sql_index(index)?], |row| row.get::<_, Vec<u8>>(0))
                    .map_err(sql_error)?;
                rows.map(|row| decode(&row.map_err(sql_error)?)).collect()
            })
            .await
    }

    /// Oldest unresolved local slot. An incoming snapshot at or beyond this
    /// position cannot install without a per-slot resolution proof.
    pub async fn oldest_historical_loss_pin(&self) -> StorageResult<Option<u64>> {
        self.database
            .run(|handle| {
                let position: Option<i64> = handle
                    .connection
                    .query_row("SELECT min(position) FROM loss_pins", [], |row| row.get(0))
                    .map_err(sql_error)?;
                position
                    .map(|index| u64::try_from(index).map_err(|_| StoreError::Corrupt))
                    .transpose()
            })
            .await
    }

    /// Summarize this replica's unresolved historical loss pins for local
    /// diagnostics. One statement reads the durable table on the writer, so
    /// the count and the listed slots agree. It needs no quorum, applied view
    /// or leader, and confers no authority.
    pub async fn loss_pin_summary(&self) -> StorageResult<LossPinSummary> {
        self.database
            .run(|handle| {
                let mut query = handle
                    .connection
                    .prepare(
                        "SELECT position, evidence, count(*) OVER () FROM loss_pins \
                         ORDER BY position, digest LIMIT ?1",
                    )
                    .map_err(sql_error)?;
                let limit =
                    i64::try_from(LOSS_PIN_SUMMARY_LIMIT).map_err(|_| StoreError::Corrupt)?;
                let rows = query
                    .query_map([limit], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Vec<u8>>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })
                    .map_err(sql_error)?;
                let mut summary = LossPinSummary::default();
                for row in rows {
                    let (position, evidence, count) = row.map_err(sql_error)?;
                    let index = u64::try_from(position).map_err(|_| StoreError::Corrupt)?;
                    let pin: HistoricalLossPin = decode(&evidence)?;
                    if pin.assigned.entry.position.index != index {
                        return Err(StoreError::Corrupt);
                    }
                    summary.count = u64::try_from(count).map_err(|_| StoreError::Corrupt)?;
                    summary.oldest.push(LossPinSlot {
                        index,
                        subject: pin.subject,
                    });
                }
                Ok(summary)
            })
            .await
    }

    /// Exact local leader attribution while the confirmation remains in the log.
    pub async fn loss_commit_evidence(
        &self,
        entry: EntryIdentity,
    ) -> StorageResult<Option<LossCommitEvidence>> {
        self.database
            .run(move |handle| {
                let bytes: Option<Vec<u8>> = handle
                    .connection
                    .query_row(
                        "SELECT commit_evidence FROM loss_positions WHERE position = ?1",
                        [sql_index(entry.position.index)?],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )
                    .optional()
                    .map_err(sql_error)?
                    .flatten();
                let evidence = bytes
                    .as_deref()
                    .map(decode::<LossCommitEvidence>)
                    .transpose()?;
                Ok(evidence.filter(|proof| proof.confirmation == entry))
            })
            .await
    }

    /// Reconcile an ambiguous receipt against a linearizable domain view.
    /// The domain supplies durable identity and changed-payload validation.
    pub async fn lookup_loss_outcome(&self, command: Command) -> StorageResult<Option<Outcome>> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        let gate = lane.options.gate.clone();
        let Command::V2(body) = &command;
        if self.database.gate().is_none()
            || body.actor != Actor::Internal
            || !has_operation(&command)
            || !super::bounded_command(&command)
            || gate.loss_subject(&command).is_none()
        {
            return Err(StoreError::Unavailable);
        }
        self.barrier().await?;
        self.database
            .snapshot(move |rows| gate.lookup_loss_outcome(&command, rows))
            .await
    }
}
