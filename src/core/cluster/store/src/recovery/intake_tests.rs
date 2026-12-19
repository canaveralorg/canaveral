//! Signed approval intake (D124): every refusal records nothing, and a valid
//! approval records only its nonce and the slice-3 receipt.

use super::*;
use canaveral_domain::{RecoveryApproval, RecoveryLogPosition, SignedRecoveryApproval};
use ed25519_dalek::{Signer, SigningKey};
use rusqlite::types::Value;

const NOW: u64 = 1_800_000_000;

fn operator_key() -> SigningKey {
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

fn approval(intent: &Intent) -> RecoveryApproval {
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

fn sign(approval: RecoveryApproval) -> SignedRecoveryApproval {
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
    let db = fixture.db();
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

fn assert_nothing_recorded(fixture: &Fixture) {
    let db = fixture.db();
    assert!(!has_surrendered(&db).unwrap());
    let used: i64 = db
        .query_row("SELECT count(*) FROM recovery_approval", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(used, 0, "a refused approval must not use its nonce");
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
async fn intake_refuses_a_bad_signature_or_another_key() {
    let fixture = keyed(1, 2).await;
    let signed = sign(approval(&fixture.intent));
    let mut forged = signed.clone();
    forged.signature[17] ^= 1;
    let mut altered = signed.clone();
    altered.approval.expires_at += 60;
    let other = sign_with(&SigningKey::from_bytes(&[8; 32]), approval(&fixture.intent));
    for refused in [forged, altered, other] {
        assert_eq!(
            take(&fixture, refused, None, NOW).await,
            Err(SurrenderError::ApprovalSignatureInvalid)
        );
        assert_nothing_recorded(&fixture);
    }
    // None of the refusals used the nonce.
    take(&fixture, signed, None, NOW).await.unwrap();
}

#[tokio::test]
async fn intake_refuses_each_wrong_binding() {
    type Change = fn(&mut RecoveryApproval);
    let cases: [(&str, Change, SurrenderError); 11] = [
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
            "lost hosts nil",
            |a| a.lost_hosts = [Uuid::nil()].into(),
            SurrenderError::InvalidCut,
        ),
    ];
    for (name, change, expected) in cases {
        let fixture = keyed(1, 4).await;
        let mut changed = approval(&fixture.intent);
        change(&mut changed);
        assert_eq!(
            take(&fixture, sign(changed), None, NOW).await,
            Err(expected),
            "{name}"
        );
        assert_nothing_recorded(&fixture);
        take(&fixture, sign(approval(&fixture.intent)), None, NOW)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[tokio::test]
async fn intake_refuses_expired_and_misdated_approvals() {
    let fixture = keyed(1, 2).await;
    let base = approval(&fixture.intent);
    let mut future = base.clone();
    future.created_at = NOW + canaveral_domain::RECOVERY_APPROVAL_CLOCK_SKEW_SECS + 1;
    future.expires_at = future.created_at + 60;
    let mut overlong = base.clone();
    overlong.expires_at =
        overlong.created_at + canaveral_domain::MAX_RECOVERY_APPROVAL_LIFETIME_SECS + 1;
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
        assert_nothing_recorded(&fixture);
    }
    take(&fixture, sign(base.clone()), None, base.expires_at - 1)
        .await
        .unwrap();
}

#[tokio::test]
async fn intake_refuses_a_replayed_approval_after_restart() {
    let fixture = keyed(1, 2).await;
    let signed = sign(approval(&fixture.intent));
    let receipt = take(&fixture, signed.clone(), None, NOW).await.unwrap();
    let recorded = state(&fixture);
    // Each intake reopens the store, so the nonce outlives a restart.
    assert_eq!(
        take(&fixture, signed.clone(), None, NOW + 1).await,
        Err(SurrenderError::ApprovalReplayed)
    );
    // A fresh signature over the same nonce is still a replay.
    let mut resigned = signed.approval.clone();
    resigned.expires_at += 60;
    assert_eq!(
        take(&fixture, sign(resigned), None, NOW).await,
        Err(SurrenderError::ApprovalReplayed)
    );
    assert_eq!(state(&fixture), recorded);
    assert_eq!(
        collected_receipts(&fixture.path, fixture.local)
            .await
            .unwrap(),
        vec![receipt]
    );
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
    assert_nothing_recorded(&fixture);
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
    // An unauthenticated sender cannot present the pledge.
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
    assert_nothing_recorded(&survivor);
    let receipt = take(&survivor, signed, proof(), NOW).await.unwrap();
    assert_eq!(receipt.intent, own.intent);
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
