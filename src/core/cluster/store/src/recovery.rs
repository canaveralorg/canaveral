//! Offline persistence for forced recovery. The daemon exposes no entry point.
//!
//! The singleton pledge journal belongs to one old epoch. A later
//! surrender needs a fresh journal or a journal keyed by epoch.

use crate::{
    database::{decode, encode, raft_state, sql_error, sql_index, Database, OpenMode},
    raft::{self, Entry, LogId, Membership, Payload},
    replication::{clock_rates, CommittedMaintenanceOffer, LogPosition, RenewalInstant},
    snapshot, OpenError, StoreMarker,
};
use canaveral_domain::{StorageResult, StoreError};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt, path::Path};
use uuid::Uuid;

/// One operator approval for one stable roster activation. Nodes in `fenced`
/// are those the operator attests are down. The store verifies the local cut
/// and cannot verify physical fencing or authenticate an approval.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub approval_id: Uuid,
    pub installation_id: Uuid,
    pub epoch: u64,
    pub candidate: Uuid,
    pub activation: LogPosition,
    pub voters: BTreeSet<Uuid>,
    pub fenced: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub fenced_hosts: BTreeSet<Uuid>,
}

/// The immutable result of giving up a local voter's old authority. The
/// stopped database retains the log and snapshot identified by this receipt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub local: StoreMarker,
    pub intent: Intent,
    pub last_log: LogPosition,
    pub snapshot_base: Option<LogPosition>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurrenderError {
    Open(OpenError),
    Storage(StoreError),
    InvalidCut,
    TwoOfThreeRefused,
    AlreadySurrendered,
    ReceiptMismatch,
    ConflictingReceipt,
    IncompleteSurrenders,
    MaintenanceHoldBeyondCertifiedBound,
    InvalidClockRates,
    /// No installation recovery key is registered (D124), so no approval
    /// can be authenticated. Register one while the cluster is healthy.
    RecoveryKeyUnregistered,
}

impl fmt::Display for SurrenderError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(error) => error.fmt(out),
            Self::Storage(error) => write!(out, "recovery storage failed ({error:?})"),
            Self::InvalidCut => out.write_str("approval does not match an eligible stable cut"),
            Self::TwoOfThreeRefused => out.write_str(
                "recovery after losing two of three voters is refused: the survivor does not intersect every write majority",
            ),
            Self::ReceiptMismatch => out.write_str("surrender receipt does not match the recovery intent or survivor set"),
            Self::ConflictingReceipt => out.write_str("survivor already supplied a different surrender receipt"),
            Self::IncompleteSurrenders => out.write_str("surrender receipts are missing for one or more survivors"),
            Self::MaintenanceHoldBeyondCertifiedBound => out.write_str("possibly live maintenance hold exceeds the certified clock-loss bound and has an unfenced host"),
            Self::InvalidClockRates => out.write_str("invalid recovery clock rates"),
            Self::AlreadySurrendered => out.write_str("store has surrendered to another approval"),
            Self::RecoveryKeyUnregistered => out.write_str(
                "recovery by approval is refused: no installation recovery key is registered; create one with `canaveral recovery-key create` while the cluster is healthy",
            ),
        }
    }
}

impl std::error::Error for SurrenderError {}

/// Select the source of the complete frozen log and its snapshot base.
/// The caller supplies authenticated durable receipts for the approved intent.
/// Equal log IDs select the lowest survivor node ID.
pub fn select_frozen_log<'a>(
    intent: &Intent,
    receipts: &'a [Receipt],
) -> Result<&'a Receipt, SurrenderError> {
    validate_cut(intent)?;
    let mut missing: BTreeSet<_> = intent.voters.difference(&intent.fenced).copied().collect();
    for receipt in receipts {
        if receipt.intent != *intent
            || receipt.local.installation_id != intent.installation_id
            || receipt.local.epoch != intent.epoch
            || !valid_frontier(receipt)
            || !missing.remove(&receipt.local.node_id)
        {
            return Err(SurrenderError::ReceiptMismatch);
        }
    }
    if !missing.is_empty() {
        return Err(SurrenderError::IncompleteSurrenders);
    }
    receipts
        .iter()
        .max_by_key(|receipt| {
            (
                log_key(receipt.last_log),
                std::cmp::Reverse(receipt.local.node_id),
            )
        })
        .ok_or(SurrenderError::IncompleteSurrenders)
}

/// Qualified timing limits for the recovery node and old execution hosts.
/// All waits use conservative elapsed time, with clock allowances included.
#[derive(Clone, Copy, Debug)]
pub struct RecoveryTiming {
    pub ordinary_wait_ns: u64,
    /// Maximum certified hold measured on the recovery clock.
    pub certified_hold_ns: u64,
    pub slow_host_ppm: u32,
    pub fast_controller_ppm: u32,
    /// Certified stop allowance measured on the recovery clock.
    pub maintenance_stop_tail_ns: u64,
}

/// In-process drain evidence. Recreating it after a crash starts a fresh wait.
#[derive(Clone, Debug)]
pub struct RecoveryWait {
    selected: Receipt,
    wait_ns: u64,
    anchor: Option<RenewalInstant>,
    last: Option<RenewalInstant>,
}

impl RecoveryWait {
    pub fn selected(&self) -> &Receipt {
        &self.selected
    }

    /// Supply successive qualified, suspend-counting samples. Supply None
    /// whenever continuity is uncertain, even if the origin might be reused.
    pub fn observe(&mut self, now: Option<RenewalInstant>) -> bool {
        let now = now.filter(|sample| {
            !sample.origin.is_nil()
                && self.last.is_none_or(|last| {
                    last.origin != sample.origin || last.elapsed_nanos <= sample.elapsed_nanos
                })
        });
        if let Some(now) = now {
            if self.anchor.is_none_or(|anchor| anchor.origin != now.origin) {
                self.anchor = Some(now);
            }
            self.last = Some(now);
        } else {
            // Catching up to the high-water mark cannot count toward the wait.
            self.anchor = None;
        }
        self.anchor
            .zip(now)
            .is_some_and(|(anchor, now)| now.elapsed_nanos - anchor.elapsed_nanos >= self.wait_ns)
    }
}

/// Derive the drain from a replayed frozen image. The conservative age is a
/// certified lower bound since the selected log was frozen. Without evidence
/// of continuity from that cut, pass zero.
fn plan_wait(
    selected: Receipt,
    offers: &[CommittedMaintenanceOffer],
    timing: RecoveryTiming,
    conservative_age_ns: u64,
) -> Result<RecoveryWait, SurrenderError> {
    let (slow, fast) = clock_rates(timing.slow_host_ppm, timing.fast_controller_ppm)
        .ok_or(SurrenderError::InvalidClockRates)?;
    let mut wait_ns = timing.ordinary_wait_ns;
    for offer in offers {
        // TODO(proof 10 activation): restrict the hold to durably activated
        // hosts when the frozen image can establish which hosts installed it.
        let hold = (u128::from(offer.proposal.duration_ns) * fast).div_ceil(slow);
        let through_tail = hold + u128::from(timing.maintenance_stop_tail_ns);
        if through_tail <= u128::from(conservative_age_ns) {
            continue;
        }
        if hold > u128::from(timing.certified_hold_ns) {
            if offer.proposal.hosts.iter().all(|requests| {
                let host = &requests.host.node_id;
                selected.intent.fenced.contains(host) || selected.intent.fenced_hosts.contains(host)
            }) {
                continue;
            }
            return Err(SurrenderError::MaintenanceHoldBeyondCertifiedBound);
        }
        // Keep the full hold for a possibly live offer. A clock fault must
        // never preserve a partial credit from the previous clock.
        let through_tail = u64::try_from(through_tail)
            .map_err(|_| SurrenderError::MaintenanceHoldBeyondCertifiedBound)?;
        wait_ns = wait_ns.max(through_tail);
    }
    Ok(RecoveryWait {
        selected,
        wait_ns,
        anchor: None,
        last: None,
    })
}

mod seed;
pub use seed::{prepare_seed, PreparedSeed, ReplayGate, SeedReceipt};

fn log_key(position: LogPosition) -> (u64, Uuid, u64) {
    (position.term, position.leader, position.index)
}

fn valid_frontier(receipt: &Receipt) -> bool {
    receipt
        .snapshot_base
        .is_none_or(|base| log_key(base) <= log_key(receipt.last_log))
}

/// Persist the locally authenticated operator approval and give up old-epoch authority.
/// The caller must have stopped its Raft store and verified the operator
/// approval before calling. The receipt is returned after a FULL commit.
pub async fn surrender(
    path: impl AsRef<Path>,
    local: StoreMarker,
    intent: Intent,
) -> Result<Receipt, SurrenderError> {
    with_journal(path, local, move |db| persist(db, local, intent, false)).await
}

/// Acknowledge the candidate's authenticated durable self-pledge. The caller
/// must authenticate the candidate's identity and obtain the receipt from its
/// durable journal. The old Raft store must already be stopped.
pub async fn acknowledge(
    path: impl AsRef<Path>,
    local: StoreMarker,
    authenticated_candidate: StoreMarker,
    proof: Receipt,
) -> Result<Receipt, SurrenderError> {
    if proof.local != authenticated_candidate
        || proof.local.node_id != proof.intent.candidate
        || proof.local.installation_id != proof.intent.installation_id
        || proof.local.epoch != proof.intent.epoch
        || proof.local.node_id == local.node_id
        || !valid_frontier(&proof)
    {
        return Err(SurrenderError::ReceiptMismatch);
    }
    with_journal(path, local, move |db| {
        persist(db, local, proof.intent, true)
    })
    .await
}

/// Validate and durably retain the other survivor's authenticated receipt.
/// Returns all recorded receipts, including the candidate's self-pledge.
/// Replaying the same receipt returns the same set after restart.
/// The pair is the complete set for two survivors of four. A lone
/// survivor of two already has its complete set after self-surrender.
pub async fn record_receipt(
    path: impl AsRef<Path>,
    local: StoreMarker,
    authenticated_survivor: StoreMarker,
    receipt: Receipt,
) -> Result<[Receipt; 2], SurrenderError> {
    if authenticated_survivor != receipt.local || local.node_id == receipt.local.node_id {
        return Err(SurrenderError::ReceiptMismatch);
    }
    with_journal(path, local, move |db| {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let Some(Journal {
            receipt: own,
            peer: previous,
            ..
        }) = read_journal(&tx, local)?
        else {
            return Ok(Err(SurrenderError::ReceiptMismatch));
        };
        if own.intent.candidate != local.node_id {
            return Ok(Err(SurrenderError::ReceiptMismatch));
        }
        let receipts = [own, receipt];
        if let Err(error) = select_frozen_log(&receipts[0].intent, &receipts) {
            return Ok(Err(error));
        }
        match previous {
            Some(previous) if previous != receipts[1] => {
                return Ok(Err(SurrenderError::ConflictingReceipt));
            }
            Some(_) => {}
            None => {
                tx.execute(
                    "UPDATE recovery_surrender SET peer_receipt = ?1 WHERE singleton = 1",
                    [encode(&receipts[1])?],
                )
                .map_err(sql_error)?;
            }
        }
        tx.commit().map_err(sql_error)?;
        Ok(Ok(receipts))
    })
    .await
}

/// Load a candidate's complete durable receipt set after restart.
pub async fn collected_receipts(
    path: impl AsRef<Path>,
    local: StoreMarker,
) -> Result<Vec<Receipt>, SurrenderError> {
    with_journal(path, local, move |db| {
        let Some(Journal { receipt, peer, .. }) = read_journal(db, local)? else {
            return Ok(Err(SurrenderError::IncompleteSurrenders));
        };
        if receipt.intent.candidate != local.node_id {
            return Ok(Err(SurrenderError::ReceiptMismatch));
        }
        let mut receipts = vec![receipt];
        receipts.extend(peer);
        if let Err(error) = select_frozen_log(&receipts[0].intent, &receipts) {
            return Ok(Err(error));
        }
        Ok(Ok(receipts))
    })
    .await
}

async fn with_journal<T: Send + 'static>(
    path: impl AsRef<Path>,
    local: StoreMarker,
    operation: impl FnOnce(&mut Connection) -> StorageResult<Result<T, SurrenderError>> + Send + 'static,
) -> Result<T, SurrenderError> {
    let path = path.as_ref().to_owned();
    let db =
        tokio::task::spawn_blocking(move || Database::open(path, OpenMode::Recovery(local), true))
            .await
            .map_err(|_| SurrenderError::Storage(StoreError::Unavailable))?
            .map_err(SurrenderError::Open)?;
    let result = db
        .run(move |handle| operation(&mut handle.connection))
        .await;
    db.close().await.map_err(SurrenderError::Storage)?;
    result.map_err(SurrenderError::Storage)?
}

pub(crate) fn has_surrendered(db: &Connection) -> StorageResult<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_surrender)",
        [],
        |row| row.get(0),
    )
    .map_err(sql_error)
}

struct Journal {
    receipt: Receipt,
    peer: Option<Receipt>,
    // The future seed transaction must set this together with its durable seed.
    seeded: bool,
}

fn read_journal(db: &Connection, local: StoreMarker) -> StorageResult<Option<Journal>> {
    let row = db
        .query_row(
            "SELECT receipt, peer_receipt, seeded FROM recovery_surrender WHERE singleton = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Option<Vec<u8>>>(1)?,
                    row.get(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    row.map(|(bytes, peer, seeded)| {
        let receipt: Receipt = decode(&bytes)?;
        if receipt.local != local {
            return Err(StoreError::Corrupt);
        }
        Ok(Journal {
            receipt,
            peer: peer.as_deref().map(decode).transpose()?,
            seeded,
        })
    })
    .transpose()
}

fn persist(
    db: &mut Connection,
    local: StoreMarker,
    intent: Intent,
    has_candidate_proof: bool,
) -> StorageResult<Result<Receipt, SurrenderError>> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    // D124: an approval can only be authenticated with a registered key.
    if local_public_key(&tx)?.is_none() {
        return Ok(Err(SurrenderError::RecoveryKeyUnregistered));
    }
    if let Some(Journal {
        mut receipt,
        peer,
        seeded,
    }) = read_journal(&tx, local)?
    {
        if receipt.intent == intent {
            return Ok(Ok(receipt));
        }
        // D120: compare the manifest with only the candidate and approval
        // identity replaced. Keeping the same frozen frontier is mandatory.
        let mut target = receipt.intent.clone();
        target.candidate = intent.candidate;
        target.approval_id = intent.approval_id;
        if !has_candidate_proof
            || receipt.intent.candidate != local.node_id
            || intent.candidate >= local.node_id
            || target != intent
            || peer.is_some()
            || seeded
        {
            return Ok(Err(SurrenderError::AlreadySurrendered));
        }
        if let Err(error) = validate_cut(&intent) {
            return Ok(Err(error));
        }
        receipt.intent = intent;
        tx.execute(
            "UPDATE recovery_surrender SET receipt = ?1 WHERE singleton = 1",
            [encode(&receipt)?],
        )
        .map_err(sql_error)?;
        tx.commit().map_err(sql_error)?;
        return Ok(Ok(receipt));
    }
    let last = match eligible_frontier(&tx, local, &intent)? {
        Ok(last) => last,
        Err(error) => return Ok(Err(error)),
    };
    if intent.candidate != local.node_id && !has_candidate_proof {
        return Ok(Err(SurrenderError::ReceiptMismatch));
    }
    let snapshot_base = raft_state::<snapshot::Meta>(&tx, snapshot::SNAPSHOT_META)?
        .map(|meta| meta.last_log_id.ok_or(StoreError::Corrupt))
        .transpose()?;
    let receipt = Receipt {
        local,
        intent,
        last_log: LogPosition::from_log_id(&last),
        snapshot_base: snapshot_base.as_ref().map(LogPosition::from_log_id),
    };
    if !valid_frontier(&receipt) {
        return Err(StoreError::Corrupt);
    }
    tx.execute(
        "INSERT INTO recovery_surrender (singleton, receipt) VALUES (1, ?1)",
        [encode(&receipt)?],
    )
    .map_err(sql_error)?;
    tx.commit().map_err(sql_error)?;
    Ok(Ok(receipt))
}

fn validate_cut(intent: &Intent) -> Result<(), SurrenderError> {
    if intent.approval_id.is_nil()
        || !intent.fenced.is_subset(&intent.voters)
        || !intent.fenced_hosts.is_disjoint(&intent.voters)
        || intent.fenced_hosts.contains(&Uuid::nil())
        || !intent.voters.contains(&intent.candidate)
        || intent.fenced.contains(&intent.candidate)
    {
        return Err(SurrenderError::InvalidCut);
    }
    match (intent.voters.len(), intent.fenced.len()) {
        (2, 1) | (4, 2) => Ok(()),
        // D119: the sole survivor does not intersect every write majority.
        (3, 2) => Err(SurrenderError::TwoOfThreeRefused),
        _ => Err(SurrenderError::InvalidCut),
    }
}

fn eligible_frontier(
    db: &Connection,
    local: StoreMarker,
    intent: &Intent,
) -> StorageResult<Result<LogId, SurrenderError>> {
    if intent.installation_id != local.installation_id
        || intent.epoch != local.epoch
        || !intent.voters.contains(&local.node_id)
        || intent.fenced.contains(&local.node_id)
    {
        return Ok(Err(SurrenderError::InvalidCut));
    }
    let membership: Option<Membership> = raft_state(db, raft::MEMBERSHIP)?;
    let Some(membership) = membership else {
        return Ok(Err(SurrenderError::InvalidCut));
    };
    if membership.get_joint_config().as_slice() != std::slice::from_ref(&intent.voters)
        || membership.log_id().as_ref().map(LogPosition::from_log_id) != Some(intent.activation)
    {
        return Ok(Err(SurrenderError::InvalidCut));
    }
    if let Err(error) = validate_cut(intent) {
        return Ok(Err(error));
    }
    let mut last = raft::last_applied(db)?.ok_or(StoreError::Corrupt)?;
    let mut statement = db
        .prepare("SELECT position, entry FROM raft_log WHERE position > ?1 ORDER BY position")
        .map_err(sql_error)?;
    let mut rows = statement
        .query([sql_index(last.index)?])
        .map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let position: i64 = row.get(0).map_err(sql_error)?;
        let bytes: Vec<u8> = row.get(1).map_err(sql_error)?;
        let entry: Entry = decode(&bytes)?;
        if sql_index(entry.log_id.index)? != position
            || last.index.checked_add(1) != Some(entry.log_id.index)
        {
            return Err(StoreError::Corrupt);
        }
        if matches!(
            entry.payload,
            Payload::Membership(_) | Payload::Control(..) | Payload::ControlProposal(_)
        ) {
            return Ok(Err(SurrenderError::InvalidCut));
        }
        last = entry.log_id;
    }
    Ok(Ok(last))
}

#[cfg(test)]
mod tests;

/// The installation recovery public key as this node last applied it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalRecoveryKey {
    pub public_key: [u8; 32],
    pub revision: u64,
}

/// Read the applied recovery public key from the stopped local store,
/// without Raft or quorum. `None` before an operator registers a key.
pub async fn local_recovery_key(
    path: impl AsRef<Path>,
    local: StoreMarker,
) -> Result<Option<LocalRecoveryKey>, SurrenderError> {
    with_journal(path, local, |db| Ok(Ok(local_public_key(db)?))).await
}

pub(crate) fn local_public_key(db: &Connection) -> StorageResult<Option<LocalRecoveryKey>> {
    db.query_row(
        "SELECT public_key, revision FROM recovery_public_key WHERE singleton = 1",
        [],
        |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)),
    )
    .optional()
    .map_err(sql_error)?
    .map(|(key, revision)| {
        Ok(LocalRecoveryKey {
            public_key: key.try_into().map_err(|_| StoreError::Corrupt)?,
            revision: u64::try_from(revision).map_err(|_| StoreError::Corrupt)?,
        })
    })
    .transpose()
}

/// Keep the local copy in step with the applied record in the same
/// transaction. Called for every write of the recovery key record.
pub(crate) fn mirror_public_key(
    db: &Connection,
    record: &canaveral_domain::persistence::Record,
) -> StorageResult<()> {
    use canaveral_domain::persistence::Record;
    match record {
        Record::Pruned => db
            .execute("DELETE FROM recovery_public_key", [])
            .map(|_| ()),
        Record::RecoveryKey(key) => db
            .execute(
                "INSERT INTO recovery_public_key (singleton, public_key, revision)
                 VALUES (1, ?1, ?2)
                 ON CONFLICT (singleton) DO UPDATE
                 SET public_key = excluded.public_key, revision = excluded.revision",
                rusqlite::params![key.public_key.as_slice(), sql_index(key.revision)?],
            )
            .map(|_| ()),
        _ => return Err(StoreError::Corrupt),
    }
    .map_err(sql_error)
}
