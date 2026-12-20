use super::{
    control::{control_state, trust_configuration},
    transport::deadline,
    Configuration, LeaderCommand, LeaderCommandAuthority, LeaderCommandReceipt, LogPosition,
    PeerIdentity, Replication, Revision,
};
use crate::{
    database::{decode, encode, raft_state, save_raft_state, sql_error, sql_index},
    raft::{Entry, LogId, Membership, Payload, Prepared, Types, Vote, MEMBERSHIP, VOTE},
    records::Rows,
    Database, SqliteStore,
};
use canaveral_domain::{
    persistence::RenewalRosterEvidence, Actor, Applied, Command, ErrorCode, Fingerprint,
    LeaseAdmission, LeasePosition, Outcome, Query, QueryKind, StorageResult, StoreError, View,
};
use futures_util::{stream::FuturesUnordered, StreamExt};
use openraft::{
    async_runtime::watch::WatchReceiver,
    errors::{LinearizableReadError, RaftError},
    type_config::TypeConfigExt,
    vote::RaftLeaderId,
    RaftMetrics, RaftState, ReadPolicy,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

const STATE: &str = "renewal";
const HISTORY: &str = "renewal_history";
const RETAINED_CONFIRMATIONS: usize = 64;
const MAX_CONFIRMATION_BYTES: usize = 16 * 1024;
/// Full, exact receipts retained for at most this many active executions.
pub const MAX_ACTIVE_RENEWAL_CONFIRMATIONS: usize = 512;

/// A local suspend-counting clock sample. Replace the origin after reboot or
/// whenever continuity of the elapsed clock cannot be established.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RenewalInstant {
    pub origin: Uuid,
    pub elapsed_nanos: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RenewalCutoff {
    pub through: LogPosition,
    pub at: RenewalInstant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenewalRosterPin {
    pub revision: Revision,
    pub membership_changed: bool,
}

/// The exact confirmation and the current-term quorum frontier that covers it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RenewalCommitEvidence {
    pub issuer: PeerIdentity,
    pub committing_term: u64,
    pub membership: Revision,
    pub confirmation: LogPosition,
    pub committed_through: LogPosition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenewalError {
    Unavailable,
    SigningLaneTimeout,
    MajorityContactStale,
    RenewalMembershipChanged,
    ClockUnavailable,
    ConfirmationUnavailable,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
struct Roster {
    raft: Membership,
    control: Configuration,
}

#[derive(Clone, Serialize, Deserialize)]
struct Grant {
    authority: LeaderCommandAuthority,
    intent: LogPosition,
    confirmation: LogPosition,
    command: Command,
    outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    roster: Option<RenewalRosterEvidence>,
}

impl Grant {
    fn receipt(&self) -> LeaderCommandReceipt {
        LeaderCommandReceipt {
            authority: self.authority,
            intent: self.intent,
            applied: self.confirmation,
            outcome: self.outcome.clone(),
        }
    }

    fn bounded(&self) -> bool {
        super::wire::encode(self, MAX_CONFIRMATION_BYTES).is_ok()
    }

    fn exact_roster(&self) -> bool {
        self.roster.is_none_or(|roster| {
            roster.position == lease_position(self.authority.membership)
                && command_roster(&self.command) == Some(roster)
        })
    }
}

/// Replicated confirmation history. Local clock samples and local quorum
/// attribution stay outside snapshots.
#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct History {
    recent: VecDeque<Grant>,
    active: BTreeMap<Uuid, Grant>,
}

impl History {
    /// `epochs` says which epoch wrote each position. A grant replayed from
    /// an earlier epoch stays valid only as its own leader wrote it there.
    pub(crate) fn valid(
        &self,
        marker: crate::StoreMarker,
        epochs: super::control::Epochs<'_>,
        through: LogId,
    ) -> bool {
        if epochs.current() != marker.epoch
            || self.recent.len() > RETAINED_CONFIRMATIONS
            || self.active.len() > MAX_ACTIVE_RENEWAL_CONFIRMATIONS
            || self.active.keys().any(Uuid::is_nil)
        {
            return false;
        }
        let mut previous = None;
        if !self.recent.iter().enumerate().all(|(offset, grant)| {
            previous
                .replace(grant.confirmation.index)
                .is_none_or(|index| index < grant.confirmation.index)
                && !self.recent.iter().take(offset).any(|prior| {
                    prior.authority.term == grant.authority.term
                        && prior.authority.leader == grant.authority.leader
                        && prior.command == grant.command
                })
        }) {
            return false;
        }
        let through = LogPosition::from_log_id(&through);
        let mut positions = BTreeSet::new();
        self.recent.iter().chain(self.active.values()).all(|grant| {
            let Command::V2(body) = &grant.command;
            let position = grant.confirmation;
            positions.insert(position.index)
                && position.index <= through.index
                && (position.term, position.leader) <= (through.term, through.leader)
                && (position.index < through.index || position == through)
                && grant.intent.index < position.index
                && grant.authority.membership.index < grant.intent.index
                && position.leader == grant.authority.leader.node_id
                && grant.intent.leader == position.leader
                && position.term == grant.authority.term
                && grant.intent.term == position.term
                && grant.authority.leader.installation_id == marker.installation_id
                && grant.authority.leader.epoch <= marker.epoch
                && epochs.wrote(grant.authority.leader.epoch, position)
                && epochs.wrote(grant.authority.leader.epoch, grant.intent)
                && epochs.at(grant.authority.membership.index) == grant.authority.leader.epoch
                && grant.authority.leader.valid()
                // A leader renews only executions of its own epoch, so an
                // inherited grant keeps naming the epoch that wrote it.
                && protected_renewal(&grant.command).is_none_or(|(renewal, _)| {
                    renewal.execution.epoch == grant.authority.leader.epoch
                })
                && body.actor == Actor::Internal
                && !matches!(grant.outcome, Outcome::V1(Applied::Rejected(_)))
                && grant.bounded()
                && grant.exact_roster()
        })
    }

    fn positions(&self) -> BTreeMap<u64, LogPosition> {
        self.recent
            .iter()
            .chain(self.active.values())
            .map(|grant| (grant.confirmation.index, grant.confirmation))
            .collect()
    }
}

#[test]
fn snapshot_renewal_history_checks_epoch_and_full_leadership() {
    let node_id = Uuid::from_u128(2);
    let installation_id = Uuid::from_u128(3);
    let marker = crate::StoreMarker {
        installation_id,
        node_id,
        epoch: canaveral_domain::INITIAL_EPOCH,
    };
    let position = |index| LogPosition {
        term: 7,
        leader: node_id,
        index,
    };
    let log = |leader, index| {
        LogId::new(
            crate::raft::Vote::new_committed(7, leader)
                .leader_id()
                .to_committed(),
            index,
        )
    };
    let history = History {
        recent: VecDeque::from([Grant {
            authority: LeaderCommandAuthority {
                leader: PeerIdentity {
                    installation_id,
                    node_id,
                    epoch: marker.epoch,
                    incarnation: 1,
                },
                term: 7,
                membership: Revision {
                    term: 7,
                    leader: node_id,
                    index: 1,
                },
            },
            intent: position(2),
            confirmation: position(3),
            command: crate::tests::initialise(crate::Identity {
                installation_id,
                node_id,
            }),
            outcome: Outcome::V1(Applied::Recorded { version: 3 }),
            roster: None,
        }]),
        ..History::default()
    };
    let none = super::ControlState::default();
    assert!(history.valid(marker, none.epochs(), log(node_id, 3)));
    assert!(!history.valid(marker, none.epochs(), log(Uuid::from_u128(1), 4)));
    assert!(!history.valid(marker, none.epochs(), log(Uuid::from_u128(4), 3)));
    let next = crate::StoreMarker { epoch: 2, ..marker };
    assert!(!history.valid(next, none.epochs(), log(node_id, 3)));
    // After a recovery base the old grant stays valid only before it, in
    // a lower term, and never retagged as a grant of the new epoch.
    let based = |index, term| {
        let mut state = super::ControlState::default();
        state.recovery_bases = vec![LogPosition {
            term,
            leader: Uuid::from_u128(9),
            index,
        }];
        state
    };
    assert!(history.valid(next, based(4, 8).epochs(), log(Uuid::from_u128(9), 4)));
    assert!(!history.valid(next, based(3, 8).epochs(), log(Uuid::from_u128(9), 4)));
    assert!(!history.valid(next, based(4, 7).epochs(), log(Uuid::from_u128(9), 4)));
    let mut retagged = history.clone();
    retagged.recent[0].authority.leader.epoch = 2;
    assert!(!retagged.valid(next, based(4, 8).epochs(), log(Uuid::from_u128(9), 4)));
    assert!(!retagged.valid(next, none.epochs(), log(node_id, 3)));
}

#[tokio::test]
async fn snapshot_retains_identical_renewals_from_two_same_term_leaders() {
    use openraft::storage::{IOFlushed, RaftLogStorage, RaftStateMachine};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let (store, sequence) = crate::tests::protected_store(&path).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    let db = Database::open(path, crate::OpenMode::Existing(marker.into()), false).unwrap();
    let (last, membership) = db
        .run(|handle| {
            let last = crate::raft::last_applied(&handle.connection)?.unwrap();
            let membership: Membership = raft_state(&handle.connection, MEMBERSHIP)?.unwrap();
            Ok((
                last.index,
                Revision::from_log_id(*membership.log_id().as_ref().unwrap()),
            ))
        })
        .await
        .unwrap();
    let Command::V2(mut retry) = sequence.renew(10, Uuid::from_u128(12));
    retry.mutation = canaveral_domain::Mutation::RenewProtectedExecution {
        renewal: sequence.renewal,
        committing_term: 7,
    };
    let command = Command::V2(retry);
    let grant = |node_id, index| Grant {
        authority: LeaderCommandAuthority {
            leader: PeerIdentity {
                node_id,
                installation_id: marker.installation_id,
                epoch: marker.epoch,
                incarnation: 1,
            },
            term: 7,
            membership,
        },
        intent: LogPosition {
            term: 7,
            leader: node_id,
            index,
        },
        confirmation: LogPosition {
            term: 7,
            leader: node_id,
            index: index + 1,
        },
        command: command.clone(),
        outcome: Applied::Empty.into(),
        roster: None,
    };
    let first = grant(Uuid::from_u128(1), last + 1);
    let second = grant(Uuid::from_u128(2), last + 3);
    let authorities = [first.authority, second.authority];
    // At the snapshot boundary, both receipts have already been applied.
    // Represent the covered log positions and run the real snapshot writer and installer.
    let entries: Vec<_> = [&first, &second]
        .into_iter()
        .flat_map(|grant| {
            let leader = Vote::new_committed(7, grant.authority.leader.node_id)
                .leader_id()
                .to_committed();
            [grant.intent, grant.confirmation].map(|at| Entry {
                log_id: LogId::new(leader, at.index),
                payload: Payload::Blank,
            })
        })
        .collect();
    let mut backend = crate::raft::Backend(db.clone());
    let (flushed, received) = Types::oneshot();
    backend
        .append(entries.clone(), IOFlushed::signal(flushed))
        .await
        .unwrap();
    received.await.unwrap().unwrap();
    backend
        .apply(futures_util::stream::iter(
            entries.into_iter().map(|entry| Ok((entry, None))),
        ))
        .await
        .unwrap();
    db.run(move |handle| {
        save_raft_state(
            &handle.connection,
            HISTORY,
            &VecDeque::from([first, second]),
        )
    })
    .await
    .unwrap();
    let snapshot = crate::snapshot::build(&db).await.unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    let target = Database::open(
        target_dir.path().join("store.db"),
        crate::OpenMode::EmptyMember(crate::StoreMarker {
            node_id: Uuid::new_v4(),
            ..marker
        }),
        false,
    )
    .unwrap();
    crate::snapshot::install(&target, snapshot.meta, snapshot.snapshot)
        .await
        .unwrap();
    for authority in authorities {
        let restored = retained_confirmation(&target, authority, command.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.authority, authority);
    }
    target.close().await.unwrap();
    db.close().await.unwrap();
}

pub(crate) fn history(tx: &Connection) -> StorageResult<History> {
    let mut statement = tx
        .prepare("SELECT execution_id, grant FROM renewal_confirmations")
        .map_err(sql_error)?;
    let records = statement
        .query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .map_err(sql_error)?;
    let active = records
        .map(|record| {
            let (key, grant) = record.map_err(sql_error)?;
            Ok((
                Uuid::from_slice(&key).map_err(|_| StoreError::Corrupt)?,
                decode(&grant)?,
            ))
        })
        .collect::<StorageResult<_>>()?;
    Ok(History {
        recent: recent(tx)?,
        active,
    })
}

fn recent(tx: &Connection) -> StorageResult<VecDeque<Grant>> {
    Ok(raft_state(tx, HISTORY)?.unwrap_or_default())
}

fn active_grant(tx: &Connection, key: Uuid) -> StorageResult<Option<Grant>> {
    let bytes: Option<Vec<u8>> = tx
        .query_row(
            "SELECT grant FROM renewal_confirmations WHERE execution_id = ?1",
            [key.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    bytes.as_deref().map(decode).transpose()
}

/// The applied grant for this generation, including on followers that
/// have no local quorum attribution for it.
pub(super) fn protected_grant(
    tx: &Connection,
    id: Uuid,
) -> StorageResult<Option<(LogPosition, canaveral_domain::LeaseRenewal, u64)>> {
    let Some(grant) = active_grant(tx, id)? else {
        return Ok(None);
    };
    let Command::V2(body) = grant.command;
    let canaveral_domain::Mutation::RenewProtectedExecution {
        renewal,
        committing_term,
    } = body.mutation
    else {
        return Err(StoreError::Corrupt);
    };
    Ok(Some((grant.confirmation, renewal, committing_term)))
}

fn confirmation_at(tx: &Connection, position: LogPosition) -> StorageResult<Option<Grant>> {
    let bytes: Option<Vec<u8>> = tx
        .query_row(
            "SELECT grant FROM renewal_confirmations WHERE position = ?1",
            [sql_index(position.index)?],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    if let Some(grant) = bytes.as_deref().map(decode::<Grant>).transpose()? {
        return Ok((grant.confirmation == position).then_some(grant));
    }
    Ok(recent(tx)?
        .into_iter()
        .find(|grant| grant.confirmation == position))
}

fn find_grant(
    tx: &Connection,
    key: Option<Uuid>,
    matches: impl Fn(&Grant) -> bool,
) -> StorageResult<Option<Grant>> {
    if let Some(key) = key {
        return Ok(active_grant(tx, key)?.filter(matches));
    }
    Ok(recent(tx)?.into_iter().find(matches))
}

pub(crate) fn retention_refusal(
    tx: &Connection,
    key: Option<Uuid>,
) -> StorageResult<Option<ErrorCode>> {
    let Some(key) = key else {
        return Ok(None);
    };
    if key.is_nil() {
        return Ok(Some(ErrorCode::InvalidRequest));
    }
    let at_capacity = tx.query_row(
        "SELECT count(*) >= ?1 AND NOT EXISTS (SELECT 1 FROM renewal_confirmations WHERE execution_id = ?2) FROM renewal_confirmations",
        params![MAX_ACTIVE_RENEWAL_CONFIRMATIONS as i64, key.as_bytes().as_slice()],
        |row| row.get::<_, bool>(0),
    ).map_err(sql_error)?;
    Ok(at_capacity.then_some(ErrorCode::ReceiptQuotaExceeded))
}

#[test]
fn active_renewal_retention_refuses_new_keys_at_bound() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!("../schema_leader_command.sql"))
        .unwrap();
    let tx = db.transaction().unwrap();
    for number in 1..=MAX_ACTIVE_RENEWAL_CONFIRMATIONS {
        tx.execute(
            "INSERT INTO renewal_confirmations VALUES (?1, ?2, x'00')",
            params![
                Uuid::from_u128(number as u128).as_bytes().as_slice(),
                number as i64
            ],
        )
        .unwrap();
    }
    assert_eq!(
        retention_refusal(&tx, Some(Uuid::from_u128(1))).unwrap(),
        None
    );
    assert_eq!(
        retention_refusal(
            &tx,
            Some(Uuid::from_u128(
                MAX_ACTIVE_RENEWAL_CONFIRMATIONS as u128 + 1
            ))
        )
        .unwrap(),
        Some(ErrorCode::ReceiptQuotaExceeded)
    );
}

fn save_active(tx: &Connection, key: Uuid, grant: &Grant) -> StorageResult<()> {
    tx.execute(
        "INSERT INTO renewal_confirmations VALUES (?1, ?2, ?3) ON CONFLICT(execution_id) DO UPDATE SET position = excluded.position, grant = excluded.grant",
        params![key.as_bytes().as_slice(), sql_index(grant.confirmation.index)?, encode(grant)?],
    ).map_err(sql_error)?;
    Ok(())
}

/// A node fence may retire several executions. Read and persist the
/// shared quorum evidence at most once for this command.
pub(crate) fn retire(tx: &Connection, keys: impl Iterator<Item = Uuid>) -> StorageResult<()> {
    let mut positions = Vec::new();
    for key in keys {
        if let Some(grant) = active_grant(tx, key)? {
            tx.execute(
                "DELETE FROM renewal_confirmations WHERE execution_id = ?1",
                [key.as_bytes().as_slice()],
            )
            .map_err(sql_error)?;
            positions.push(grant.confirmation);
        }
    }
    discard_confirmations(tx, &positions)
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    pinned: Option<Roster>,
    installed: Option<Roster>,
    membership_changed: bool,
    floor: Option<LogPosition>,
    cutoff: Option<RenewalInstant>,
    // When apply has no clock, the previous reading still fences recovery.
    // It is not a usable cutoff for the new floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_watermark: Option<RenewalInstant>,
    cutoff_revision: u64,
    candidates: BTreeMap<u64, LeaderCommandAuthority>,
    evidence: BTreeMap<u64, RenewalCommitEvidence>,
    recover_committed: Option<LogId>,
}

fn read(tx: &Connection) -> StorageResult<State> {
    Ok(raft_state(tx, STATE)?.unwrap_or_default())
}

fn roster(tx: &Connection, db: &Database, raft: Membership) -> StorageResult<Roster> {
    // All peer incarnations come from membership. The local marker supplies
    // the installation and epoch for the roster projection.
    let local = PeerIdentity::from_marker(db.marker(), 1);
    let control = trust_configuration(local, &raft, &control_state(tx)?);
    Ok(Roster { raft, control })
}

fn applied_roster(tx: &Connection, db: &Database) -> StorageResult<Option<Roster>> {
    raft_state(tx, MEMBERSHIP)?
        .map(|raft| roster(tx, db, raft))
        .transpose()
}

fn lease_position(revision: Revision) -> LeasePosition {
    LeasePosition {
        index: revision.index,
        term: revision.term,
        leader: revision.leader,
    }
}

fn command_roster(Command::V2(body): &Command) -> Option<RenewalRosterEvidence> {
    let canaveral_domain::Mutation::RenewProtectedExecution { renewal, .. } = &body.mutation else {
        return None;
    };
    Some(RenewalRosterEvidence {
        position: renewal.roster,
        voter_keys_digest: renewal.voter_keys_digest,
    })
}

/// Compute the committed roster proof and whether legacy admission evidence
/// can still be used. Joint renewals and trusted rosters that have moved on
/// from the renewal's original roster cannot use that fallback.
pub(crate) fn renewal_apply_roster(
    tx: &Connection,
    db: &Database,
    request: &LeaderCommand,
) -> StorageResult<(Option<RenewalRosterEvidence>, bool)> {
    let Some(claimed) = command_roster(&request.command) else {
        return Ok((None, false));
    };
    let membership: Membership = raft_state(tx, MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;
    let required = membership.get_joint_config().len() == 2
        || (super::control::trusted(&membership)
            && claimed.position != lease_position(request.authority.membership));
    Ok((renewal_roster(tx, db, request)?, required))
}

pub(crate) fn renewal_roster(
    tx: &Connection,
    db: &Database,
    request: &LeaderCommand,
) -> StorageResult<Option<RenewalRosterEvidence>> {
    let Some(claimed) = command_roster(&request.command) else {
        return Ok(None);
    };
    let Some(applied) = applied_roster(tx, db)? else {
        return Ok(None);
    };
    if applied.control.revision != Some(request.authority.membership)
        || claimed.position != lease_position(request.authority.membership)
        || !super::raft_voter(request.authority.leader, &applied.raft)
        || !super::control::trusted(&applied.raft)
    {
        return Ok(None);
    }
    let sets = &applied.control.voter_sets;
    let mut bytes = if sets.len() == 1 {
        b"canaveral/renewal/voter-keys/v1\0".to_vec()
    } else {
        let mut bytes = b"canaveral/renewal/joint-voter-keys/v1\0".to_vec();
        for voters in sets {
            bytes.extend_from_slice(&(voters.len() as u64).to_be_bytes());
            for voter in voters {
                bytes.extend_from_slice(voter.as_bytes());
            }
        }
        bytes
    };
    for voter in sets.iter().flatten().copied().collect::<BTreeSet<_>>() {
        let Some(ca) = applied
            .raft
            .get_node(&voter)
            .and_then(|member| member.ca.as_ref())
        else {
            return Ok(None);
        };
        let der = ca.certificate_der();
        let Ok(([], certificate)) = x509_parser::parse_x509_certificate(&der) else {
            return Ok(None);
        };
        let key = certificate.public_key().subject_public_key.data.as_ref();
        if key.len() != 65 || key.first() != Some(&4) || !super::archive::can_sign_checkpoints(ca) {
            return Ok(None);
        }
        bytes.extend_from_slice(voter.as_bytes());
        bytes.extend_from_slice(&(key.len() as u64).to_be_bytes());
        bytes.extend_from_slice(key);
    }
    Ok((Fingerprint::of(&bytes).bytes() == claimed.voter_keys_digest).then_some(claimed))
}

// Sampling is synchronous even in the final Raft callback. Record any
// break before returning to an awaiter that may already be cancelled.
// The generation qualifies the local loss anchor and lets the promise
// journal notice breaks observed by any store consumer of this clock.
pub(crate) struct ClockHistory(std::sync::Mutex<ClockState>, Uuid);

impl Default for ClockHistory {
    fn default() -> Self {
        Self(std::sync::Mutex::default(), Uuid::new_v4())
    }
}

#[derive(Default)]
struct ClockState {
    last: Option<RenewalInstant>,
    generation: u64,
    anchor_generation: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Observation {
    pub(super) now: Option<RenewalInstant>,
    pub(super) generation: u64,
    pub(super) installed: bool,
    continuous: bool,
}

impl ClockHistory {
    #[cfg(test)]
    pub(super) fn sampling_locked(&self) -> bool {
        matches!(self.0.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClockState> {
        self.0.lock().unwrap_or_else(|poisoned| {
            let mut state = poisoned.into_inner();
            state.generation = u64::MAX;
            state
        })
    }

    pub(super) fn sample(&self, gate: &dyn super::ConsensusGate) -> Observation {
        self.lock().sample(gate)
    }

    // Include breaks seen by another clock consumer since the last durable
    // promise observation. A new session cannot account for earlier breaks.
    pub(super) fn promise_sample(
        &self,
        gate: &dyn super::ConsensusGate,
    ) -> (Option<RenewalInstant>, (Uuid, u64)) {
        let mut state = self.lock();
        let observation = state.sample(gate);
        let qualified = observation
            .now
            .filter(|now| Some(*now) == state.last && observation.generation != u64::MAX);
        (qualified, (self.1, observation.generation))
    }

    pub(super) fn begin_loss_barrier(&self, gate: &dyn super::ConsensusGate) -> Option<u64> {
        let mut state = self.lock();
        let sample = state.sample(gate);
        // A new origin can start a fresh interval. A lower reading in the
        // same origin must catch up before the quorum read starts.
        (sample.now.is_some() && sample.now == state.last && sample.generation != u64::MAX)
            .then_some(sample.generation)
    }

    pub(super) fn mark_installed(&self, generation: u64) {
        self.lock().anchor_generation = generation;
    }

    fn invalidate(&self) {
        let mut state = self.lock();
        state.generation = state.generation.saturating_add(1);
    }
}

impl ClockState {
    fn sample(&mut self, gate: &dyn super::ConsensusGate) -> Observation {
        // A missing boot ID cannot establish continuity, even on the first
        // read of a published store. Never stamp a cutoff on that clock.
        let now = gate.renewal_clock().filter(|now| !now.origin.is_nil());
        let valid = self.generation != u64::MAX
            && now.is_some_and(|sample| self.last.is_none_or(|last| continuous(last, sample)));
        if !valid {
            self.generation = self.generation.saturating_add(1);
        }
        // Keep the high-water mark through missing and regressed samples.
        // Catching up in the same origin cannot count as elapsed time.
        if let Some(sample) = now.filter(|sample| {
            self.last.is_none_or(|last| {
                last.origin != sample.origin || last.elapsed_nanos <= sample.elapsed_nanos
            })
        }) {
            self.last = Some(sample);
        }
        Observation {
            now,
            generation: self.generation,
            installed: self.generation == self.anchor_generation && self.generation != u64::MAX,
            continuous: valid,
        }
    }
}

fn clock(db: &Database) -> Option<RenewalInstant> {
    db.renewal_clock().sample(db.gate()?.1.as_ref()).now
}

fn continuous(cutoff: RenewalInstant, now: RenewalInstant) -> bool {
    cutoff.origin == now.origin && cutoff.elapsed_nanos <= now.elapsed_nanos
}

enum SigningClock {
    Advanced(u64),
    Stationary,
    Discontinuous,
}

fn signing_clock(
    before: Option<RenewalInstant>,
    cutoff: RenewalInstant,
    after: Option<RenewalInstant>,
) -> SigningClock {
    let (Some(before), Some(after)) = (before, after) else {
        return SigningClock::Discontinuous;
    };
    if !continuous(before, after) || !continuous(cutoff, after) {
        SigningClock::Discontinuous
    } else if after.elapsed_nanos == before.elapsed_nanos
        || after.elapsed_nanos == cutoff.elapsed_nanos
    {
        SigningClock::Stationary
    } else {
        SigningClock::Advanced(after.elapsed_nanos - before.elapsed_nanos)
    }
}

fn recover(state: &mut State, now: Option<RenewalInstant>) -> bool {
    let Some(now) = now else { return false };
    if state
        .pending_watermark
        .is_some_and(|last| last.origin == now.origin && last.elapsed_nanos > now.elapsed_nanos)
    {
        return false;
    }
    // Keep the durable sample across a clock failure and same-boot restart.
    // A lower sample in that origin does not start a new wait.
    if let Some(cutoff) = state.cutoff.filter(|cutoff| cutoff.origin == now.origin) {
        return continuous(cutoff, now);
    }
    if state.floor.is_some() {
        set_cutoff(state, Some(now));
    }
    true
}

fn stamp(state: &mut State, now: Option<RenewalInstant>) {
    // If a later floor arrives while this clock is behind its last cutoff,
    // the full wait starts no earlier than when the clock catches up.
    let at = now.map(|now| match state.cutoff.or(state.pending_watermark) {
        Some(previous)
            if previous.origin == now.origin && previous.elapsed_nanos > now.elapsed_nanos =>
        {
            previous
        }
        _ => now,
    });
    set_cutoff(state, at);
}

fn set_cutoff(state: &mut State, at: Option<RenewalInstant>) {
    state.pending_watermark = if at.is_none() {
        state.cutoff.or(state.pending_watermark)
    } else {
        None
    };
    state.cutoff = at;
    state.cutoff_revision = state.cutoff_revision.saturating_add(1);
}

pub(super) fn loss_cutoff(
    tx: &Connection,
    sample: Option<RenewalInstant>,
    rebase: bool,
) -> StorageResult<(u64, Option<RenewalCutoff>, bool)> {
    let mut state = read(tx)?;
    let before = state.cutoff_revision;
    if rebase {
        recover(&mut state, sample);
        if state.cutoff_revision != before {
            save_raft_state(tx, STATE, &state)?;
        }
    }
    let cutoff = state
        .floor
        .zip(state.cutoff)
        .map(|(through, at)| RenewalCutoff { through, at });
    Ok((state.cutoff_revision, cutoff, state.floor.is_some()))
}

/// Forget the copied cutoff and watermark of a published store. The floor
/// stays, so the first qualified sample of the starting clock stamps a fresh
/// cutoff and every wait measured from it runs in full. A new revision
/// invalidates any admission that read the copied cutoff.
fn forget_copied_clock(tx: &Connection) -> StorageResult<()> {
    let Some(mut state) = raft_state::<State>(tx, STATE)? else {
        return Ok(());
    };
    state.cutoff = None;
    state.pending_watermark = None;
    state.cutoff_revision = state.cutoff_revision.saturating_add(1);
    save_raft_state(tx, STATE, &state)
}

/// The origin-bound renewal state: floor, cutoff and watermark.
#[cfg(test)]
pub(crate) type OriginBoundCutoff = (
    Option<LogPosition>,
    Option<RenewalInstant>,
    Option<RenewalInstant>,
);

/// Test access to the origin-bound renewal state.
#[cfg(test)]
pub(crate) fn origin_bound_cutoff(tx: &Connection) -> StorageResult<OriginBoundCutoff> {
    let state = read(tx)?;
    Ok((state.floor, state.cutoff, state.pending_watermark))
}

/// Test fixture: a renewal floor stamped at `cutoff` on a survivor's clock,
/// with an optional same-origin watermark left by a clockless apply.
#[cfg(test)]
pub(crate) fn save_origin_bound_cutoff(
    tx: &Connection,
    floor: LogPosition,
    cutoff: Option<RenewalInstant>,
    watermark: Option<RenewalInstant>,
) -> StorageResult<()> {
    let mut state = read(tx)?;
    state.floor = Some(floor);
    state.cutoff = cutoff;
    state.pending_watermark = watermark;
    state.cutoff_revision = state.cutoff_revision.saturating_add(1);
    save_raft_state(tx, STATE, &state)
}

#[cfg(test)]
pub(crate) use super::promises::{
    origin_bound_journal, save_origin_bound_journal, OriginBoundJournal,
};

pub(crate) fn lease_aware(db: &Database) -> bool {
    db.gate()
        .is_some_and(|(_, gate)| gate.lease_aware_membership())
}

fn observe(db: &Database, state: &mut State, applied: Option<&Roster>) {
    if lease_aware(db) {
        return;
    }
    if let Some(pinned) = &state.pinned {
        state.membership_changed |= applied != Some(pinned)
            || state
                .installed
                .as_ref()
                .is_some_and(|image| image != pinned);
    }
}

pub(crate) async fn startup(db: &Database) -> StorageResult<()> {
    let database = db.clone();
    db.run(move |handle| {
        let tx = handle.connection.transaction().map_err(sql_error)?;
        // Gate 3: a publication's copied samples belong to another clock.
        if crate::recovery::forget_copied_clocks(&tx)? {
            forget_copied_clock(&tx)?;
            super::promises::forget_copied_clock(&tx)?;
        }
        super::loss_history::startup(&tx, &database)?;
        if let Some(mut state) = raft_state::<State>(&tx, STATE)? {
            if state.pinned.is_some() && database.gate().is_none() {
                return Err(canaveral_domain::StoreError::Unavailable);
            }
            observe(
                &database,
                &mut state,
                applied_roster(&tx, &database)?.as_ref(),
            );
            // Seed the same-origin watermark before taking the first sample.
            // Catching up after a restart cannot pay for a fresh loss wait.
            database.renewal_clock().lock().last = state.cutoff.or(state.pending_watermark);
            recover(&mut state, clock(&database));
            database.set_renewal_commit_pending(!state.candidates.is_empty());
            save_raft_state(&tx, STATE, &state)?;
        }
        tx.commit().map_err(sql_error)
    })
    .await
}

pub(super) fn authority_configuration(
    tx: &Connection,
    db: &Database,
) -> StorageResult<Option<Configuration>> {
    let state = read(tx)?;
    if lease_aware(db) && !state.membership_changed {
        return Ok(applied_roster(tx, db)?
            .filter(|r| super::control::trusted(&r.raft))
            .map(|r| r.control));
    }
    let Some(pinned) = state.pinned else {
        return Ok(None);
    };
    if state.membership_changed
        || applied_roster(tx, db)?.as_ref() != Some(&pinned)
        || state.installed.is_some_and(|image| image != pinned)
        || control_state(tx)?.pending.is_some()
    {
        return Ok(None);
    }
    Ok(Some(pinned.control))
}

pub(super) fn replicated_loss_configuration(
    tx: &Connection,
    db: &Database,
) -> StorageResult<Option<Configuration>> {
    Ok(applied_roster(tx, db)?.map(|roster| roster.control))
}

pub(super) fn roster_pinned(tx: &Connection) -> StorageResult<bool> {
    Ok(read(tx)?.pinned.is_some())
}

pub(super) async fn membership_fenced(db: &Database) -> std::io::Result<bool> {
    if lease_aware(db) {
        return Ok(false);
    }
    db.run(|handle| roster_pinned(&handle.connection))
        .await
        .map_err(crate::raft::io_error)
}

/// This also covers a suffix introduced outside the normal dispatch path.
/// Truncation does not clear a persisted refusal.
pub(crate) fn appended(tx: &Connection, db: &Database, entries: &[Entry]) -> StorageResult<bool> {
    let membership_changed = entries
        .iter()
        .any(|entry| matches!(entry.payload, Payload::Membership(_) | Payload::Control(..)));
    let candidates: Vec<_> = db
        .gate()
        .into_iter()
        .flat_map(|(local, gate)| {
            entries.iter().filter_map(|entry| {
                let Payload::Normal(Prepared::LeaderConfirmation { request, .. }) = &entry.payload
                else {
                    return None;
                };
                let at = LogPosition::from_log_id(&entry.log_id);
                (request.authority.leader == *local
                    && request.authority.term == at.term
                    && at.leader == local.node_id
                    && gate.is_renewal(&request.command))
                .then_some((at.index, request.authority))
            })
        })
        .collect();
    if candidates.is_empty() && !membership_changed {
        return Ok(false);
    }
    let mut state = read(tx)?;
    let fence = state.pinned.is_some()
        && membership_changed
        && !state.membership_changed
        && !lease_aware(db);
    if candidates.is_empty() && !fence {
        return Ok(false);
    }
    state.membership_changed |= fence;
    if let Some((_, authority)) = candidates.first() {
        state.candidates.retain(|_, candidate| {
            candidate.term == authority.term && candidate.leader == authority.leader
        });
    }
    let staged = !candidates.is_empty();
    state.candidates.extend(candidates);
    save_raft_state(tx, STATE, &state)?;
    Ok(staged)
}

pub(crate) fn truncate(tx: &Connection, keep: Option<u64>) -> StorageResult<()> {
    if let Some(mut state) = raft_state::<State>(tx, STATE)? {
        let before = state.candidates.len();
        state.candidates.retain(|index, _| Some(*index) <= keep);
        if state.candidates.len() != before {
            save_raft_state(tx, STATE, &state)?;
        }
    }
    Ok(())
}

pub(crate) fn recover_committed(tx: &Connection) -> StorageResult<Option<LogId>> {
    Ok(read(tx)?.recover_committed)
}

/// OpenRaft calls this with its committed apply frontier before submitting
/// apply. Attribute only an exact local confirmation covered by a frontier
/// of the same durable, committed self vote.
pub(crate) fn committed(tx: &Connection, upto: LogId) -> StorageResult<bool> {
    let mut state = read(tx)?;
    if state.candidates.is_empty() {
        return Ok(false);
    }
    let through = LogPosition::from_log_id(&upto);
    let vote: Option<Vote> = raft_state(tx, VOTE)?;
    let own_frontier = vote.is_some_and(|vote| {
        vote.is_committed()
            && vote.leader_id().term() == through.term
            && *vote.leader_id().node_id() == through.leader
    });
    state.candidates.retain(|index, authority| {
        if *index > through.index {
            return true;
        }
        if own_frontier
            && authority.term == through.term
            && authority.leader.node_id == through.leader
        {
            let confirmation = LogPosition {
                index: *index,
                ..through
            };
            state.evidence.insert(
                *index,
                RenewalCommitEvidence {
                    issuer: authority.leader,
                    committing_term: through.term,
                    membership: authority.membership,
                    confirmation,
                    committed_through: through,
                },
            );
            state.recover_committed = Some(upto);
        }
        false
    });
    save_raft_state(tx, STATE, &state)?;
    Ok(!state.candidates.is_empty())
}

#[test]
fn renewal_commit_evidence_refuses_another_leader_in_the_same_term() {
    let a = Uuid::from_u128(1);
    let b = Uuid::from_u128(2);
    let original_vote = Vote::new_committed(7, a);
    let authority = LeaderCommandAuthority {
        leader: PeerIdentity {
            installation_id: Uuid::from_u128(3),
            node_id: a,
            incarnation: 1,
            epoch: 1,
        },
        term: 7,
        membership: Revision::from_log_id(LogId::new(original_vote.leader_id().to_committed(), 1)),
    };

    for (leader, expect_evidence) in [(a, true), (b, false)] {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../schema_v1.sql")).unwrap();
        save_raft_state(&db, VOTE, &original_vote).unwrap();
        save_raft_state(
            &db,
            STATE,
            &State {
                candidates: BTreeMap::from([(2, authority)]),
                ..State::default()
            },
        )
        .unwrap();
        let vote = Vote::new_committed(7, leader);
        save_raft_state(&db, VOTE, &vote).unwrap();
        let frontier = LogId::new(vote.leader_id().to_committed(), 3);

        assert!(!committed(&db, frontier).unwrap());
        let state = read(&db).unwrap();
        assert!(state.candidates.is_empty());
        assert_eq!(state.recover_committed, expect_evidence.then_some(frontier));
        if expect_evidence {
            assert_eq!(state.evidence[&2].issuer, authority.leader);
            assert_eq!(
                state.evidence[&2].committed_through,
                LogPosition::from_log_id(&frontier)
            );
        } else {
            assert!(state.evidence.is_empty());
        }
    }
}

pub(crate) fn observe_applied(tx: &Connection, db: &Database) -> StorageResult<()> {
    if let Some(mut state) = raft_state::<State>(tx, STATE)? {
        let prior = state.membership_changed;
        observe(db, &mut state, applied_roster(tx, db)?.as_ref());
        if prior != state.membership_changed {
            save_raft_state(tx, STATE, &state)?;
        }
    }
    Ok(())
}

pub(crate) fn discard_evidence(tx: &Connection, position: LogPosition) -> StorageResult<()> {
    discard_confirmations(tx, &[position])
}

fn discard_confirmations(tx: &Connection, positions: &[LogPosition]) -> StorageResult<()> {
    if positions.is_empty() {
        return Ok(());
    }
    let mut state = read(tx)?;
    let previous = state.evidence.len();
    for &position in positions {
        if state
            .evidence
            .get(&position.index)
            .is_some_and(|proof| proof.confirmation == position)
        {
            state.evidence.remove(&position.index);
        }
    }
    if previous != state.evidence.len() {
        save_raft_state(tx, STATE, &state)?;
    }
    Ok(())
}

pub(crate) fn installed(
    tx: &Connection,
    db: &Database,
    through: LogId,
    membership: &Membership,
    history: &History,
) -> StorageResult<()> {
    let mut state = read(tx)?;
    let image = roster(tx, db, membership.clone())?;
    observe(db, &mut state, Some(&image));
    state.installed = Some(image);
    // A snapshot can cover grants this replica never applied. Charge the
    // receiver a full wait from installation using its own elapsed clock.
    super::loss_history::save_anchor(tx, None)?;
    state.floor = Some(LogPosition::from_log_id(&through));
    stamp(&mut state, clock(db));
    state.candidates.retain(|index, _| *index > through.index);
    let positions = history.positions();
    state.evidence.retain(|index, proof| {
        *index > through.index || positions.get(index) == Some(&proof.confirmation)
    });
    tx.execute("DELETE FROM renewal_confirmations", [])
        .map_err(sql_error)?;
    for (key, grant) in &history.active {
        if db
            .gate()
            .and_then(|(_, gate)| gate.renewal_execution_key(&grant.command))
            != Some(*key)
        {
            return Err(StoreError::Corrupt);
        }
        restore_check(tx, grant)?;
        save_active(tx, *key, grant)?;
    }
    save_raft_state(tx, HISTORY, &history.recent)?;
    save_raft_state(tx, STATE, &state)
}

/// The protected renewal a grant confirms and the term that committed it.
fn protected_renewal(command: &Command) -> Option<(&canaveral_domain::LeaseRenewal, u64)> {
    let Command::V2(body) = command;
    match &body.mutation {
        canaveral_domain::Mutation::RenewProtectedExecution {
            renewal,
            committing_term,
        } => Some((renewal, *committing_term)),
        _ => None,
    }
}

/// A keyed protected grant restores only when the inventory and ledger
/// already hold it. The snapshot's validation bound the grant's leader to
/// the epoch that wrote it; an inherited grant restores in that epoch.
fn restore_check(tx: &Connection, grant: &Grant) -> StorageResult<()> {
    let Some((renewal, committing_term)) = protected_renewal(&grant.command) else {
        return Ok(());
    };
    canaveral_domain::persistence::check_inventory_grant_in(
        &Rows::new(
            tx,
            #[cfg(test)]
            None,
        ),
        renewal,
        committing_term,
        grant.authority.leader.epoch,
    )
}

/// Whether a member that installs `history` over this state restores
/// every keyed protected grant: each is keyed by its admission-ledger
/// execution, as the gate keys a renewal, and the inventory and ledger
/// accept it at the epoch that wrote it. Publication checks this before
/// it publishes a store whose snapshot no member could install.
pub(crate) fn restorable(tx: &Connection, history: &History) -> StorageResult<bool> {
    for (key, grant) in &history.active {
        let Some((renewal, _)) = protected_renewal(&grant.command) else {
            continue;
        };
        if *key != renewal.execution.execution_generation {
            return Ok(false);
        }
        match restore_check(tx, grant) {
            Ok(()) => {}
            Err(StoreError::Corrupt) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

pub(crate) fn replay(
    tx: &Connection,
    key: Option<Uuid>,
    request: &LeaderCommand,
) -> StorageResult<Option<Outcome>> {
    let grant = find_grant(tx, key, |grant| {
        grant.authority == request.authority && grant.command == request.command
    })?;
    Ok(grant.filter(Grant::exact_roster).map(|grant| grant.outcome))
}

/// False means the keyed receipt would exceed its quota. The caller must
/// roll back the corresponding domain changes before rejecting the command.
pub(crate) fn applied(
    tx: &Connection,
    db: &Database,
    request: &LeaderCommand,
    receipt: LeaderCommandReceipt,
    key: Option<Uuid>,
    roster: Option<RenewalRosterEvidence>,
) -> StorageResult<bool> {
    let LeaderCommandReceipt {
        intent,
        applied: confirmation,
        outcome,
        ..
    } = receipt;
    let mut state = read(tx)?;
    state.floor = Some(confirmation);
    stamp(&mut state, clock(db));
    if let Command::V2(canaveral_domain::CommandV2 {
        mutation: canaveral_domain::Mutation::RenewProtectedExecution { renewal, .. },
        ..
    }) = &request.command
    {
        super::loss_inventory::record(
            tx,
            renewal.execution.execution_generation,
            confirmation,
            state.cutoff,
        )?;
    }
    let grant = Grant {
        authority: request.authority,
        intent,
        confirmation,
        command: request.command.clone(),
        outcome,
        roster,
    };
    let removed = if let Some(key) = key {
        if !grant.bounded() {
            return Ok(false);
        }
        let prior = active_grant(tx, key)?;
        save_active(tx, key, &grant)?;
        prior.map(|grant| grant.confirmation)
    } else if grant.bounded() {
        let mut history = recent(tx)?;
        history.push_back(grant);
        let evicted = (history.len() > RETAINED_CONFIRMATIONS)
            .then(|| history.pop_front().unwrap().confirmation);
        save_raft_state(tx, HISTORY, &history)?;
        evicted
    } else {
        Some(confirmation)
    };
    if let Some(position) = removed {
        state.evidence.remove(&position.index);
    }
    save_raft_state(tx, STATE, &state)?;
    Ok(true)
}

pub(super) fn agrees(state: &RaftState<Types>, roster: &Membership) -> bool {
    state.membership_state.effective().as_ref() == roster
        && state.membership_state.committed().as_ref() == roster
}

fn wait_unavailable(
    reason: &'static str,
    state: &RaftMetrics<Types>,
    expected_term: u64,
) -> std::io::Error {
    tracing::debug!(reason, leader = ?state.current_leader, term = state.current_term, expected_term, "renewal wait failed");
    super::unavailable()
}

async fn wait_for_fresh_heartbeats(
    metrics: &mut openraft::type_config::alias::WatchReceiverOf<
        Types,
        openraft::RaftMetrics<Types>,
    >,
    pinned: &Membership,
    local: Uuid,
    term: u64,
    peers: &[Uuid],
    started_after: openraft::type_config::alias::InstantOf<Types>,
) -> std::io::Result<Vec<Uuid>> {
    loop {
        {
            let state = metrics.borrow_watched();
            if freshness_wait_superseded(&state, local, term) {
                return Err(wait_unavailable(
                    "leadership changed during freshness wait",
                    &state,
                    term,
                ));
            }
            if state.current_term == term && state.current_leader == Some(local) {
                if let Some(heartbeats) = &state.heartbeat {
                    let acknowledgements = peers
                        .iter()
                        .copied()
                        .filter(|id| {
                            heartbeats
                                .get(id)
                                .copied()
                                .flatten()
                                .is_some_and(|sent| *sent > started_after)
                        })
                        .collect::<Vec<_>>();
                    if contacted_majorities(pinned, local, acknowledgements.iter().copied()) {
                        return Ok(acknowledgements);
                    }
                }
            }
        }
        metrics.changed().await.map_err(|_| {
            wait_unavailable(
                "Raft metrics closed during freshness wait",
                &metrics.borrow_watched(),
                term,
            )
        })?;
    }
}

fn freshness_wait_superseded(
    metrics: &openraft::RaftMetrics<Types>,
    local: Uuid,
    term: u64,
) -> bool {
    metrics.current_term > term
        || (metrics.current_term == term
            && metrics.current_leader.is_some_and(|leader| leader != local))
}

#[test]
fn freshness_wait_exits_for_another_leader_in_the_same_term() {
    let local = Uuid::from_u128(1);
    let other = Uuid::from_u128(2);
    let mut metrics = openraft::RaftMetrics::<Types>::new_initial(local);
    metrics.current_term = 7;

    metrics.current_leader = Some(other);
    assert!(freshness_wait_superseded(&metrics, local, 7));
    metrics.current_leader = None;
    assert!(!freshness_wait_superseded(&metrics, local, 7));
    metrics.current_leader = Some(local);
    assert!(!freshness_wait_superseded(&metrics, local, 7));

    metrics.current_term = 8;
    metrics.current_leader = None;
    assert!(freshness_wait_superseded(&metrics, local, 7));
}

#[tokio::test]
async fn heartbeat_wait_exits_on_same_term_leader_change() {
    use openraft::async_runtime::watch::WatchSender;
    let local = Uuid::from_u128(1);
    let other = Uuid::from_u128(2);
    let nodes = [local, other]
        .into_iter()
        .map(|id| (id, crate::raft::Member::new(id)))
        .collect::<BTreeMap<_, _>>();
    let roster = Membership::new(
        None,
        crate::raft::Voters::new(vec![[local, other].into()], nodes).unwrap(),
    );
    let mut metrics = openraft::RaftMetrics::<Types>::new_initial(local);
    metrics.current_term = 7;
    let (publish, mut watch) = Types::watch_channel(metrics.clone());
    let peers = [other];
    let wait = wait_for_fresh_heartbeats(&mut watch, &roster, local, 7, &peers, Types::now());
    let mut wait = std::pin::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    metrics.current_leader = Some(local);
    publish.send(metrics.clone()).unwrap();
    assert!(futures_util::poll!(&mut wait).is_pending());
    metrics.current_leader = Some(other);
    publish.send(metrics).unwrap();
    assert!(matches!(
        futures_util::poll!(&mut wait),
        std::task::Poll::Ready(Err(_))
    ));
}

fn contacted_majorities(
    membership: &Membership,
    leader: Uuid,
    responders: impl IntoIterator<Item = Uuid>,
) -> bool {
    let responders: BTreeSet<_> = responders.into_iter().chain([leader]).collect();
    membership
        .get_joint_config()
        .iter()
        .all(|voters| voters.intersection(&responders).count() > voters.len() / 2)
}

#[test]
fn joint_contact_counts_each_voter_once_in_each_list() {
    let voter = Uuid::from_u128;
    let sets = vec![
        [voter(1), voter(2), voter(3)].into(),
        [voter(2), voter(3), voter(4)].into(),
    ];
    let nodes = (1..=4)
        .map(|id| (voter(id), crate::raft::Member::new(voter(id))))
        .collect::<BTreeMap<_, _>>();
    let roster = Membership::new(None, crate::raft::Voters::new(sets, nodes).unwrap());
    assert!(!contacted_majorities(
        &roster,
        voter(2),
        [voter(1), voter(1)]
    ));
    assert!(!contacted_majorities(
        &roster,
        voter(2),
        [voter(4), voter(4)]
    ));
    assert!(contacted_majorities(&roster, voter(2), [voter(3)]));
    assert!(contacted_majorities(
        &roster,
        voter(2),
        [voter(1), voter(4)]
    ));
}

fn frontier(
    state: &RaftState<Types>,
    local: PeerIdentity,
    confirmation: LogPosition,
) -> Option<LogPosition> {
    let vote = state.vote_ref();
    let through = LogPosition::from_log_id(state.cluster_committed()?);
    (state.server_state.is_leader()
        && super::raft_voter(local, state.membership_state.effective())
        && vote.is_committed()
        && *vote.leader_id().node_id() == local.node_id
        && vote.leader_id().term() == confirmation.term
        && confirmation.leader == local.node_id
        && through.term == confirmation.term
        && through.leader == local.node_id
        && through.index >= confirmation.index)
        .then_some(through)
}

fn unavailable(_: impl std::fmt::Debug) -> RenewalError {
    RenewalError::Unavailable
}

impl SqliteStore {
    /// Find a candidate contact from the exact committed and effective view.
    /// This hint carries no authority to admit or sign a renewal.
    pub async fn renewal_leader_hint(&self) -> Result<PeerIdentity, RenewalError> {
        let lane = self.replication.as_ref().ok_or(RenewalError::Unavailable)?;
        let local = lane.local;
        let voter = lane
            .node()
            .map_err(unavailable)?
            .with_raft_state(move |state| {
                let membership = state.membership_state.committed();
                let vote = state.vote_ref();
                if !vote.is_committed() || !agrees(state, membership) {
                    return None;
                }
                let leader = vote.leader_id().node_id();
                let identity = membership.get_node(leader)?.peer(local).identity;
                super::raft_voter(identity, membership).then_some(identity)
            })
            .await
            .map_err(unavailable)?;
        voter.ok_or(RenewalError::Unavailable)
    }

    /// Read the immutable placement admission through the renewal leader's
    /// joint ReadIndex proof. The write and signing paths check it again.
    pub async fn read_renewal_admission(
        &self,
        authority: LeaderCommandAuthority,
        execution: Uuid,
    ) -> Result<Option<LeaseAdmission>, RenewalError> {
        let lane = self.replication.as_ref().ok_or(RenewalError::Unavailable)?;
        if !lease_aware(&self.database)
            || lane.command_authority().await.map_err(unavailable)? != authority
        {
            return Err(RenewalError::Unavailable);
        }
        let node = lane.node().map_err(unavailable)?;
        let roster = lane.signing_roster().await?;
        super::timeout(lane, async {
            let (boundary, _) = node
                .get_read_log_id(ReadPolicy::ReadIndex)
                .await
                .map_err(std::io::Error::other)?;
            let log = boundary.log_id().committed_leader_id();
            if log.term != authority.term || log.node_id != authority.leader.node_id {
                return Err(super::refused());
            }
            node.wait(None)
                .applied_index_at_least(Some(boundary.index()), "renewal admission boundary")
                .await
                .map_err(std::io::Error::other)?;
            let matching = node
                .with_raft_state(move |state| agrees(state, &roster))
                .await
                .map_err(std::io::Error::other)?;
            if !matching || lane.command_authority().await? != authority {
                return Err(super::refused());
            }
            Ok(())
        })
        .await
        .map_err(unavailable)?;
        let db = self.database.clone();
        self.database
            .run(move |handle| {
                let tx = &handle.connection;
                if authority_configuration(tx, &db)?.and_then(|roster| roster.revision)
                    != Some(authority.membership)
                {
                    return Ok(Err(RenewalError::RenewalMembershipChanged));
                }
                let rows = Rows::new(
                    tx,
                    #[cfg(test)]
                    None,
                );
                let query = Query {
                    actor: Actor::Internal,
                    at: 0,
                    kind: QueryKind::LeaseAdmission {
                        execution_generation: execution,
                    },
                };
                Ok(match canaveral_domain::read_view(&rows, query)? {
                    Ok(view) => match view.value {
                        View::LeaseAdmission(admission) => Ok(admission),
                        _ => return Err(StoreError::Corrupt),
                    },
                    Err(_) => Err(RenewalError::Unavailable),
                })
            })
            .await
            .map_err(unavailable)?
    }

    /// Read this replica's durable pin without Raft traffic or a clock sample.
    pub async fn renewal_roster_pin(&self) -> Result<Option<RenewalRosterPin>, RenewalError> {
        let database = self.database.clone();
        self.database
            .run(move |handle| {
                let state = read(&handle.connection)?;
                let roster = if state.pinned.is_some()
                    && lease_aware(&database)
                    && !state.membership_changed
                {
                    applied_roster(&handle.connection, &database)?
                } else {
                    state.pinned
                };
                Ok(roster.and_then(|roster| {
                    roster.control.revision.map(|revision| RenewalRosterPin {
                        revision,
                        membership_changed: state.membership_changed,
                    })
                }))
            })
            .await
            .map_err(unavailable)
    }

    /// Pin exactly one stable, durably applied roster for this epoch.
    /// The first pin waits for pending membership to finish. Later calls
    /// preserve the pinned roster and any durable refusal.
    pub async fn pin_renewal_roster(&self, expected: Revision) -> Result<(), RenewalError> {
        let lane = self.replication.as_ref().ok_or(RenewalError::Unavailable)?;
        if self.database.gate().is_none() {
            return Err(RenewalError::Unavailable);
        }
        let guard = lane.authority.clone().lock_owned().await;
        let aware = lease_aware(&self.database);
        let engine = lane
            .node()
            .map_err(unavailable)?
            .with_raft_state(move |state| {
                let effective = state.membership_state.effective();
                ((aware || effective.get_joint_config().as_slice().len() == 1)
                    && agrees(state, effective))
                .then(|| effective.as_ref().clone())
            })
            .await
            .map_err(unavailable)?;
        let db = self.database.clone();
        self.database
            .run(move |handle| {
                let _guard = guard;
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let mut state = read(&tx)?;
                let applied = applied_roster(&tx, &db)?;
                observe(&db, &mut state, applied.as_ref());
                let matches = applied.as_ref().is_some_and(|roster| {
                    Some(&roster.raft) == engine.as_ref()
                        && roster.control.revision == Some(expected)
                });
                if !aware
                    && state.pinned.is_some()
                    && state.pinned.as_ref().map(|r| &r.raft) != engine.as_ref()
                {
                    state.membership_changed = true;
                }
                let result = if state.membership_changed {
                    Err(RenewalError::RenewalMembershipChanged)
                } else if matches {
                    if state.pinned.is_none() {
                        if !aware && control_state(&tx)?.pending.is_some() {
                            return Ok(Err(RenewalError::Unavailable));
                        }
                        // A pre-pin image can precede legitimately applied
                        // membership entries. Track snapshot agreement from
                        // this pin onward.
                        state.installed = None;
                    }
                    if !aware || state.pinned.is_none() {
                        state.pinned = applied;
                    }
                    Ok(())
                } else {
                    Err(RenewalError::Unavailable)
                };
                save_raft_state(&tx, STATE, &state)?;
                tx.commit().map_err(sql_error)?;
                Ok(result)
            })
            .await
            .map_err(unavailable)?
    }

    /// Check or rebase a persisted local cutoff. An absent sample fences
    /// consumers until a fresh cutoff has reached FULL durability.
    pub async fn renewal_cutoff(&self) -> Result<Option<RenewalCutoff>, RenewalError> {
        let db = self.database.clone();
        self.database
            .run(move |handle| {
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let mut state = read(&tx)?;
                let available = recover(&mut state, clock(&db));
                let cutoff = state
                    .floor
                    .zip(state.cutoff)
                    .filter(|_| available)
                    .map(|(through, at)| RenewalCutoff { through, at });
                save_raft_state(&tx, STATE, &state)?;
                tx.commit().map_err(sql_error)?;
                Ok(cutoff)
            })
            .await
            .map_err(unavailable)
    }

    /// Inspect a retained renewal in its originating term. The receipt
    /// includes its full authority. Live leader retries match that authority
    /// before selecting a receipt.
    pub async fn lookup_renewal_confirmation(
        &self,
        term: u64,
        command: &Command,
    ) -> Result<LeaderCommandReceipt, RenewalError> {
        find_retained_confirmation(
            &self.database,
            move |stored| stored.term == term,
            command.clone(),
        )
        .await
        .map_err(unavailable)?
        .ok_or(RenewalError::ConfirmationUnavailable)
    }

    /// Return local durable attribution for a retained applied confirmation.
    /// This read carries no authority to sign.
    pub async fn renewal_commit_evidence(
        &self,
        confirmation: LogPosition,
    ) -> Result<Option<RenewalCommitEvidence>, RenewalError> {
        self.database
            .run(move |handle| {
                let proof = read(&handle.connection)?
                    .evidence
                    .get(&confirmation.index)
                    .copied()
                    .filter(|proof| proof.confirmation == confirmation);
                let retained = confirmation_at(&handle.connection, confirmation)?.is_some();
                Ok(proof.filter(|_| retained))
            })
            .await
            .map_err(unavailable)
    }

    /// Run a short, synchronous local signer after a fresh quorum read and
    /// the final Raft leadership check. The exact applied command is supplied
    /// by the store. Timeout or leadership change requires a fresh renewal.
    /// The signer runs under the clock lock and must not reenter the store.
    pub async fn sign_renewal<T: Send + 'static>(
        &self,
        receipt: &LeaderCommandReceipt,
        sign: impl FnOnce(RenewalCommitEvidence, &Command) -> T + Send + 'static,
    ) -> Result<T, RenewalError> {
        self.sign_renewal_with_check(receipt, async { Ok(()) }, move |evidence, command, ()| {
            sign(evidence, command)
        })
        .await
    }

    /// Run a bounded local check after quorum and durable confirmation checks,
    /// then revalidate authority and invoke the signer synchronously.
    /// Only the signer runs under the clock lock. It must not reenter the store.
    pub async fn sign_renewal_with_check<P: Send + 'static, T: Send + 'static>(
        &self,
        receipt: &LeaderCommandReceipt,
        check: impl std::future::Future<Output = Result<P, RenewalError>> + Send,
        sign: impl FnOnce(RenewalCommitEvidence, &Command, P) -> T + Send + 'static,
    ) -> Result<T, RenewalError> {
        let lane = self.replication.as_ref().ok_or(RenewalError::Unavailable)?;
        let authority = receipt.authority;
        // Confirmation releases the writer lane before signing can enter it.
        // Another leader-proven write may already own the lane. Wait within
        // the store budget, then perform every fresh signing check in the lane.
        let _operation = super::timeout(lane, async {
            Ok(lane.leader_command_operation.lock().await)
        })
        .await
        .map_err(|_| RenewalError::SigningLaneTimeout)?;
        let intent = receipt.intent;
        let confirmation = receipt.applied;
        let node = lane.node().map_err(unavailable)?;
        let guard = lane.authority.clone().lock_owned().await;
        let pinned = lane.signing_roster().await?;
        let local = lane.local;
        let (matching, through) = node
            .with_raft_state({
                let pinned = pinned.clone();
                move |state| (agrees(state, &pinned), frontier(state, local, confirmation))
            })
            .await
            .map_err(unavailable)?;
        if !matching {
            lane.refuse_renewal().await?;
            return Err(RenewalError::RenewalMembershipChanged);
        }
        through.ok_or(RenewalError::ConfirmationUnavailable)?;
        let peers = pinned
            .voter_ids()
            .filter(|&voter| voter != local.node_id)
            .collect::<Vec<_>>();
        let losses_before = {
            let mut observed = lane.renewal_peer_losses.lock().unwrap();
            peers
                .iter()
                .copied()
                .map(|voter| (voter, *observed.entry(voter).or_default()))
                .collect::<BTreeMap<_, _>>()
        };
        let freshness = lane.options.renewal_freshness.as_nanos();
        let gate = lane.options.gate.clone();
        let first = self.database.renewal_clock().sample(gate.as_ref());
        if !first.continuous {
            return Err(RenewalError::ClockUnavailable);
        }
        let before = first.now;
        let mut metrics = node.metrics();
        let mut deadline_reason = "ReadIndex deadline elapsed";
        let acknowledged = deadline(lane.clock(), super::RPC_TIMEOUT, async {
            let wait_failed =
                |reason| wait_unavailable(reason, &metrics.borrow_watched(), confirmation.term);
            let started_after = Types::now();
            let read = node.get_read_log_id(ReadPolicy::ReadIndex);
            #[cfg(test)]
            let mut read = std::pin::pin!(read);
            #[cfg(test)]
            {
                let paused = lane.pause_renewal_read.lock().unwrap().is_some();
                if paused {
                    // These current-thread tests park after queuing ReadIndex.
                    assert!(futures_util::poll!(&mut read).is_pending());
                    super::tests::pause(&lane.pause_renewal_read).await;
                }
            }
            let (boundary, _) = read.await.map_err(|error| {
                let reason = match error {
                    RaftError::APIError(LinearizableReadError::ForwardToLeader(_)) => {
                        "leadership unavailable at ReadIndex"
                    }
                    RaftError::APIError(LinearizableReadError::QuorumNotEnough(_)) => {
                        "ReadIndex quorum unavailable"
                    }
                    RaftError::Fatal(_) => "Raft stopped during ReadIndex",
                };
                wait_failed(reason)
            })?;
            if boundary.committed_leader_id().term() != confirmation.term
                || *boundary.committed_leader_id().node_id() != local.node_id
            {
                return Err(wait_failed("leadership changed at ReadIndex"));
            }
            deadline_reason = "ReadIndex apply deadline elapsed";
            node.wait(None)
                .applied_index_at_least(Some(boundary.index()), "renewal signing boundary")
                .await
                .map_err(|_| wait_failed("ReadIndex apply wait failed"))?;
            if pinned.get_joint_config().len() == 2 {
                deadline_reason = "joint renewal quorum deadline elapsed";
                return lane
                    .joint_renewal_round(&pinned, authority)
                    .await
                    .map_err(|_| wait_failed("joint renewal quorum unavailable"));
            }
            // ReadIndex does not return voter IDs. OpenRaft's heartbeat
            // progress records each acknowledged RPC's send time. Use it
            // only to identify fresh responders in this term. The boot
            // clock below still bounds the entire signing attempt.
            if contacted_majorities(&pinned, local.node_id, []) {
                return Ok(Vec::new());
            }
            deadline_reason = "fresh heartbeat quorum deadline elapsed";
            wait_for_fresh_heartbeats(
                &mut metrics,
                &pinned,
                local.node_id,
                confirmation.term,
                &peers,
                started_after,
            )
            .await
        })
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::TimedOut {
                return unavailable(wait_unavailable(
                    deadline_reason,
                    &metrics.borrow_watched(),
                    confirmation.term,
                ));
            }
            unavailable(error)
        })?;
        let db = self.database.clone();
        let Signing {
            command,
            applied,
            cutoff,
            cutoff_revision,
            evidence,
        } = self
            .database
            .run(move |handle| {
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let mut state = read(&tx)?;
                observe(&db, &mut state, applied_roster(&tx, &db)?.as_ref());
                let sample = db
                    .renewal_clock()
                    .sample(db.gate().ok_or(StoreError::Unavailable)?.1.as_ref());
                let result =
                    if recover(&mut state, sample.now) && sample.generation == first.generation {
                        prepare_signing(&tx, &db, &state, authority, intent, confirmation)?
                    } else {
                        Err(RenewalError::ClockUnavailable)
                    };
                save_raft_state(&tx, STATE, &state)?;
                tx.commit().map_err(sql_error)?;
                Ok(result)
            })
            .await
            .map_err(unavailable)??;
        let progress = super::timeout(lane, async { Ok(check.await) })
            .await
            .map_err(unavailable)?;
        if matches!(progress, Err(RenewalError::ClockUnavailable)) {
            self.database.renewal_clock().invalidate();
        }
        let progress = progress?;
        let db = self.database.clone();
        let signing_lane = lane.clone();
        let (guard, result, clock_discontinuous) = node
            .with_raft_state(move |state| {
                let (result, clock_discontinuous) = if !agrees(state, &pinned) {
                    (Err(RenewalError::RenewalMembershipChanged), false)
                } else if frontier(state, local, confirmation).is_none()
                    || state.local_committed() != Some(&applied)
                {
                    (Err(RenewalError::ConfirmationUnavailable), false)
                } else {
                    let losses = signing_lane.renewal_peer_losses.lock().unwrap();
                    let still_acknowledged = acknowledged
                        .iter()
                        .filter(|&voter| {
                            let before = losses_before[voter];
                            before != u64::MAX && losses.get(voter) == Some(&before)
                        })
                        .copied();
                    // A concurrent cutoff read must not invalidate the
                    // interval between this observation and signing.
                    let mut history = db.renewal_clock().lock();
                    let last = history.sample(gate.as_ref());
                    let after = last.now.filter(|_| last.generation == first.generation);
                    match signing_clock(before, cutoff, after) {
                        SigningClock::Advanced(age) => {
                            if !contacted_majorities(&pinned, local.node_id, still_acknowledged)
                                || u128::from(age) > freshness
                            {
                                (Err(RenewalError::MajorityContactStale), false)
                            } else {
                                (Ok(sign(evidence, &command, progress)), false)
                            }
                        }
                        SigningClock::Stationary => (Err(RenewalError::ClockUnavailable), false),
                        SigningClock::Discontinuous => (Err(RenewalError::ClockUnavailable), true),
                    }
                };
                (guard, result, clock_discontinuous)
            })
            .await
            .map_err(unavailable)?;
        let _guard = guard;
        match result {
            Err(RenewalError::RenewalMembershipChanged) => {
                lane.refuse_renewal().await?;
                Err(RenewalError::RenewalMembershipChanged)
            }
            Err(RenewalError::ClockUnavailable) if clock_discontinuous => {
                self.database
                    .run(move |handle| {
                        let tx = handle.connection.transaction().map_err(sql_error)?;
                        let mut state = read(&tx)?;
                        if state.cutoff_revision == cutoff_revision {
                            // Invalidate timed loss admission without erasing
                            // the same-boot elapsed high-water mark.
                            let retained = state.cutoff;
                            set_cutoff(&mut state, retained);
                            save_raft_state(&tx, STATE, &state)?;
                            super::loss_history::save_anchor(&tx, None)?;
                        }
                        tx.commit().map_err(sql_error)
                    })
                    .await
                    .map_err(unavailable)?;
                Err(RenewalError::ClockUnavailable)
            }
            result => result,
        }
    }
}

pub(super) async fn retained_confirmation(
    database: &Database,
    authority: LeaderCommandAuthority,
    command: Command,
) -> StorageResult<Option<LeaderCommandReceipt>> {
    // Keep a receipt from this leadership visible to the caller so it can
    // refuse retries from a roster that is no longer active.
    find_retained_confirmation(
        database,
        move |stored| stored.term == authority.term && stored.leader == authority.leader,
        command,
    )
    .await
}

async fn find_retained_confirmation(
    database: &Database,
    matches_authority: impl Fn(LeaderCommandAuthority) -> bool + Send + 'static,
    command: Command,
) -> StorageResult<Option<LeaderCommandReceipt>> {
    let key = database
        .gate()
        .and_then(|(_, gate)| gate.renewal_execution_key(&command));
    database
        .run(move |handle| {
            Ok(find_grant(&handle.connection, key, |grant| {
                matches_authority(grant.authority) && grant.command == command
            })?
            .filter(Grant::exact_roster)
            .as_ref()
            .map(Grant::receipt))
        })
        .await
}

struct Signing {
    command: Command,
    applied: LogId,
    cutoff: RenewalInstant,
    cutoff_revision: u64,
    evidence: RenewalCommitEvidence,
}

fn prepare_signing(
    tx: &Connection,
    db: &Database,
    state: &State,
    authority: LeaderCommandAuthority,
    intent: LogPosition,
    confirmation: LogPosition,
) -> StorageResult<Result<Signing, RenewalError>> {
    if state.membership_changed {
        return Ok(Err(RenewalError::RenewalMembershipChanged));
    }
    let roster = if lease_aware(db) {
        applied_roster(tx, db)?
    } else {
        state.pinned.clone()
    };
    let (Some(grant), Some(roster), Some(applied), Some(evidence)) = (
        confirmation_at(tx, confirmation)?,
        roster,
        crate::raft::last_applied(tx)?,
        state.evidence.get(&confirmation.index).copied(),
    ) else {
        return Ok(Err(RenewalError::ConfirmationUnavailable));
    };
    if grant.authority != authority
        || grant.intent != intent
        || grant.confirmation != evidence.confirmation
        || evidence.issuer != authority.leader
        || evidence.membership != authority.membership
        || authority.term != evidence.committing_term
        || roster.control.revision != Some(authority.membership)
        || applied.index < evidence.committed_through.index
    {
        return Ok(Err(RenewalError::ConfirmationUnavailable));
    }
    let Some(cutoff) = state.cutoff else {
        return Ok(Err(RenewalError::ClockUnavailable));
    };
    let roster_evidence = if lease_aware(db) {
        let evidence = renewal_roster(
            tx,
            db,
            &LeaderCommand {
                authority,
                command: grant.command.clone(),
            },
        )?;
        if evidence.is_none() || (grant.roster.is_some() && grant.roster != evidence) {
            return Ok(Err(RenewalError::ConfirmationUnavailable));
        }
        evidence
    } else {
        None
    };
    let rows = Rows::new(
        tx,
        #[cfg(test)]
        None,
    )
    .with_renewal_roster(roster_evidence);
    if !db
        .gate()
        .is_some_and(|(_, gate)| gate.validate_renewal_signing(&grant.command, &rows))
    {
        return Ok(Err(RenewalError::ConfirmationUnavailable));
    }
    Ok(Ok(Signing {
        command: grant.command.clone(),
        applied,
        cutoff,
        cutoff_revision: state.cutoff_revision,
        evidence,
    }))
}

impl Replication {
    async fn joint_renewal_round(
        self: &std::sync::Arc<Self>,
        roster: &Membership,
        authority: LeaderCommandAuthority,
    ) -> std::io::Result<Vec<Uuid>> {
        use super::wire::{Request, Response};
        let local = self.local;
        let mut pending = FuturesUnordered::new();
        for id in roster.voter_ids().filter(|id| *id != local.node_id) {
            let peer = roster
                .get_node(&id)
                .ok_or_else(super::unavailable)?
                .peer(local);
            let peer = self.routed_peer(&peer);
            pending.push(async move {
                let request = Request::RenewalRound {
                    term: authority.term,
                    membership: authority.membership,
                };
                matches!(
                    self.rpc(&peer, request, super::RPC_TIMEOUT).await,
                    Ok(Response::RenewalRound)
                )
                .then_some(id)
            });
        }
        let mut acknowledged = Vec::new();
        while let Some(response) = pending.next().await {
            if let Some(voter) = response {
                acknowledged.push(voter);
                if contacted_majorities(roster, local.node_id, acknowledged.iter().copied()) {
                    return Ok(acknowledged);
                }
            }
        }
        Err(super::unavailable())
    }

    pub(super) async fn signing_roster(&self) -> Result<Membership, RenewalError> {
        let db = self.database.clone();
        self.database
            .run(move |handle| {
                let state = read(&handle.connection)?;
                Ok(if state.membership_changed {
                    Err(RenewalError::RenewalMembershipChanged)
                } else if lease_aware(&db) {
                    applied_roster(&handle.connection, &db)?
                        .filter(|r| super::control::trusted(&r.raft))
                        .map(|r| r.raft)
                        .ok_or(RenewalError::Unavailable)
                } else {
                    state
                        .pinned
                        .map(|r| r.raft)
                        .ok_or(RenewalError::Unavailable)
                })
            })
            .await
            .map_err(unavailable)?
    }

    pub(super) async fn refuse_renewal(&self) -> Result<(), RenewalError> {
        if lease_aware(&self.database) {
            return Ok(());
        }
        self.database
            .run(|handle| {
                let mut state = read(&handle.connection)?;
                state.membership_changed = true;
                save_raft_state(&handle.connection, STATE, &state)
            })
            .await
            .map_err(unavailable)
    }
}
