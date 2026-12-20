use super::*;
use crate::{
    database::save_raft_state,
    raft::Backend,
    replication::{
        ConsensusGate, GateState, LeaderCommandAuthority, LossApplyEvidence, LossSubject,
        PeerIdentity,
    },
};
use canaveral_domain::{
    persistence::{Record, RecordKey},
    Command, Outcome,
};
use openraft::storage::RaftStateMachine;
use std::io;
use std::{io::Read, path::PathBuf, sync::Arc};

pub(super) const SEED: &str = "recovery_seed";
const CHUNK_BYTES: usize = 1024 * 1024;

/// Apply policy for the selected replica. Used without a network, live Raft
/// instance, responders, or signer.
pub struct ReplayGate {
    pub selected: PeerIdentity,
    pub policy: Arc<dyn ConsensusGate>,
}

/// Forward replay policy while leaving live signing hooks at their unsigned defaults.
pub(super) struct UnsignedReplayGate(pub(super) Arc<dyn ConsensusGate>);

impl ConsensusGate for UnsignedReplayGate {
    fn lease_aware_membership(&self) -> bool {
        self.0.lease_aware_membership()
    }

    fn requires_durable_admission(&self) -> bool {
        self.0.requires_durable_admission()
    }

    fn requires_leader_proof(&self, command: &Command) -> bool {
        self.0.requires_leader_proof(command)
    }

    fn apply_leader_command(
        &self,
        authority: LeaderCommandAuthority,
        position: LogPosition,
        command: &Command,
        outcome: &Outcome,
        state: &mut GateState<'_>,
    ) -> io::Result<()> {
        self.0
            .apply_leader_command(authority, position, command, outcome, state)
    }

    fn loss_subject(&self, command: &Command) -> Option<LossSubject> {
        self.0.loss_subject(command)
    }

    fn validate_loss_target(
        &self,
        subject: LossSubject,
        command: &Command,
        rows: &dyn canaveral_domain::persistence::Reader,
    ) -> bool {
        self.0.validate_loss_target(subject, command, rows)
    }

    fn apply_loss_command(
        &self,
        evidence: &LossApplyEvidence,
        command: &Command,
        transaction: &mut dyn canaveral_domain::persistence::Transaction,
    ) -> canaveral_domain::StorageResult<Option<Outcome>> {
        self.0.apply_loss_command(evidence, command, transaction)
    }

    fn lookup_loss_outcome(
        &self,
        command: &Command,
        rows: &dyn canaveral_domain::persistence::Reader,
    ) -> canaveral_domain::StorageResult<Option<Outcome>> {
        self.0.lookup_loss_outcome(command, rows)
    }

    fn is_renewal(&self, command: &Command) -> bool {
        self.0.is_renewal(command)
    }

    fn renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        self.0.renewal_execution_key(command)
    }

    fn retired_renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        self.0.retired_renewal_execution_key(command)
    }

    fn renewal_clock(&self) -> Option<RenewalInstant> {
        self.0.renewal_clock()
    }

    fn requires_single_voter(&self, command: &Command) -> bool {
        self.0.requires_single_voter(command)
    }

    fn sign_membership_seal(&self, _message: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SeedReceipt {
    pub selected: Receipt,
    pub epoch: u64,
    /// The node ID the recovery epoch boots under: always the approved
    /// candidate, even when another survivor supplied the selected image
    /// (D123). The staged image keeps the selected survivor's identity
    /// until [`super::publish`] rewrites it.
    pub boot_node_id: Uuid,
    pub chunks: u64,
}

/// A private replay image. Dropping it leaves the old stores surrendered
/// and a retry must drain again.
pub struct PreparedSeed {
    candidate_path: PathBuf,
    candidate: StoreMarker,
    wait: RecoveryWait,
    _directory: tempfile::TempDir,
    image: PathBuf,
}

/// Read the candidate's complete durable surrender set, verify the selected
/// frozen store, and replay its materialized snapshot base and log suffix
/// into a private image before taking any elapsed-time credit. The caller
/// supplies a certified lower bound on the age of the selected frozen cut,
/// or zero when it has no such proof.
pub async fn prepare_seed(
    candidate_path: impl AsRef<Path>,
    candidate: StoreMarker,
    selected_path: impl AsRef<Path>,
    gate: ReplayGate,
    timing: RecoveryTiming,
    conservative_frozen_age_ns: u64,
) -> Result<PreparedSeed, SurrenderError> {
    let candidate_path = candidate_path.as_ref().to_owned();
    let receipts = collected_receipts(&candidate_path, candidate).await?;
    let selected = select_frozen_log(&receipts[0].intent, &receipts)?.clone();
    if gate.selected.node_id != selected.local.node_id
        || gate.selected.installation_id != selected.local.installation_id
        || gate.selected.epoch != selected.local.epoch
    {
        return Err(SurrenderError::ReceiptMismatch);
    }
    let directory = tempfile::tempdir().map_err(|_| unavailable())?;
    let image = directory.path().join("seed.db");
    let copy = image.clone();
    let expected = selected.clone();
    with_journal(selected_path, selected.local, move |db| {
        if read_journal(db, expected.local)?.map(|journal| journal.receipt)
            != Some(expected.clone())
            || eligible_frontier(db, expected.local, &expected.intent)?
                .map(|id| LogPosition::from_log_id(&id))
                != Ok(expected.last_log)
            || raft_state::<snapshot::Meta>(db, snapshot::SNAPSHOT_META)?
                .and_then(|meta| meta.last_log_id)
                .as_ref()
                .map(LogPosition::from_log_id)
                != expected.snapshot_base
        {
            return Ok(Err(SurrenderError::ReceiptMismatch));
        }
        db.execute(
            "VACUUM INTO ?1",
            [copy.to_str().ok_or(StoreError::Unavailable)?],
        )
        .map_err(sql_error)?;
        Ok(Ok(()))
    })
    .await?;

    let path = image.clone();
    let marker = selected.local;
    let db =
        tokio::task::spawn_blocking(move || Database::open(path, OpenMode::Recovery(marker), true))
            .await
            .map_err(|_| unavailable())?
            .map_err(SurrenderError::Open)?;
    db.set_gate(gate.selected, Arc::new(UnsignedReplayGate(gate.policy)));
    let result = replay(&db).await;
    db.close().await.map_err(SurrenderError::Storage)?;
    let offers = result?;
    let wait = plan_wait(selected, &offers, timing, conservative_frozen_age_ns)?;
    Ok(PreparedSeed {
        candidate_path,
        candidate,
        wait,
        _directory: directory,
        image,
    })
}

async fn replay(db: &Database) -> Result<Vec<CommittedMaintenanceOffer>, SurrenderError> {
    let entries = db
        .run(|handle| {
            let tx = &handle.connection;
            let applied = raft::last_applied(tx)?.ok_or(StoreError::Corrupt)?;
            let mut query = tx
                .prepare("SELECT entry FROM raft_log WHERE position > ?1 ORDER BY position")
                .map_err(sql_error)?;
            let rows = query
                .query_map([sql_index(applied.index)?], |row| row.get::<_, Vec<u8>>(0))
                .map_err(sql_error)?;
            rows.map(|row| decode::<Entry>(&row.map_err(sql_error)?))
                .collect::<StorageResult<Vec<_>>>()
        })
        .await
        .map_err(SurrenderError::Storage)?;
    Backend(db.clone())
        .apply(futures_util::stream::iter(
            entries.into_iter().map(|entry| Ok((entry, None))),
        ))
        .await
        .map_err(|_| unavailable())?;
    db.run(|handle| {
        let control = crate::replication::control_state(&handle.connection)?;
        let mut offers = control.prior_maintenance_offers;
        offers.extend(control.maintenance_offer);
        Ok(offers)
    })
    .await
    .map_err(SurrenderError::Storage)
}

impl PreparedSeed {
    /// Feed qualified clock observations until the full drain has passed.
    /// The sample used for this call is checked again for continuity before
    /// writing the seed. Returns None while waiting.
    pub async fn journal(
        &mut self,
        now: Option<RenewalInstant>,
    ) -> Result<Option<SeedReceipt>, SurrenderError> {
        let candidate = self.candidate;
        let selected = self.wait.selected().clone();
        let image = self.image.clone();
        let epoch = candidate.epoch.checked_add(1).ok_or_else(unavailable)?;
        let mut wait = self.wait.clone();
        let result = with_journal(&self.candidate_path, candidate, move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql_error)?;
            let Some(journal) = read_journal(&tx, candidate)? else {
                return Ok(Err(SurrenderError::IncompleteSurrenders));
            };
            let mut receipts = vec![journal.receipt];
            receipts.extend(journal.peer);
            if select_frozen_log(&selected.intent, &receipts) != Ok(&selected) {
                return Ok(Err(SurrenderError::ReceiptMismatch));
            }
            if journal.seeded {
                let prior: SeedReceipt = raft_state(&tx, SEED)?.ok_or(StoreError::Corrupt)?;
                if prior.selected != selected
                    || prior.epoch != epoch
                    || prior.boot_node_id != candidate.node_id
                {
                    return Err(StoreError::Corrupt);
                }
                return Ok(Ok((Some(prior), wait)));
            }

            if !wait.observe(now) {
                return Ok(Ok((None, wait)));
            }

            // The staged database remains surrendered. Its old snapshot,
            // log, and applied data are retained as replay evidence.
            let mut staged = Connection::open(&image).map_err(sql_error)?;
            staged
                .pragma_update(None, "journal_mode", "DELETE")
                .map_err(sql_error)?;
            let update = staged.transaction().map_err(sql_error)?;
            // A retry can copy a prior seed journal. Keep it out of the image.
            update
                .execute("DELETE FROM recovery_seed_chunks", [])
                .map_err(sql_error)?;
            update
                .execute("DELETE FROM raft_state WHERE key = ?1", [SEED])
                .map_err(sql_error)?;
            update
                .execute("UPDATE recovery_surrender SET seeded = 0", [])
                .map_err(sql_error)?;
            update
                .execute(
                    "INSERT INTO records (key, data) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET data = excluded.data",
                    rusqlite::params![
                        encode(&RecordKey::InstallationEpoch)?,
                        encode(&Record::InstallationEpoch(epoch))?
                    ],
                )
                .map_err(sql_error)?;
            update
                .execute("UPDATE identity SET epoch = ?1", [sql_index(epoch)?])
                .map_err(sql_error)?;
            update.commit().map_err(sql_error)?;
            staged.close().map_err(|(_, error)| sql_error(error))?;

            let mut image = std::fs::File::open(image).map_err(|_| StoreError::Unavailable)?;
            let mut chunk = vec![0; CHUNK_BYTES];
            let mut chunks = 0;
            loop {
                let size = image
                    .read(&mut chunk)
                    .map_err(|_| StoreError::Unavailable)?;
                if size == 0 {
                    break;
                }
                tx.execute(
                    "INSERT INTO recovery_seed_chunks (position, data) VALUES (?1, ?2)",
                    rusqlite::params![sql_index(chunks)?, &chunk[..size]],
                )
                .map_err(sql_error)?;
                chunks += 1;
            }
            let receipt = SeedReceipt {
                boot_node_id: candidate.node_id,
                selected,
                epoch,
                chunks,
            };
            save_raft_state(&tx, SEED, &receipt)?;
            tx.execute(
                "UPDATE recovery_surrender SET seeded = 1 WHERE singleton = 1",
                [],
            )
            .map_err(sql_error)?;
            #[cfg(test)]
            crash_cut("before");
            tx.commit().map_err(sql_error)?;
            #[cfg(test)]
            crash_cut("after");
            Ok(Ok((Some(receipt), wait)))
        })
        .await?;
        self.wait = result.1;
        Ok(result.0)
    }
}

fn unavailable() -> SurrenderError {
    SurrenderError::Storage(StoreError::Unavailable)
}

#[cfg(test)]
fn crash_cut(point: &str) {
    if std::env::var("CANAVERAL_TEST_SEED_CRASH").as_deref() == Ok(point) {
        std::process::exit(74);
    }
}
