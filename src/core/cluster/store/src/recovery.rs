//! Offline persistence for forced recovery. The daemon exposes no entry point,
//! and [`RECOVERY_ENTRY`] keeps signed approval intake disabled.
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
    /// Recovery by approval is not enabled in this build (lease package (h)).
    RecoveryDisabled,
    /// The approval is not signed by the registered recovery key.
    ApprovalSignatureInvalid,
    /// The approval expired before this survivor received it.
    ApprovalExpired,
    /// The approval's validity window is not acceptable: created in the
    /// future, or expiring before creation or too long after it.
    ApprovalWindowInvalid,
    /// This survivor has already taken in an approval with this nonce.
    ApprovalReplayed,
    /// Publication needs the durable seed journal; the drain has not ended.
    NotSeeded,
    /// The candidate's own pledge was not taken in from a signed approval
    /// that verifies under its durable recovery key (D124).
    PledgeUnauthenticated,
    /// The frozen cut has a membership change, its seal or a leader command
    /// in flight, so it is not one stable roster that can be rebased.
    ControlChangeInFlight,
    /// The replayed state has no installation record, which every store
    /// after the initial epoch must hold before it can be opened.
    InstallationUnrecorded,
    /// The candidate's fixed publication target already holds a different
    /// publication.
    ConflictingPublication,
    /// The frozen candidate database has another hard link, or its fixed
    /// publication directory is a link or not a directory, so another path
    /// could derive a second publication target (D123).
    PublicationTargetAliased,
    /// The candidate's own node row would not keep exactly the control
    /// authority the new roster trusts it with: the domain effect changed
    /// it, or the roster trusts a CA the row does not carry (D34).
    CandidateAuthorityInconsistent,
    /// The domain effect offered for publication is not the version the
    /// last control membership entry of the frozen log recorded (D34).
    DomainEffectMismatch,
    /// After the domain effect ran, a node other than the candidate still
    /// holds the control role or a CA, so the old roster would keep control
    /// authority in the recovery epoch (D34).
    ControlAuthorityRetained,
    /// The candidate's witness records a publication returned as usable,
    /// but its target or the target's directory is missing. A new store
    /// from the seed would drop the recovery epoch's acknowledged writes,
    /// so it is never regenerated (D123).
    PublicationLost,
    /// The file at the publication target is not the one the candidate's
    /// witness records, or no witness records it, or a target never
    /// returned as usable has changed (D123).
    PublicationReplaced,
    /// The candidate's publication witness is unreadable, damaged or bound
    /// to another candidate store, publication or epoch (D123).
    PublicationWitnessInvalid,
    /// A replayed renewal, maintenance offer or activation would not stay
    /// valid in a snapshot of the recovery epoch, owned by the epoch that
    /// wrote it, so no new member could install the published state.
    InheritedStateInvalid,
    /// A node the approval lists has the same mesh key as a node it does
    /// not list, so revoking the listed key would also cut off the other
    /// node (D123).
    ListedMeshKeyShared,
    /// The replayed state already revokes a listed node's current
    /// incarnation under another mesh key than the node row records, so the
    /// row's key cannot be revoked without a second revocation of the same
    /// incarnation (D123).
    ListedMeshFenceConflict,
    /// The mesh fencing journal cannot hold a revocation for every listed
    /// node (D123).
    MeshFenceCapacity,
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
            Self::RecoveryDisabled => out.write_str("recovery by approval is not enabled in this build"),
            Self::ApprovalSignatureInvalid => out.write_str("recovery approval is not signed by the registered installation recovery key"),
            Self::ApprovalExpired => out.write_str("recovery approval has expired; sign a new one"),
            Self::ApprovalWindowInvalid => out.write_str("recovery approval was created in the future or has an invalid lifetime"),
            Self::ApprovalReplayed => out.write_str("recovery approval was already used on this node; sign a new one"),
            Self::NotSeeded => out.write_str("recovery seed is not durable yet; complete the drain before publishing"),
            Self::PledgeUnauthenticated => out.write_str("the candidate's pledge was not taken in from a verified signed approval"),
            Self::ControlChangeInFlight => out.write_str("the frozen cut has a membership change, seal or leader command in flight and cannot start a recovery epoch"),
            Self::InstallationUnrecorded => out.write_str("the replayed state has no installation record and cannot start a recovery epoch"),
            Self::ConflictingPublication => out.write_str("the recovery target already holds a different publication"),
            Self::PublicationTargetAliased => out.write_str("the frozen store or its publication directory has another name, so its single publication target is not fixed"),
            Self::CandidateAuthorityInconsistent => out.write_str("the candidate's own control role and CA do not match the trust the recovery roster gives it"),
            Self::DomainEffectMismatch => out.write_str("the control domain effect differs from the version the frozen log recorded; publish with the version the old epoch provisioned"),
            Self::ControlAuthorityRetained => out.write_str("a node other than the candidate would keep control authority in the recovery epoch"),
            Self::PublicationLost => out.write_str("the published store is missing and may hold acknowledged writes. Move the original file back if it was moved. Never restore a backup over the target"),
            Self::PublicationReplaced => out.write_str("the recovery publication target is not the file this candidate's witness records"),
            Self::PublicationWitnessInvalid => out.write_str("the recovery publication witness is unreadable or bound to another candidate store, publication or epoch"),
            Self::InheritedStateInvalid => out.write_str("a replayed hold would not stay valid in a snapshot of the recovery epoch"),
            Self::ListedMeshKeyShared => out.write_str("a node the approval lists shares its mesh key with a node it does not list, so its key cannot be revoked"),
            Self::ListedMeshFenceConflict => out.write_str("a listed node's current incarnation is already revoked under another mesh key than its node row records"),
            Self::MeshFenceCapacity => out.write_str("the mesh fencing journal cannot hold a revocation for every listed node"),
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
    /// Certified stop allowance measured on the recovery clock. Zero means
    /// none is certified: every retained offer then counts as beyond the
    /// certified bound.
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
    // Without a certified stop allowance no hold can be shown to have ended.
    let uncertified = timing.maintenance_stop_tail_ns == 0;
    for offer in offers {
        // TODO(proof 10 activation): hold only activated offers once the
        // frozen image provably carries every activation a host could have
        // installed. Activations are committed state, but the replayed image
        // reports offers only, a same-format build without activations drops
        // them while keeping the offers, and no host path yet limits
        // installation to a committed, applied activation.
        let hold = (u128::from(offer.proposal.duration_ns) * fast).div_ceil(slow);
        let through_tail = hold + u128::from(timing.maintenance_stop_tail_ns);
        if !uncertified && through_tail <= u128::from(conservative_age_ns) {
            continue;
        }
        if uncertified || hold > u128::from(timing.certified_hold_ns) {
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

mod clock;
mod learner;
mod publish;
mod seed;
pub(crate) use clock::forget_copied_clocks;
pub use learner::create_learner;
pub use publish::{publication_target, publish, PublishReceipt, TARGET_DIRECTORY, TARGET_NAME};
pub use seed::{prepare_seed, PreparedSeed, ReplayGate, SeedReceipt};

fn log_key(position: LogPosition) -> (u64, Uuid, u64) {
    (position.term, position.leader, position.index)
}

fn valid_frontier(receipt: &Receipt) -> bool {
    receipt
        .snapshot_base
        .is_none_or(|base| log_key(base) <= log_key(receipt.last_log))
}

/// Whether this build may act on a recovery approval. Recovery by approval
/// stays disabled until lease package (h) is proven on real machines, so the
/// only value outside this crate's tests is [`RecoveryEntry::Disabled`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RecoveryEntry {
    Disabled,
    #[cfg(test)]
    Enabled,
}

/// The recovery entry point of this build.
pub const RECOVERY_ENTRY: RecoveryEntry = RecoveryEntry::Disabled;

/// The candidate's durable self-pledge, needed by a survivor that is not the
/// candidate. The caller authenticates the candidate's identity and obtains
/// the receipt from the candidate's durable journal.
#[derive(Clone, Debug)]
pub struct CandidateProof {
    pub authenticated_candidate: StoreMarker,
    pub receipt: Receipt,
}

/// Take in an operator approval signed with the offline installation
/// recovery key (D124) and give up old-epoch authority under it.
///
/// The approval is verified against this node's durable copy of the
/// registered public key and bound to its own frozen state: installation,
/// old epoch and the next epoch, the stable voter configuration and its
/// activation log ID, the candidate and the lost voters and hosts. Expired,
/// future-dated and already used approvals are refused. The nonce is
/// recorded in the same transaction as the slice-3 receipt. A survivor that
/// is not the candidate also needs the candidate's durable self-pledge for
/// the identical approval.
///
/// Sending the exact approval again after it was taken in returns the same
/// receipt, so a reply lost in a crash can be recovered. Any other use of a
/// taken nonce is refused as a replay.
///
/// A refusal changes no recovery state. When the approval carries a valid
/// signature, the refusal is recorded durably with its reason, as the
/// refinement contract requires for expired and replayed approvals; see
/// [`approval_refusals`]. An approval without a valid signature, or offered
/// before any key is registered, records nothing: anyone could send one.
///
/// Intake never seeds, starts a new epoch or changes placement authority.
/// The old Raft store must already be stopped. `now` is this node's wall
/// clock in Unix seconds.
pub async fn intake(
    entry: RecoveryEntry,
    path: impl AsRef<Path>,
    local: StoreMarker,
    approval: canaveral_domain::SignedRecoveryApproval,
    candidate: Option<CandidateProof>,
    now: u64,
) -> Result<Receipt, SurrenderError> {
    if entry == RecoveryEntry::Disabled {
        return Err(SurrenderError::RecoveryDisabled);
    }
    if let Some(proof) = &candidate {
        check_candidate_proof(local, proof.authenticated_candidate, &proof.receipt)?;
    }
    with_journal(path, local, move |db| {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let result = match check_approval(&tx, local, &approval, now)? {
            Checked::Unauthenticated(error) => return Ok(Err(error)),
            Checked::Retry(receipt) => return Ok(Ok(receipt)),
            Checked::Refused(error) => Err(error),
            Checked::Fresh(intent) => match &candidate {
                Some(proof) if proof.receipt.intent != intent => {
                    Err(SurrenderError::ReceiptMismatch)
                }
                _ => persist(&tx, local, intent, candidate.is_some())?,
            },
        };
        match result {
            Ok(receipt) => {
                tx.execute(
                    "INSERT INTO recovery_approval (nonce, approval) VALUES (?1, ?2)",
                    rusqlite::params![
                        approval.approval.nonce.as_bytes().as_slice(),
                        encode(&approval)?
                    ],
                )
                .map_err(sql_error)?;
                tx.commit().map_err(sql_error)?;
                Ok(Ok(receipt))
            }
            Err(error) => {
                // Nothing the attempt wrote survives; record only the refusal.
                tx.rollback().map_err(sql_error)?;
                record_refusal(db, &approval, error, now)?;
                Ok(Err(error))
            }
        }
    })
    .await
}

/// What [`check_approval`] decided before any binding to frozen state.
enum Checked {
    /// The signature is not the registered key's, or there is no key.
    Unauthenticated(SurrenderError),
    /// Authentic, but refused; the refusal is recorded.
    Refused(SurrenderError),
    /// The identical approval was taken in before; this is its receipt.
    Retry(Receipt),
    /// Authentic and unused: the intent it approves.
    Fresh(Intent),
}

/// Check the signature, nonce, window and epoch step of an approval. Binding
/// to the frozen state is checked by [`persist`].
fn check_approval(
    db: &Connection,
    local: StoreMarker,
    signed: &canaveral_domain::SignedRecoveryApproval,
    now: u64,
) -> StorageResult<Checked> {
    use canaveral_domain::ApprovalWindow;
    // D124: an approval can only be authenticated with a registered key.
    let Some(key) = local_public_key(db)? else {
        return Ok(Checked::Unauthenticated(
            SurrenderError::RecoveryKeyUnregistered,
        ));
    };
    if !canaveral_domain::verify_approval(&key.public_key, signed) {
        return Ok(Checked::Unauthenticated(
            SurrenderError::ApprovalSignatureInvalid,
        ));
    }
    let approval = &signed.approval;
    let intent = approval_intent(approval);
    let taken: Option<Vec<u8>> = db
        .query_row(
            "SELECT approval FROM recovery_approval WHERE nonce = ?1",
            [approval.nonce.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    if let Some(taken) = taken {
        let taken: canaveral_domain::SignedRecoveryApproval = decode(&taken)?;
        // Only the exact approval, still the one the journal holds, is a
        // retry. A conversion (D120) has since replaced the journal's intent.
        if taken == *signed {
            if let Some(journal) = read_journal(db, local)? {
                if journal.receipt.intent == intent {
                    return Ok(Checked::Retry(journal.receipt));
                }
            }
        }
        return Ok(Checked::Refused(SurrenderError::ApprovalReplayed));
    }
    match approval.window(now) {
        ApprovalWindow::Valid => {}
        ApprovalWindow::Expired => return Ok(Checked::Refused(SurrenderError::ApprovalExpired)),
        ApprovalWindow::NotYetValid | ApprovalWindow::InvalidLifetime => {
            return Ok(Checked::Refused(SurrenderError::ApprovalWindowInvalid));
        }
    }
    // The approval names the epoch the candidate would seed (D123).
    if approval.epoch.checked_add(1) != Some(approval.new_epoch) {
        return Ok(Checked::Refused(SurrenderError::InvalidCut));
    }
    Ok(Checked::Fresh(intent))
}

/// The intent a signed approval names.
fn approval_intent(approval: &canaveral_domain::RecoveryApproval) -> Intent {
    Intent {
        approval_id: approval.nonce,
        installation_id: approval.installation_id,
        epoch: approval.epoch,
        candidate: approval.candidate,
        activation: LogPosition {
            term: approval.activation.term,
            leader: approval.activation.leader,
            index: approval.activation.index,
        },
        voters: approval.voters.clone(),
        fenced: approval.lost.clone(),
        fenced_hosts: approval.lost_hosts.clone(),
    }
}

/// Record that an authentic approval was refused. One row per nonce and
/// reason bounds the table by the approvals the operator signed; a repeat
/// raises the saturating count and the last time.
fn record_refusal(
    db: &mut Connection,
    signed: &canaveral_domain::SignedRecoveryApproval,
    error: SurrenderError,
    now: u64,
) -> StorageResult<()> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    tx.execute(
        "INSERT INTO recovery_approval_refusal
             (nonce, reason, approval, first_refused_at, last_refused_at, refusals)
         VALUES (?1, ?2, ?3, ?4, ?4, 1)
         ON CONFLICT (nonce, reason) DO UPDATE SET
             last_refused_at = max(last_refused_at, excluded.last_refused_at),
             refusals = refusals + (refusals < ?5)",
        rusqlite::params![
            signed.approval.nonce.as_bytes().as_slice(),
            refusal_reason(error),
            encode(signed)?,
            now,
            i64::MAX,
        ],
    )
    .map_err(sql_error)?;
    tx.commit().map_err(sql_error)
}

/// The stable code recorded for a refusal.
fn refusal_reason(error: SurrenderError) -> &'static str {
    match error {
        SurrenderError::Open(_) | SurrenderError::Storage(_) => "storage",
        SurrenderError::InvalidCut => "invalid-cut",
        SurrenderError::TwoOfThreeRefused => "two-of-three",
        SurrenderError::AlreadySurrendered => "already-surrendered",
        SurrenderError::ReceiptMismatch => "receipt-mismatch",
        SurrenderError::ConflictingReceipt => "conflicting-receipt",
        SurrenderError::IncompleteSurrenders => "incomplete-surrenders",
        SurrenderError::MaintenanceHoldBeyondCertifiedBound => "maintenance-hold",
        SurrenderError::InvalidClockRates => "clock-rates",
        SurrenderError::RecoveryKeyUnregistered => "key-unregistered",
        SurrenderError::RecoveryDisabled => "disabled",
        SurrenderError::ApprovalSignatureInvalid => "signature",
        SurrenderError::ApprovalExpired => "expired",
        SurrenderError::ApprovalWindowInvalid => "window",
        SurrenderError::ApprovalReplayed => "replayed",
        SurrenderError::NotSeeded => "not-seeded",
        SurrenderError::PledgeUnauthenticated => "pledge-unauthenticated",
        SurrenderError::ControlChangeInFlight => "control-change-in-flight",
        SurrenderError::InstallationUnrecorded => "installation-unrecorded",
        SurrenderError::ConflictingPublication => "conflicting-publication",
        SurrenderError::DomainEffectMismatch => "domain-effect-mismatch",
        SurrenderError::ControlAuthorityRetained => "control-authority-retained",
        SurrenderError::InheritedStateInvalid => "inherited-state-invalid",
        SurrenderError::PublicationTargetAliased => "publication-target-aliased",
        SurrenderError::CandidateAuthorityInconsistent => "candidate-authority-inconsistent",
        SurrenderError::PublicationLost => "publication-lost",
        SurrenderError::PublicationReplaced => "publication-replaced",
        SurrenderError::PublicationWitnessInvalid => "publication-witness-invalid",
        SurrenderError::ListedMeshKeyShared => "listed-mesh-key-shared",
        SurrenderError::ListedMeshFenceConflict => "listed-mesh-fence-conflict",
        SurrenderError::MeshFenceCapacity => "mesh-fence-capacity",
    }
}

/// A durable record of authentic approvals this survivor refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalRefusal {
    pub nonce: Uuid,
    /// A stable code such as `expired`, `replayed` or `invalid-cut`.
    pub reason: String,
    /// The first refused approval with this nonce and reason.
    pub approval: canaveral_domain::SignedRecoveryApproval,
    /// This node's wall clock, in Unix seconds.
    pub first_refused_at: u64,
    pub last_refused_at: u64,
    pub refusals: u64,
}

/// Read the recorded approval refusals from the stopped local store, ordered
/// by nonce and reason.
pub async fn approval_refusals(
    path: impl AsRef<Path>,
    local: StoreMarker,
) -> Result<Vec<ApprovalRefusal>, SurrenderError> {
    with_journal(path, local, |db| {
        let mut statement = db
            .prepare(
                "SELECT nonce, reason, approval, first_refused_at, last_refused_at, refusals
                 FROM recovery_approval_refusal ORDER BY nonce, reason",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .map_err(sql_error)?;
        let mut refusals = Vec::new();
        for row in rows {
            let (nonce, reason, approval, first, last, count) = row.map_err(sql_error)?;
            let unsigned = |value: i64| u64::try_from(value).map_err(|_| StoreError::Corrupt);
            refusals.push(ApprovalRefusal {
                nonce: Uuid::from_slice(&nonce).map_err(|_| StoreError::Corrupt)?,
                reason,
                approval: decode(&approval)?,
                first_refused_at: unsigned(first)?,
                last_refused_at: unsigned(last)?,
                refusals: unsigned(count)?,
            });
        }
        Ok(Ok(refusals))
    })
    .await
}

/// Persist an approval whose authentication the caller has already checked.
/// Only tests use it; every other caller goes through [`intake`].
#[cfg(test)]
pub(crate) async fn surrender(
    path: impl AsRef<Path>,
    local: StoreMarker,
    intent: Intent,
) -> Result<Receipt, SurrenderError> {
    with_journal(path, local, move |db| {
        committed(db, |tx| persist(tx, local, intent, false))
    })
    .await
}

/// Acknowledge the candidate's durable self-pledge without an approval
/// signature. Only tests use it; every other caller goes through [`intake`].
#[cfg(test)]
pub(crate) async fn acknowledge(
    path: impl AsRef<Path>,
    local: StoreMarker,
    authenticated_candidate: StoreMarker,
    proof: Receipt,
) -> Result<Receipt, SurrenderError> {
    check_candidate_proof(local, authenticated_candidate, &proof)?;
    with_journal(path, local, move |db| {
        committed(db, |tx| persist(tx, local, proof.intent, true))
    })
    .await
}

#[cfg(test)]
fn committed(
    db: &mut Connection,
    operation: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<Result<Receipt, SurrenderError>>,
) -> StorageResult<Result<Receipt, SurrenderError>> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    let result = operation(&tx)?;
    if result.is_ok() {
        tx.commit().map_err(sql_error)?;
    }
    Ok(result)
}

fn check_candidate_proof(
    local: StoreMarker,
    authenticated_candidate: StoreMarker,
    proof: &Receipt,
) -> Result<(), SurrenderError> {
    if proof.local != authenticated_candidate
        || proof.local.node_id != proof.intent.candidate
        || proof.local.installation_id != proof.intent.installation_id
        || proof.local.epoch != proof.intent.epoch
        || proof.local.node_id == local.node_id
        || !valid_frontier(proof)
    {
        return Err(SurrenderError::ReceiptMismatch);
    }
    Ok(())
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
    // The seed transaction sets this together with its durable seed.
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

/// Record the receipt for `intent` in the caller's transaction, which the
/// caller commits only on success.
fn persist(
    tx: &rusqlite::Transaction<'_>,
    local: StoreMarker,
    intent: Intent,
    has_candidate_proof: bool,
) -> StorageResult<Result<Receipt, SurrenderError>> {
    // D124: an approval can only be authenticated with a registered key.
    if local_public_key(tx)?.is_none() {
        return Ok(Err(SurrenderError::RecoveryKeyUnregistered));
    }
    if let Some(Journal {
        mut receipt,
        peer,
        seeded,
    }) = read_journal(tx, local)?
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
        return Ok(Ok(receipt));
    }
    let last = match eligible_frontier(tx, local, &intent)? {
        Ok(last) => last,
        Err(error) => return Ok(Err(error)),
    };
    if intent.candidate != local.node_id && !has_candidate_proof {
        return Ok(Err(SurrenderError::ReceiptMismatch));
    }
    let snapshot_base = raft_state::<snapshot::Meta>(tx, snapshot::SNAPSHOT_META)?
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
mod peer_exchange;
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
