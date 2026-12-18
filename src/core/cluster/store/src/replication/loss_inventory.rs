//! Local, fixed-epoch drain checks for a classified loss append.
use super::{renewal, ConsensusGate, LogPosition, LossAdmission, RenewalCutoff, RenewalInstant};
use crate::database::{decode, encode, sql_error};
use canaveral_domain::{Command, ErrorCode, StorageResult, LEASE_DURATION_NS};
use rusqlite::{Connection, OptionalExtension};
use uuid::Uuid;

/// Bounds supplied by the deployment for one execution. Rates are parts per
/// million of real time. Include wake error and timer quantization in the
/// controller allowance. This type does not establish platform eligibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LossTiming {
    pub slow_host_ppm: u32,
    pub fast_controller_ppm: u32,
    pub stop_host_ns: u64,
    pub lost_host_ns: u64,
    pub initiation_real_ns: u64,
    pub controller_error_ns: u64,
    /// Deployment policy floor for declaring loss.
    pub minimum_wait_ns: u64,
}

// Shared qualification bounds for loss and recovery waits.
pub(crate) fn clock_rates(slow_host_ppm: u32, fast_controller_ppm: u32) -> Option<(u128, u128)> {
    let slow = u128::from(slow_host_ppm);
    let fast = u128::from(fast_controller_ppm);
    ((1..=1_000_000).contains(&slow) && fast >= 1_000_000).then_some((slow, fast))
}

impl LossTiming {
    pub(super) fn wait_ns(self) -> Option<u64> {
        self.hold_ns(LEASE_DURATION_NS)
            .map(|bound| bound.max(self.minimum_wait_ns))
    }

    pub(super) fn hold_ns(self, duration_nanos: u64) -> Option<u64> {
        const NOMINAL: u128 = 1_000_000;
        let (a, b) = clock_rates(self.slow_host_ppm, self.fast_controller_ppm)?;
        if self.stop_host_ns == 0 || duration_nanos == 0 {
            return None;
        }
        // ceil(b/a * (D + S + lost) + b * L + E). With a <= 10^6,
        // b < 2^32 and u64 times the combined numerator fits in u128.
        let host = u128::from(duration_nanos)
            + u128::from(self.stop_host_ns)
            + u128::from(self.lost_host_ns);
        let scaled = b * (host * NOMINAL + a * u128::from(self.initiation_real_ns));
        u64::try_from(scaled.div_ceil(a * NOMINAL))
            .ok()?
            .checked_add(self.controller_error_ns)
    }
}

// The durable global floor protects restart. The writer only needs more
// precise local samples for grants applied AFTER this leadership anchor.
// The TEMP projection participates in apply rollback and lasts for exactly
// this connection. Startup and snapshot installation discard the anchor.
pub(super) fn install(tx: &Connection) -> StorageResult<()> {
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS loss_cutoffs (
            execution BLOB PRIMARY KEY, sample BLOB NOT NULL
         ) WITHOUT ROWID;
         DELETE FROM temp.loss_cutoffs;
         CREATE TEMP TABLE IF NOT EXISTS loss_reconfirm (
            position INTEGER PRIMARY KEY, sample BLOB NOT NULL
         );
         DELETE FROM temp.loss_reconfirm;",
    )
    .map_err(sql_error)
}

pub(super) fn inert_position(
    rows: &crate::records::Rows<'_>,
    canaveral_domain::Command::V2(body): &Command,
) -> StorageResult<Option<i64>> {
    let canaveral_domain::Mutation::DeclareProtectedHostLost {
        node,
        close_authority: true,
        ..
    } = body.mutation
    else {
        return Ok(None);
    };
    canaveral_domain::persistence::protected_host_loss(rows, node)?
        .filter(|loss| !loss.closes_authority())
        .map(|loss| crate::database::sql_index(loss.confirmation.index))
        .transpose()
}

pub(super) fn start_reconfirmation(
    tx: &Connection,
    position: i64,
    now: RenewalInstant,
) -> StorageResult<()> {
    tx.execute(
        "INSERT INTO temp.loss_reconfirm VALUES (?1, ?2) ON CONFLICT(position) DO NOTHING",
        rusqlite::params![position, encode(&now)?],
    )
    .map_err(sql_error)?;
    Ok(())
}

pub(super) fn reconfirmation(
    tx: &Connection,
    position: i64,
) -> StorageResult<Option<RenewalInstant>> {
    let sample: Option<Vec<u8>> = tx
        .query_row(
            "SELECT sample FROM temp.loss_reconfirm WHERE position = ?1",
            [position],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    sample.as_deref().map(decode).transpose()
}

pub(super) fn record(
    tx: &Connection,
    execution: Uuid,
    through: LogPosition,
    at: Option<RenewalInstant>,
) -> StorageResult<()> {
    if super::loss_history::anchor(tx)?.is_none() {
        return Ok(());
    }
    let Some(at) = at else {
        return super::loss_history::save_anchor(tx, None);
    };
    tx.execute(
        "INSERT INTO temp.loss_cutoffs VALUES (?1, ?2)
         ON CONFLICT(execution) DO UPDATE SET sample = excluded.sample",
        rusqlite::params![
            execution.as_bytes(),
            encode(&RenewalCutoff { through, at })?
        ],
    )
    .map_err(sql_error)?;
    Ok(())
}

fn cutoff(tx: &Connection, execution: Uuid) -> StorageResult<Option<RenewalCutoff>> {
    let bytes: Option<Vec<u8>> = tx
        .query_row(
            "SELECT sample FROM temp.loss_cutoffs WHERE execution = ?1",
            [execution.as_bytes()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    bytes.as_deref().map(decode).transpose()
}

pub(super) fn drained(
    tx: &Connection,
    rows: &crate::records::Rows<'_>,
    gate: &dyn ConsensusGate,
    loss: &LossAdmission<'_>,
    command: &Command,
) -> StorageResult<bool> {
    rows.visit_lease_inventory(|ledger| {
        let admission = ledger.admission();
        let run = admission.execution;
        if run.node.node_id != loss.subject.node_id {
            return Ok(true);
        }
        if run.node.incarnation != loss.subject.incarnation {
            if ledger.retired() {
                return Ok(true);
            }
            return Ok(false);
        }
        if run.installation_id != loss.assigned.installation_id || run.epoch != loss.assigned.epoch
        {
            return Ok(false);
        }
        let local = cutoff(tx, run.execution_generation)?;
        let mut start = loss.installation.elapsed_nanos;
        if let Some(sample) = local {
            if !ledger.renewed() || sample.at.origin != loss.sampled_at.origin {
                return Ok(false);
            }
            start = start.max(sample.at.elapsed_nanos);
        }
        let Some(elapsed) = loss.sampled_at.elapsed_nanos.checked_sub(start) else {
            return Ok(false);
        };
        if ledger.renewed() {
            let Some(cutoff) = loss.grant_cutoff else {
                return Ok(false);
            };
            // Retirement removes the keyed receipt but preserves the floor.
            if !ledger.retired() {
                let Some((at, request, term)) =
                    renewal::protected_grant(tx, run.execution_generation)?
                else {
                    return Ok(false);
                };
                if at.index > cutoff.through.index
                    || local.is_some_and(|c| c.through != at)
                    || (at.index == cutoff.through.index && at != cutoff.through)
                    || request.execution != run
                    || request.duration_nanos != LEASE_DURATION_NS
                    || !matches!(
                        ledger.record(&request, term)?,
                        Err(ErrorCode::AlreadyExists)
                    )
                {
                    return Ok(false);
                }
            }
        }
        let wait = gate
            .loss_timing(command, &admission, rows)?
            .and_then(LossTiming::wait_ns);
        if wait.is_none_or(|bound| elapsed < bound) {
            return Ok(false);
        }
        Ok(true)
    })
}
