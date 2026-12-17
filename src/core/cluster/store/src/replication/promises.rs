//! Replica-local holds. A snapshot carries the sender's committed state;
//! the receiver's promise journal remains in its own SQLite database.
use super::{
    control, Configuration, ConsensusGate, GateState, LossSubject, PeerIdentity, RenewalInstant,
    Revision,
};
use crate::{
    database::{raft_state, save_raft_state, sql_error},
    raft::{Membership, Vote, MEMBERSHIP, VOTE},
    records::Rows,
    Database, SqliteStore,
};
use canaveral_domain::{
    persistence::{protected_host_failover, RenewalRosterEvidence},
    ProtectedExecution, StorageResult, StoreError, LEASE_DURATION_NS,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const KEY: &str = "promise_reservations";
const REPLY_PREFIX: &str = "promise_latest_reply/";
// ASCII '0' immediately follows '/'. Bound the range on raft_state's key index.
const REPLY_END: &str = "promise_latest_reply0";
pub(super) const MAX_RESERVATIONS: usize = 512;

/// One complete voter list, including installation, epoch and incarnations.
/// A joint configuration supplies two independent lists.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PromiseScope {
    Legacy(Vec<PeerIdentity>),
    Activation {
        activation: Revision,
        voters: Vec<PeerIdentity>,
    },
}

impl PromiseScope {
    pub fn from_configuration(configuration: &Configuration, list: usize) -> Option<Self> {
        Self::voters_in(configuration, list).map(Self::Legacy)
    }

    pub(super) fn activated(
        configuration: &Configuration,
        list: usize,
        activation: Revision,
    ) -> Option<Self> {
        Some(Self::Activation {
            activation,
            voters: Self::voters_in(configuration, list)?,
        })
    }

    pub(super) fn voters(&self) -> &[PeerIdentity] {
        match self {
            Self::Legacy(voters) | Self::Activation { voters, .. } => voters,
        }
    }

    fn voters_in(configuration: &Configuration, list: usize) -> Option<Vec<PeerIdentity>> {
        let voters = configuration.voter_sets.get(list)?;
        if voters.is_empty() {
            return None;
        }
        voters
            .iter()
            .map(|id| configuration.peers.get(id).map(|peer| peer.identity))
            .collect()
    }
}

/// Local input from the authenticated promise issuer. The issuer binds these
/// fields into its reply. The host measures the deadline from `sent`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PromiseRequest {
    pub target: LossSubject,
    /// Old journals contain unbound holds. Those holds still drain normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<ProtectedExecution>,
    pub scope: PromiseScope,
    pub challenge: Uuid,
    pub sent: RenewalInstant,
    pub duration_nanos: u64,
}

#[derive(Serialize, Deserialize)]
struct Reservation {
    request: PromiseRequest,
    started_at: u64,
    hold_nanos: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    reservations: Vec<Reservation>,
    watermark: Option<RenewalInstant>,
    /// Once uncertain, even catching up to the old watermark earns no time.
    uncertain: bool,
    clock_generation: Option<(Uuid, u64)>,
}

#[derive(Clone, Copy)]
struct ContactRound {
    revision: Revision,
    majority: bool,
}

impl Journal {
    fn read(tx: &Connection) -> StorageResult<Self> {
        Ok(raft_state(tx, KEY)?.unwrap_or_default())
    }

    fn observe(&mut self, db: &Database, gate: &dyn ConsensusGate) -> Option<RenewalInstant> {
        let (now, (session, generation)) = db.renewal_clock().promise_sample(gate);
        self.uncertain |= self
            .clock_generation
            .is_some_and(|known| known != (session, generation));
        self.clock_generation = Some((session, generation));
        let Some(now) = now.filter(|now| !now.origin.is_nil()) else {
            self.uncertain = true;
            return None;
        };
        let changed = self.watermark.is_some_and(|last| last.origin != now.origin);
        if !changed
            && self
                .watermark
                .is_some_and(|last| last.elapsed_nanos > now.elapsed_nanos)
        {
            self.uncertain = true;
            return None;
        }
        if changed || self.uncertain {
            for reservation in &mut self.reservations {
                reservation.started_at = now.elapsed_nanos;
            }
        }
        self.uncertain = false;
        self.watermark = Some(now);
        self.reservations
            .retain(|hold| now.elapsed_nanos.saturating_sub(hold.started_at) < hold.hold_nanos);
        Some(now)
    }

    fn reserve(
        &mut self,
        tx: &Connection,
        local: PeerIdentity,
        gate: &dyn ConsensusGate,
        request: PromiseRequest,
        now: RenewalInstant,
        contact: Option<ContactRound>,
    ) -> StorageResult<Option<PromiseRequest>> {
        if request.target.node_id.is_nil()
            || request.target.incarnation == 0
            || request.challenge.is_nil()
            || request.sent.origin.is_nil()
            || !(1..=LEASE_DURATION_NS).contains(&request.duration_nanos)
            || !request.scope.voters().contains(&local)
            || super::loss_history::pins_target(tx, request.target)?
        {
            return Ok(None);
        }
        let Some(membership) = raft_state::<Membership>(tx, MEMBERSHIP)? else {
            return Ok(None);
        };
        if contact.is_some_and(|round| {
            membership.log_id().map(Revision::from_log_id) != Some(round.revision)
        }) {
            return Ok(None);
        }
        let state = control::control_state(tx)?;
        let configuration = control::trust_configuration(local, &membership, &state);
        let lease_aware = gate.lease_aware_membership();
        // A retiring voter can hold authority after it leaves the roster.
        // Require the joint transition to drain that authority before final apply.
        if request.execution.is_some()
            && (!lease_aware || (configuration.voter_sets.len() == 2 && !state.seal_required))
        {
            return Ok(None);
        }
        let scopes = if request.execution.is_some() || lease_aware {
            scopes(&membership, &state, &configuration).unwrap_or_default()
        } else {
            (0..configuration.voter_sets.len())
                .filter_map(|list| PromiseScope::from_configuration(&configuration, list))
                .collect()
        };
        if !scopes.contains(&request.scope) || super::membership_seal::refuses(tx, &request.scope)?
        {
            return Ok(None);
        }
        let Some(vote) = raft_state::<Vote>(tx, VOTE)? else {
            return Ok(None);
        };
        let rows = Rows::new(
            tx,
            #[cfg(test)]
            None,
        );
        if canaveral_domain::persistence::protected_host_authority_closed(
            &rows,
            canaveral_domain::NodeActor {
                node_id: request.target.node_id,
                incarnation: request.target.incarnation,
            },
        )? {
            return Ok(None);
        }
        if let Some(execution) = request.execution {
            if !eligible_roster(&configuration)
                || !request.matches_execution(execution)
                || !protected_host_failover(&rows)?
                || !has_committed_execution(tx, execution)?
            {
                return Ok(None);
            }
        }
        let Some(hold_nanos) = gate
            .authorize_promise(&request, vote.leader_id().term, &GateState::new(tx), &rows)
            .map_err(|_| StoreError::Unavailable)?
            .and_then(|timing| timing.hold_ns(request.duration_nanos))
        else {
            return Ok(None);
        };
        if let Some(known) = self
            .reservations
            .iter()
            .map(|hold| &hold.request)
            .find(|known| known.same_stream(&request) && known.challenge == request.challenge)
        {
            return Ok((known == &request).then_some(request));
        }
        let reply_key = request.reply_key();
        let latest: Option<PromiseRequest> = match &reply_key {
            Some(key) => raft_state(tx, key)?,
            None => None,
        };
        if let Some(known) = &latest {
            if known.challenge == request.challenge
                || known.sent.elapsed_nanos >= request.sent.elapsed_nanos
            {
                return Ok((known == &request).then(|| known.clone()));
            }
        }
        // Never evict an active hold to make room for a new challenge.
        if contact.is_some_and(|round| round.majority)
            || self.reservations.len() >= MAX_RESERVATIONS
        {
            return Ok(None);
        }
        if let Some(key) = &reply_key {
            if latest.is_none() && !room_for_reply(tx, &scopes)? {
                return Ok(None);
            }
            save_raft_state(tx, key, &request)?;
        }
        self.reservations.push(Reservation {
            request: request.clone(),
            started_at: now.elapsed_nanos,
            hold_nanos,
        });
        Ok(Some(request))
    }
}

fn eligible_roster(configuration: &Configuration) -> bool {
    match configuration.voter_sets.as_slice() {
        [voters] => voters.len() == 2,
        [_, _] => true,
        _ => false,
    }
}

impl PromiseRequest {
    /// One row per target, execution generation and applied activation.
    /// Retain the latest reply after the hold drains to reject stale retries.
    pub(super) fn reply_key(&self) -> Option<String> {
        let execution = self.execution?;
        let PromiseScope::Activation { activation, .. } = &self.scope else {
            return None;
        };
        Some(format!(
            "{REPLY_PREFIX}{}/{}/{}/{}/{}/{}/{}",
            self.target.node_id,
            self.target.incarnation,
            execution.epoch,
            execution.execution_generation,
            activation.index,
            activation.term,
            activation.leader,
        ))
    }

    fn same_stream(&self, other: &Self) -> bool {
        self.target == other.target
            && self.execution == other.execution
            && (self.execution.is_none() || self.scope == other.scope)
    }

    fn matches_execution(&self, execution: ProtectedExecution) -> bool {
        self.target == LossSubject::from(execution.node)
            && self.sent.origin == execution.boot_origin
            && self.duration_nanos == LEASE_DURATION_NS
            // Once #365 lands, the voter identity carries the committed epoch.
            && matches!(&self.scope, PromiseScope::Activation { voters, .. }
                if voters.iter().all(|voter| voter.installation_id == execution.installation_id
                    && voter.epoch == execution.epoch))
    }
}

fn has_committed_execution(tx: &Connection, execution: ProtectedExecution) -> StorageResult<bool> {
    let Some((_, renewal, _)) =
        super::renewal::protected_grant(tx, execution.execution_generation)?
    else {
        return Ok(false);
    };
    if renewal.execution != execution {
        return Ok(false);
    }
    // The local applied scope check authorizes the promise list. The original
    // grant's roster is used only to validate the committed execution.
    let rows = Rows::new(
        tx,
        #[cfg(test)]
        None,
    )
    .with_renewal_roster(Some(RenewalRosterEvidence {
        position: renewal.roster,
        voter_keys_digest: renewal.voter_keys_digest,
    }));
    Ok(canaveral_domain::check_lease_renewal(&rows, &renewal)?.is_ok())
}

fn room_for_reply(tx: &Connection, scopes: &[PromiseScope]) -> StorageResult<bool> {
    const RANGE: [&str; 2] = [REPLY_PREFIX, REPLY_END];
    let count: i64 = tx
        .query_row(
            "SELECT count(*) FROM raft_state WHERE key >= ?1 AND key < ?2",
            RANGE,
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if count < MAX_RESERVATIONS as i64 {
        return Ok(true);
    }
    let mut statement = tx
        .prepare("SELECT key, data FROM raft_state WHERE key >= ?1 AND key < ?2")
        .map_err(sql_error)?;
    let mut stale = Vec::new();
    let mut rows = statement.query(RANGE).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let data: Vec<u8> = row.get(1).map_err(sql_error)?;
        let reply: PromiseRequest = crate::database::decode(&data)?;
        let execution = reply.execution.ok_or(StoreError::Corrupt)?;
        if !scopes.contains(&reply.scope)
            || !super::renewal::protected_grant(tx, execution.execution_generation)?
                .is_some_and(|(_, renewal, _)| renewal.execution == execution)
        {
            stale.push(row.get::<_, String>(0).map_err(sql_error)?);
        }
    }
    drop(rows);
    for key in &stale {
        tx.execute("DELETE FROM raft_state WHERE key = ?1", [key])
            .map_err(sql_error)?;
    }
    Ok(count.saturating_sub(stale.len() as i64) < MAX_RESERVATIONS as i64)
}

pub(super) fn activation_held(tx: &Connection) -> StorageResult<bool> {
    Ok(Journal::read(tx)?
        .reservations
        .iter()
        .any(|hold| matches!(hold.request.scope, PromiseScope::Activation { .. })))
}

/// Only consulted for a newly written loss, including the leader's own copy.
pub(super) fn holds_target(tx: &Connection, target: LossSubject) -> StorageResult<bool> {
    Ok(Journal::read(tx)?
        .reservations
        .iter()
        .any(|hold| hold.request.target == target))
}

pub(super) fn scope_drained(tx: &Connection, scope: &PromiseScope) -> StorageResult<bool> {
    Ok(!Journal::read(tx)?.reservations.iter().any(|hold| {
        let held = &hold.request.scope;
        held == scope
            || (matches!(scope, PromiseScope::Activation { .. })
                && (matches!(held, PromiseScope::Legacy(_)) || held.voters() == scope.voters()))
    }))
}

#[test]
fn recreated_list_drains_holds_from_its_previous_activation() {
    let tx = Connection::open_in_memory().unwrap();
    tx.execute_batch("CREATE TABLE raft_state (key TEXT PRIMARY KEY, data BLOB NOT NULL)")
        .unwrap();
    let node_id = Uuid::from_u128(1);
    let voter = PeerIdentity {
        installation_id: Uuid::from_u128(2),
        node_id,
        incarnation: 1,
        epoch: 1,
    };
    let scope = |index, voter| PromiseScope::Activation {
        activation: Revision {
            index,
            term: 1,
            leader: node_id,
        },
        voters: vec![voter],
    };
    let journal = Journal {
        reservations: vec![Reservation {
            request: PromiseRequest {
                execution: None,
                target: LossSubject {
                    node_id: Uuid::from_u128(3),
                    incarnation: 1,
                },
                scope: scope(4, voter),
                challenge: Uuid::from_u128(5),
                sent: RenewalInstant {
                    origin: Uuid::from_u128(6),
                    elapsed_nanos: 0,
                },
                duration_nanos: 5,
            },
            started_at: 0,
            hold_nanos: 10,
        }],
        ..Journal::default()
    };
    save_raft_state(&tx, KEY, &journal).unwrap();
    assert!(!scope_drained(&tx, &scope(4, voter)).unwrap());
    assert!(!scope_drained(&tx, &scope(8, voter)).unwrap());
    let other = PeerIdentity {
        incarnation: 2,
        ..voter
    };
    assert!(scope_drained(&tx, &scope(8, other)).unwrap());
}

pub(super) fn scopes(
    membership: &Membership,
    state: &control::ControlState,
    configuration: &Configuration,
) -> Option<Vec<PromiseScope>> {
    control::voter_activations(membership, state)?
        .into_iter()
        .enumerate()
        .map(|(list, activation)| PromiseScope::activated(configuration, list, activation))
        .collect()
}

/// Run under the authority guard, before rollback-only Raft admission.
/// Expiry and re-anchoring take effect only after their own FULL commit.
pub(super) fn refresh(
    connection: &mut Connection,
    db: &Database,
    gate: &dyn ConsensusGate,
) -> StorageResult<()> {
    let tx = connection.transaction().map_err(sql_error)?;
    let mut journal = Journal::read(&tx)?;
    if journal.reservations.is_empty() {
        return Ok(());
    }
    let previous = journal.watermark;
    let uncertain = journal.uncertain;
    let count = journal.reservations.len();
    let generation = journal.clock_generation;
    journal.observe(db, gate);
    if previous != journal.watermark
        || uncertain != journal.uncertain
        || count != journal.reservations.len()
        || generation != journal.clock_generation
    {
        save_raft_state(&tx, KEY, &journal)?;
        tx.commit().map_err(sql_error)?;
    }
    Ok(())
}

impl super::Replication {
    async fn promise_majority(
        self: &std::sync::Arc<Self>,
        revision: Revision,
    ) -> StorageResult<bool> {
        use super::wire::{Request, Response};
        use futures_util::{stream::FuturesUnordered, StreamExt};
        use std::collections::BTreeSet;

        let roster = self
            .database
            .run(move |handle| raft_state::<Membership>(&handle.connection, MEMBERSHIP))
            .await?
            .filter(|membership| membership.log_id().map(Revision::from_log_id) == Some(revision))
            .ok_or(StoreError::Unavailable)?;
        let local = self.local;
        let mut contacted = BTreeSet::from([local.node_id]);
        let budget = self.options.renewal_freshness.min(super::RPC_TIMEOUT);
        let mut pending = FuturesUnordered::new();
        for voter in roster.voter_ids().filter(|id| *id != local.node_id) {
            let known = roster
                .get_node(&voter)
                .ok_or(StoreError::Corrupt)?
                .peer(local);
            let peer = self.routed_peer(&known);
            pending.push(async move {
                match self.rpc(&peer, Request::Voters, budget).await {
                    Ok(Response::Voters {
                        basis: Some(basis), ..
                    }) if Revision::from_log_id(basis) == revision => Some(voter),
                    _ => None,
                }
            });
        }
        while let Some(reply) = pending.next().await {
            if let Some(voter) = reply {
                contacted.insert(voter);
                if roster
                    .get_joint_config()
                    .iter()
                    .all(|list| list.intersection(&contacted).count() > list.len() / 2)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

impl SqliteStore {
    /// Ordered scopes from the locally applied configuration. The incoming
    /// scope retains its identity when the final configuration applies.
    pub async fn applied_promise_scopes(&self) -> StorageResult<Vec<PromiseScope>> {
        let local = PeerIdentity::from_marker(self.database.marker(), 1);
        self.database
            .run(move |handle| {
                let tx = &handle.connection;
                let Some(membership) = raft_state::<Membership>(tx, MEMBERSHIP)? else {
                    return Ok(Vec::new());
                };
                let state = control::control_state(tx)?;
                let configuration = control::trust_configuration(local, &membership, &state);
                scopes(&membership, &state, &configuration).ok_or(StoreError::Unavailable)
            })
            .await
    }

    /// Authority for the versioned enrolment channel. Read the scopes and
    /// their exact applied revision in one transaction.
    pub async fn promise_roster(&self) -> StorageResult<Option<(Revision, Vec<PromiseScope>)>> {
        let local = PeerIdentity::from_marker(self.database.marker(), 1);
        let Some((_, gate)) = self.database.gate() else {
            return Ok(None);
        };
        if !gate.lease_aware_membership() {
            return Ok(None);
        }
        self.database
            .run(move |handle| {
                let tx = &handle.connection;
                let Some(membership) = raft_state::<Membership>(tx, MEMBERSHIP)? else {
                    return Ok(None);
                };
                let state = control::control_state(tx)?;
                let configuration = control::trust_configuration(local, &membership, &state);
                let rows = Rows::new(
                    tx,
                    #[cfg(test)]
                    None,
                );
                if !control::trusted(&membership)
                    || !configuration
                        .voter_sets
                        .iter()
                        .any(|voters| voters.contains(&local.node_id))
                    || !eligible_roster(&configuration)
                    || (configuration.voter_sets.len() == 2 && !state.seal_required)
                    || !protected_host_failover(&rows)?
                {
                    return Ok(None);
                }
                Ok(configuration
                    .revision
                    .zip(scopes(&membership, &state, &configuration)))
            })
            .await
    }

    /// Issue against the roster verified by the channel. A contact round
    /// with all required majorities stops new minority reservations. The
    /// writer rechecks the full applied roster revision at reservation.
    pub async fn reserve_channel_promise(
        &self,
        request: PromiseRequest,
        revision: Revision,
    ) -> StorageResult<Option<PromiseRequest>> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        if request.execution.is_none() {
            return Ok(None);
        }
        let majority = lane.promise_majority(revision).await?;
        self.reserve_promise_inner(request, Some(ContactRound { revision, majority }))
            .await
    }

    /// Reserve before the local issuer can reply. Only an opted-in durable
    /// gate may authorize a promise. Success returns the exact reply inputs.
    pub async fn reserve_promise(
        &self,
        request: PromiseRequest,
    ) -> StorageResult<Option<PromiseRequest>> {
        if request.execution.is_none() {
            return Ok(None);
        }
        self.reserve_promise_inner(request, None).await
    }

    /// Exercise the pre-binding journal and seal fixtures without admitting
    /// an unbound reservation through the store API.
    #[cfg(test)]
    pub(super) async fn reserve_legacy_promise_fixture(
        &self,
        request: PromiseRequest,
    ) -> StorageResult<Option<PromiseRequest>> {
        assert!(request.execution.is_none());
        self.reserve_promise_inner(request, None).await
    }

    async fn reserve_promise_inner(
        &self,
        request: PromiseRequest,
        contact: Option<ContactRound>,
    ) -> StorageResult<Option<PromiseRequest>> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        let (local, gate) = self.database.gate().ok_or(StoreError::Unavailable)?;
        let (local, gate) = (*local, gate.clone());
        let guard = lane.authority.clone().lock_owned().await;
        let database = self.database.clone();
        let result = self
            .database
            .run(move |handle| {
                let _guard = guard;
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let mut journal = Journal::read(&tx)?;
                let result = match journal.observe(&database, gate.as_ref()) {
                    Some(now) => {
                        journal.reserve(&tx, local, gate.as_ref(), request, now, contact)?
                    }
                    None => None,
                };
                save_raft_state(&tx, KEY, &journal)?;
                tx.commit().map_err(sql_error)?;
                Ok(result)
            })
            .await?;
        #[cfg(test)]
        if result.is_some() {
            super::tests::pause(&lane.pause_promise_reply).await;
        }
        Ok(result)
    }

    /// Advance the durable promise clock before attempting a transactional
    /// drain check. Issuance can race this call, so check again in the
    /// transaction that consumes the drained scope.
    pub async fn refresh_promise_reservations(&self) -> StorageResult<()> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        let (_, gate) = self.database.gate().ok_or(StoreError::Unavailable)?;
        let gate = gate.clone();
        let guard = lane.authority.clone().lock_owned().await;
        let database = self.database.clone();
        self.database
            .run(move |handle| {
                let _guard = guard;
                refresh(&mut handle.connection, &database, gate.as_ref())
            })
            .await
    }
}
