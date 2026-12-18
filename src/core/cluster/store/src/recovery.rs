//! Offline persistence for forced recovery. The daemon exposes no entry point.
//!
//! Schema 51 has a singleton pledge journal without an epoch key. Before a
//! later epoch can surrender, conversion must replace the database or the
//! journal must be keyed by epoch.

use crate::{
    database::{decode, encode, raft_state, sql_error, sql_index, Database, OpenMode},
    raft::{self, Entry, LogId, Membership, Payload},
    replication::LogPosition,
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
    IncompleteSurrenders,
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
            Self::IncompleteSurrenders => out.write_str("surrender receipts are missing for one or more survivors"),
            Self::AlreadySurrendered => out.write_str("store has surrendered to another approval"),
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
            let LogPosition {
                term,
                leader,
                index,
            } = receipt.last_log;
            (
                term,
                leader,
                index,
                std::cmp::Reverse(receipt.local.node_id),
            )
        })
        .ok_or(SurrenderError::IncompleteSurrenders)
}

/// Give up the local old-epoch authority under the store ownership lock.
/// The caller must have stopped its Raft store and verified the operator
/// approval before calling. The receipt is returned after a FULL commit.
pub async fn surrender(
    path: impl AsRef<Path>,
    local: StoreMarker,
    intent: Intent,
) -> Result<Receipt, SurrenderError> {
    let path = path.as_ref().to_owned();
    let db =
        tokio::task::spawn_blocking(move || Database::open(path, OpenMode::Recovery(local), true))
            .await
            .map_err(|_| SurrenderError::Storage(StoreError::Unavailable))?
            .map_err(SurrenderError::Open)?;
    let result = db
        .run(move |handle| persist(&mut handle.connection, local, intent))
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

fn persist(
    db: &mut Connection,
    local: StoreMarker,
    intent: Intent,
) -> StorageResult<Result<Receipt, SurrenderError>> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    let existing: Option<Vec<u8>> = tx
        .query_row(
            "SELECT receipt FROM recovery_surrender WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    if let Some(bytes) = existing {
        let receipt: Receipt = decode(&bytes)?;
        if receipt.local != local {
            return Err(StoreError::Corrupt);
        }
        return Ok(if receipt.intent == intent {
            Ok(receipt)
        } else {
            Err(SurrenderError::AlreadySurrendered)
        });
    }
    let last = match eligible_frontier(&tx, local, &intent)? {
        Ok(last) => last,
        Err(error) => return Ok(Err(error)),
    };
    let snapshot_base = raft_state::<snapshot::Meta>(&tx, snapshot::SNAPSHOT_META)?
        .map(|meta| meta.last_log_id.ok_or(StoreError::Corrupt))
        .transpose()?;
    let receipt = Receipt {
        local,
        intent,
        last_log: LogPosition::from_log_id(&last),
        snapshot_base: snapshot_base.as_ref().map(LogPosition::from_log_id),
    };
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
