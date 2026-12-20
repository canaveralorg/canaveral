//! Signed approval intake (D124): a refusal changes no recovery state and is
//! recorded only when the approval is authentic, and a valid approval records
//! only its nonce and the slice-3 receipt.

use super::*;
use canaveral_domain::{RecoveryApproval, RecoveryLogPosition, SignedRecoveryApproval};
use ed25519_dalek::{Signer, SigningKey};
use rusqlite::types::Value;

pub(super) const NOW: u64 = 1_800_000_000;

pub(super) fn operator_key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn install(fixture: &Fixture, key: &SigningKey) {
    fixture
        .db()
        .execute(
            "UPDATE recovery_public_key SET public_key = ?1",
            [key.verifying_key().to_bytes().as_slice()],
        )
        .unwrap();
}

async fn keyed(node: u128, roster: u128) -> Fixture {
    let fixture = Fixture::new(node, roster).await;
    install(&fixture, &operator_key());
    fixture
}

pub(super) fn approval(intent: &Intent) -> RecoveryApproval {
    RecoveryApproval {
        installation_id: intent.installation_id,
        epoch: intent.epoch,
        new_epoch: intent.epoch + 1,
        candidate: intent.candidate,
        activation: RecoveryLogPosition {
            term: intent.activation.term,
            leader: intent.activation.leader,
            index: intent.activation.index,
        },
        voters: intent.voters.clone(),
        lost: intent.fenced.clone(),
        lost_hosts: intent.fenced_hosts.clone(),
        created_at: NOW - 10,
        expires_at: NOW + 600,
        nonce: intent.approval_id,
    }
}

fn sign_with(key: &SigningKey, approval: RecoveryApproval) -> SignedRecoveryApproval {
    let signature = key
        .sign(&canaveral_domain::approval_message(&approval))
        .to_bytes();
    SignedRecoveryApproval {
        approval,
        signature,
    }
}

pub(super) fn sign(approval: RecoveryApproval) -> SignedRecoveryApproval {
    sign_with(&operator_key(), approval)
}

async fn take(
    fixture: &Fixture,
    signed: SignedRecoveryApproval,
    candidate: Option<CandidateProof>,
    now: u64,
) -> Result<Receipt, SurrenderError> {
    intake(
        RecoveryEntry::Enabled,
        &fixture.path,
        fixture.local,
        signed,
        candidate,
        now,
    )
    .await
}

/// Every row of every table, to show what an intake changed.
fn state(fixture: &Fixture) -> BTreeMap<String, Vec<Vec<Value>>> {
    dump(&fixture.path)
}

/// Every row of every table of the database at `path`.
pub(super) fn dump(path: &Path) -> BTreeMap<String, Vec<Vec<Value>>> {
    let db = Connection::open(path).unwrap();
    let tables: Vec<String> = db
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|table| {
            let mut statement = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = statement.column_count();
            let mut rows: Vec<Vec<Value>> = statement
                .query_map([], |row| (0..columns).map(|index| row.get(index)).collect())
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            rows.sort_by_key(|row| format!("{row:?}"));
            (table, rows)
        })
        .collect()
}

/// No surrender and no used nonce: the refusal changed no recovery state.
fn assert_no_recovery_state(fixture: &Fixture) {
    let db = fixture.db();
    assert!(!has_surrendered(&db).unwrap());
    let used: i64 = db
        .query_row("SELECT count(*) FROM recovery_approval", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(used, 0, "a refused approval must not use its nonce");
}

/// The recorded refusals as (nonce, reason, count).
async fn refusals(fixture: &Fixture) -> Vec<(Uuid, String, u64)> {
    approval_refusals(&fixture.path, fixture.local)
        .await
        .unwrap()
        .into_iter()
        .map(|refusal| (refusal.nonce, refusal.reason, refusal.refusals))
        .collect()
}

fn refused(nonce: u128, reason: &str, count: u64) -> (Uuid, String, u64) {
    (Uuid::from_u128(nonce), reason.to_owned(), count)
}

#[tokio::test]
async fn intake_records_a_verified_approval_and_changes_nothing_else() {
    let fixture = keyed(1, 2).await;
    let signed = sign(approval(&fixture.intent));
    let before = state(&fixture);
    let receipt = take(&fixture, signed.clone(), None, NOW).await.unwrap();
    assert_eq!(receipt.intent, fixture.intent);
    assert_eq!(receipt.intent.approval_id, signed.approval.nonce);
    assert_eq!(receipt.local, fixture.local);
    assert_eq!(receipt.last_log, LogPosition::from_log_id(&fixture.applied));
    let after = state(&fixture);
    let changed: BTreeSet<_> = before
        .keys()
        .filter(|table| before[*table] != after[*table])
        .map(String::as_str)
        .collect();
    assert_eq!(
        changed,
        BTreeSet::from(["recovery_approval", "recovery_surrender"]),
        "intake must not seed, change the epoch or touch replicated state"
    );
    assert_eq!(
        after["recovery_approval"],
        vec![vec![
            Value::Blob(signed.approval.nonce.as_bytes().to_vec()),
            Value::Blob(encode(&signed).unwrap()),
        ]]
    );
    assert_eq!(
        after["recovery_surrender"],
        vec![vec![
            Value::Integer(1),
            Value::Blob(encode(&receipt).unwrap()),
            Value::Null,
            Value::Integer(0),
        ]]
    );
    // The receipt is the lone survivor's complete slice-3 set.
    assert_eq!(
        collected_receipts(&fixture.path, fixture.local)
            .await
            .unwrap(),
        vec![receipt]
    );
}

#[tokio::test]
async fn intake_refuses_unauthenticated_approvals_and_records_nothing() {
    let fixture = keyed(1, 2).await;
    let signed = sign(approval(&fixture.intent));
    let mut forged = signed.clone();
    forged.signature[17] ^= 1;
    let mut altered = signed.clone();
    altered.approval.expires_at += 60;
    let other = sign_with(&SigningKey::from_bytes(&[8; 32]), approval(&fixture.intent));
    // The right key and fields, signed under the rotation context.
    let mut message = canaveral_domain::approval_message(&signed.approval);
    message.splice(
        ..canaveral_domain::RECOVERY_APPROVAL_CONTEXT.len(),
        canaveral_domain::RECOVERY_ROTATION_CONTEXT.iter().copied(),
    );
    let context = SignedRecoveryApproval {
        approval: signed.approval.clone(),
        signature: operator_key().sign(&message).to_bytes(),
    };
    let before = state(&fixture);
    for refused in [forged, altered, other, context] {
        assert_eq!(
            take(&fixture, refused, None, NOW).await,
            Err(SurrenderError::ApprovalSignatureInvalid)
        );
    }
    // Anyone can send these, so they leave no trace in the store.
    assert_eq!(state(&fixture), before);
    assert_eq!(refusals(&fixture).await, vec![]);
    // None of the refusals used the nonce.
    take(&fixture, signed, None, NOW).await.unwrap();
}

#[tokio::test]
async fn intake_refuses_an_approval_signed_with_a_rotated_out_key() {
    let fixture = keyed(1, 2).await;
    let stale = sign(approval(&fixture.intent));
    let current = SigningKey::from_bytes(&[11; 32]);
    fixture
        .db()
        .execute(
            "UPDATE recovery_public_key SET public_key = ?1, revision = 2",
            [current.verifying_key().to_bytes().as_slice()],
        )
        .unwrap();
    assert_eq!(
        take(&fixture, stale, None, NOW).await,
        Err(SurrenderError::ApprovalSignatureInvalid)
    );
    assert_no_recovery_state(&fixture);
    assert_eq!(refusals(&fixture).await, vec![]);
    take(
        &fixture,
        sign_with(&current, approval(&fixture.intent)),
        None,
        NOW,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn intake_refuses_each_wrong_binding() {
    type Change = fn(&mut RecoveryApproval);
    let cases: [(&str, Change, SurrenderError); 12] = [
        (
            "installation",
            |a| a.installation_id = Uuid::from_u128(11),
            SurrenderError::InvalidCut,
        ),
        (
            "old epoch",
            |a| {
                a.epoch += 1;
                a.new_epoch += 1;
            },
            SurrenderError::InvalidCut,
        ),
        (
            "new epoch",
            |a| a.new_epoch += 1,
            SurrenderError::InvalidCut,
        ),
        (
            "candidate",
            |a| a.candidate = Uuid::from_u128(2),
            SurrenderError::ReceiptMismatch,
        ),
        (
            "activation term",
            |a| a.activation.term += 1,
            SurrenderError::InvalidCut,
        ),
        (
            "activation leader",
            |a| a.activation.leader = Uuid::from_u128(2),
            SurrenderError::InvalidCut,
        ),
        (
            "activation index",
            |a| a.activation.index += 1,
            SurrenderError::InvalidCut,
        ),
        (
            "voters",
            |a| {
                a.voters.insert(Uuid::from_u128(5));
            },
            SurrenderError::InvalidCut,
        ),
        (
            "lost voters",
            |a| a.lost = [1, 4].map(Uuid::from_u128).into(),
            SurrenderError::InvalidCut,
        ),
        (
            "lost hosts",
            |a| a.lost_hosts = [Uuid::from_u128(2)].into(),
            SurrenderError::InvalidCut,
        ),
        (
            "nil nonce",
            |a| a.nonce = Uuid::nil(),
            SurrenderError::InvalidCut,
        ),
        (
            "lost hosts nil",
            |a| a.lost_hosts = [Uuid::nil()].into(),
            SurrenderError::InvalidCut,
        ),
    ];
    for (name, change, expected) in cases {
        let fixture = keyed(1, 4).await;
        let mut changed = approval(&fixture.intent);
        change(&mut changed);
        let changed_nonce = changed.nonce;
        assert_eq!(
            take(&fixture, sign(changed), None, NOW).await,
            Err(expected),
            "{name}"
        );
        assert_no_recovery_state(&fixture);
        // The approval is authentic, so its refusal is on record.
        assert_eq!(
            refusals(&fixture).await,
            vec![(changed_nonce, refusal_reason(expected).to_owned(), 1)],
            "{name}"
        );
        take(&fixture, sign(approval(&fixture.intent)), None, NOW)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[tokio::test]
async fn intake_refuses_two_of_three_lost() {
    let fixture = keyed(1, 3).await;
    let signed = sign(approval(&fixture.intent));
    assert_eq!(signed.approval.lost.len(), 2);
    assert_eq!(
        take(&fixture, signed, None, NOW).await,
        Err(SurrenderError::TwoOfThreeRefused)
    );
    assert_no_recovery_state(&fixture);
    assert_eq!(
        refusals(&fixture).await,
        vec![refused(42, "two-of-three", 1)]
    );
}

#[tokio::test]
async fn intake_refuses_and_records_expired_and_misdated_approvals() {
    let fixture = keyed(1, 2).await;
    let base = approval(&fixture.intent);
    let mut future = base.clone();
    future.created_at = NOW + canaveral_domain::RECOVERY_APPROVAL_CLOCK_SKEW_SECS + 1;
    future.expires_at = future.created_at + 60;
    future.nonce = Uuid::from_u128(43);
    let mut overlong = base.clone();
    overlong.expires_at =
        overlong.created_at + canaveral_domain::MAX_RECOVERY_APPROVAL_LIFETIME_SECS + 1;
    overlong.nonce = Uuid::from_u128(44);
    let cases = [
        (
            base.clone(),
            base.expires_at,
            SurrenderError::ApprovalExpired,
        ),
        (
            base.clone(),
            base.expires_at + 3_600,
            SurrenderError::ApprovalExpired,
        ),
        (future, NOW, SurrenderError::ApprovalWindowInvalid),
        (overlong, NOW, SurrenderError::ApprovalWindowInvalid),
    ];
    for (approval, now, expected) in cases {
        assert_eq!(
            take(&fixture, sign(approval), None, now).await,
            Err(expected)
        );
        assert_no_recovery_state(&fixture);
    }
    assert_eq!(
        refusals(&fixture).await,
        vec![
            refused(42, "expired", 2),
            refused(43, "window", 1),
            refused(44, "window", 1),
        ]
    );
    let expired = &approval_refusals(&fixture.path, fixture.local)
        .await
        .unwrap()[0];
    assert_eq!(
        (expired.first_refused_at, expired.last_refused_at),
        (base.expires_at, base.expires_at + 3_600)
    );
    assert_eq!(expired.approval, sign(base.clone()));
    // The refusals did not use the nonce: in its window it is taken in.
    take(&fixture, sign(base.clone()), None, base.expires_at - 1)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_refusal_count_saturates_and_its_last_time_never_moves_back() {
    let fixture = keyed(1, 2).await;
    let expired = sign(approval(&fixture.intent));
    let late = expired.approval.expires_at + 100;
    for now in [late, late - 50] {
        assert_eq!(
            take(&fixture, expired.clone(), None, now).await,
            Err(SurrenderError::ApprovalExpired)
        );
    }
    let recorded = &approval_refusals(&fixture.path, fixture.local)
        .await
        .unwrap()[0];
    assert_eq!(
        (
            recorded.first_refused_at,
            recorded.last_refused_at,
            recorded.refusals
        ),
        (late, late, 2)
    );
    fixture
        .db()
        .execute(
            "UPDATE recovery_approval_refusal SET refusals = ?1",
            [i64::MAX],
        )
        .unwrap();
    assert_eq!(
        take(&fixture, expired, None, late + 1).await,
        Err(SurrenderError::ApprovalExpired)
    );
    let recorded = &approval_refusals(&fixture.path, fixture.local)
        .await
        .unwrap()[0];
    assert_eq!(
        (recorded.last_refused_at, recorded.refusals),
        (late + 1, i64::MAX as u64)
    );
}

#[tokio::test]
async fn a_retry_of_the_taken_approval_returns_its_receipt_after_restart() {
    let fixture = keyed(1, 2).await;
    let signed = sign(approval(&fixture.intent));
    let receipt = take(&fixture, signed.clone(), None, NOW).await.unwrap();
    let recorded = state(&fixture);
    // Each intake reopens the store. The reply was lost: the retry, even
    // after the approval expired, returns the same receipt and changes
    // nothing.
    for now in [NOW + 1, signed.approval.expires_at + 3_600] {
        assert_eq!(
            take(&fixture, signed.clone(), None, now).await,
            Ok(receipt.clone())
        );
    }
    assert_eq!(state(&fixture), recorded);
    assert_eq!(refusals(&fixture).await, vec![]);
}

#[tokio::test]
async fn intake_refuses_and_records_another_approval_with_a_taken_nonce() {
    let fixture = keyed(1, 2).await;
    let signed = sign(approval(&fixture.intent));
    let receipt = take(&fixture, signed.clone(), None, NOW).await.unwrap();
    // A fresh signature over different fields and the same nonce.
    let mut resigned = signed.approval.clone();
    resigned.expires_at += 60;
    let resigned = sign(resigned);
    for _ in 0..2 {
        assert_eq!(
            take(&fixture, resigned.clone(), None, NOW).await,
            Err(SurrenderError::ApprovalReplayed)
        );
    }
    // Only the refusal record changed.
    let db = fixture.db();
    let used: Vec<u8> = db
        .query_row("SELECT approval FROM recovery_approval", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(used, encode(&signed).unwrap());
    drop(db);
    assert_eq!(refusals(&fixture).await, vec![refused(42, "replayed", 2)]);
    assert_eq!(
        approval_refusals(&fixture.path, fixture.local)
            .await
            .unwrap()[0]
            .approval,
        resigned
    );
    assert_eq!(
        collected_receipts(&fixture.path, fixture.local)
            .await
            .unwrap(),
        vec![receipt]
    );
}

#[tokio::test]
async fn a_converted_survivor_refuses_its_original_approval_as_a_replay() {
    // Simultaneous approvals on survivors 1 and 2 converge on 1 (D120).
    let lower = keyed(1, 4).await;
    let higher = keyed(2, 4).await;
    let mut own = approval(&higher.intent);
    own.nonce = Uuid::from_u128(50);
    let own = sign(own);
    let mut chosen = approval(&lower.intent);
    chosen.nonce = Uuid::from_u128(51);
    let chosen = sign(chosen);
    let self_pledge = take(&higher, own.clone(), None, NOW).await.unwrap();
    assert_eq!(self_pledge.intent.candidate, higher.local.node_id);
    let lower_pledge = take(&lower, chosen.clone(), None, NOW).await.unwrap();
    let proof = Some(CandidateProof {
        authenticated_candidate: lower.local,
        receipt: lower_pledge.clone(),
    });
    let converted = take(&higher, chosen.clone(), proof.clone(), NOW)
        .await
        .unwrap();
    assert_eq!(converted.intent, lower_pledge.intent);
    assert_eq!(converted.last_log, self_pledge.last_log);
    // The original self-pledge approval is no longer the journal's.
    assert_eq!(
        take(&higher, own, None, NOW).await,
        Err(SurrenderError::ApprovalReplayed)
    );
    // The converting approval is still retried idempotently.
    assert_eq!(
        take(&higher, chosen, proof, NOW).await,
        Ok(converted.clone())
    );
    assert_eq!(refusals(&higher).await, vec![refused(50, "replayed", 1)]);
    let receipts = record_receipt(&lower.path, lower.local, higher.local, converted)
        .await
        .unwrap();
    assert_eq!(receipts[0], lower_pledge);
}

#[tokio::test]
async fn intake_refuses_without_a_registered_key() {
    let fixture = Fixture::new(1, 2).await;
    fixture
        .db()
        .execute("DELETE FROM recovery_public_key", [])
        .unwrap();
    assert_eq!(
        take(&fixture, sign(approval(&fixture.intent)), None, NOW).await,
        Err(SurrenderError::RecoveryKeyUnregistered)
    );
    assert_no_recovery_state(&fixture);
    assert_eq!(refusals(&fixture).await, vec![]);
}

#[tokio::test]
async fn the_disabled_entry_point_refuses_before_reading_the_store() {
    assert_eq!(RECOVERY_ENTRY, RecoveryEntry::Disabled);
    let fixture = keyed(1, 2).await;
    let before = state(&fixture);
    let signed = sign(approval(&fixture.intent));
    assert_eq!(
        intake(
            RECOVERY_ENTRY,
            &fixture.path,
            fixture.local,
            signed.clone(),
            None,
            NOW
        )
        .await,
        Err(SurrenderError::RecoveryDisabled)
    );
    assert_eq!(state(&fixture), before);
    // It refuses before opening anything.
    let missing = fixture.path.with_file_name("missing.db");
    assert_eq!(
        intake(RECOVERY_ENTRY, &missing, fixture.local, signed, None, NOW).await,
        Err(SurrenderError::RecoveryDisabled)
    );
    assert!(!missing.exists());
}

#[tokio::test]
async fn a_survivor_acknowledges_only_the_candidates_identical_signed_approval() {
    let candidate = keyed(1, 4).await;
    let survivor = keyed(2, 4).await;
    let signed = sign(approval(&candidate.intent));
    let own = take(&candidate, signed.clone(), None, NOW).await.unwrap();
    let proof = || {
        Some(CandidateProof {
            authenticated_candidate: candidate.local,
            receipt: own.clone(),
        })
    };
    // Another candidate's approval needs that candidate's self-pledge.
    assert_eq!(
        take(&survivor, signed.clone(), None, NOW).await,
        Err(SurrenderError::ReceiptMismatch)
    );
    // The pledge must be for exactly the approval the survivor verified.
    let mut other = approval(&candidate.intent);
    other.nonce = Uuid::from_u128(43);
    other.lost_hosts = [Uuid::from_u128(9)].into();
    assert_eq!(
        take(&survivor, sign(other), proof(), NOW).await,
        Err(SurrenderError::ReceiptMismatch)
    );
    // An unauthenticated sender cannot present the pledge. This is refused
    // before the store is opened, so it is not recorded.
    assert_eq!(
        take(
            &survivor,
            signed.clone(),
            Some(CandidateProof {
                authenticated_candidate: survivor.local,
                receipt: own.clone(),
            }),
            NOW
        )
        .await,
        Err(SurrenderError::ReceiptMismatch)
    );
    assert_no_recovery_state(&survivor);
    assert_eq!(
        refusals(&survivor).await,
        vec![
            refused(42, "receipt-mismatch", 1),
            refused(43, "receipt-mismatch", 1),
        ]
    );
    let receipt = take(&survivor, signed.clone(), proof(), NOW).await.unwrap();
    assert_eq!(receipt.intent, own.intent);
    assert_eq!(
        take(&survivor, signed, proof(), NOW).await,
        Ok(receipt.clone())
    );
    let receipts = record_receipt(&candidate.path, candidate.local, survivor.local, receipt)
        .await
        .unwrap();
    assert_eq!(
        collected_receipts(&candidate.path, candidate.local)
            .await
            .unwrap(),
        receipts.to_vec()
    );
}

/// Turn `fixture` back into a schema 54 store, as the previous release wrote.
fn downgrade_to_54(fixture: &Fixture) {
    let db = fixture.db();
    db.execute_batch(
        "DROP TABLE recovery_approval; DROP TABLE recovery_approval_refusal;
         PRAGMA user_version = 54;",
    )
    .unwrap();
}

#[tokio::test]
async fn a_schema_54_store_upgrades_to_signed_intake() {
    let fixture = keyed(1, 2).await;
    downgrade_to_54(&fixture);
    let signed = sign(approval(&fixture.intent));
    let receipt = take(&fixture, signed.clone(), None, NOW).await.unwrap();
    let db = fixture.db();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, crate::database::SCHEMA_VERSION);
    // The registered key survived the upgrade and authenticated the approval.
    assert_eq!(
        local_public_key(&db).unwrap().map(|key| key.public_key),
        Some(operator_key().verifying_key().to_bytes())
    );
    // The new tables enforce their shape.
    for (statement, name) in [
        (
            "INSERT INTO recovery_approval (nonce, approval) VALUES (x'00', x'00')",
            "short nonce",
        ),
        (
            "INSERT INTO recovery_approval_refusal VALUES
                 (zeroblob(16), 'expired', x'00', 5, 4, 1)",
            "last before first",
        ),
        (
            "INSERT INTO recovery_approval_refusal VALUES
                 (zeroblob(16), 'expired', x'00', 1, 1, 0)",
            "zero refusals",
        ),
        (
            "INSERT INTO recovery_approval_refusal VALUES
                 (zeroblob(16), 'expired', x'00', -1, 1, 1)",
            "negative time",
        ),
    ] {
        assert!(db.execute(statement, []).is_err(), "{name}");
    }
    drop(db);
    assert_eq!(take(&fixture, signed, None, NOW + 1).await, Ok(receipt));
}

#[tokio::test]
async fn a_schema_54_pledge_survives_the_upgrade_and_refuses_another_approval() {
    let fixture = keyed(1, 2).await;
    // A pledge the previous release recorded without a signed approval.
    let pledged = fixture.pledge(fixture.intent.clone()).await.unwrap();
    downgrade_to_54(&fixture);
    let mut other = approval(&fixture.intent);
    other.nonce = Uuid::from_u128(43);
    assert_eq!(
        take(&fixture, sign(other), None, NOW).await,
        Err(SurrenderError::AlreadySurrendered)
    );
    assert_eq!(
        refusals(&fixture).await,
        vec![refused(43, "already-surrendered", 1)]
    );
    // The signed form of the same approval returns the pledge and takes its
    // nonce, so the next copy is a retry.
    let same = sign(approval(&fixture.intent));
    assert_eq!(
        take(&fixture, same.clone(), None, NOW).await,
        Ok(pledged.clone())
    );
    assert_eq!(take(&fixture, same, None, NOW).await, Ok(pledged.clone()));
    assert_eq!(
        collected_receipts(&fixture.path, fixture.local)
            .await
            .unwrap(),
        vec![pledged]
    );
}
