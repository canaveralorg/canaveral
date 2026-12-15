//! Pruning Identity's expired records, which the receipt sweep schedules.

use super::*;

/// Removes an expired session and its session ID index.
pub(in crate::apply) fn prune_session(
    tx: &mut impl Transaction,
    verifier: Verifier,
    account_id: Uuid,
    session_id: Uuid,
) -> StorageResult<()> {
    records::prune_now(tx, SessionKey::new(verifier))?;
    records::prune_now(tx, SessionIdKey::new(account_id, session_id))
}

/// Removes an expired setup credential, and its member's pending setup while
/// that still names this credential.
pub(in crate::apply) fn prune_setup(
    tx: &mut impl Transaction,
    verifier: Verifier,
) -> StorageResult<()> {
    let key = SetupKey::new(verifier);
    let Some(setup) = records::get(tx, key)? else {
        return Err(StoreError::Corrupt);
    };
    if let Some(member) = setup.member {
        let pending = PendingSetupKey::new(member);
        if records::get(tx, pending)? == Some(verifier) {
            records::prune_now(tx, pending)?;
        }
    }
    records::prune_now(tx, key)
}

/// The prune a committed Identity write schedules: an unredeemed setup
/// credential or a live session expires and is then pruned.
pub(in crate::apply) fn prune_target(key: &RecordKey, row: &Record) -> Option<PruneTarget> {
    match (key, row) {
        (
            RecordKey::Setup(verifier),
            Record::Setup(SetupRecord {
                redeemed: false, ..
            }),
        ) => Some(PruneTarget::Setup {
            verifier: *verifier,
        }),
        (
            RecordKey::Session(verifier),
            Record::Session {
                session,
                revoked: false,
            },
        ) => Some(PruneTarget::Session {
            verifier: *verifier,
            account_id: session.account_id,
            session_id: session.id,
        }),
        _ => None,
    }
}

/// Whether the setup credential `verifier` is an unexpired bootstrap setup
/// that can still be redeemed.
pub(in crate::apply) fn bootstrap_setup_active(
    reader: &impl Reader,
    verifier: Verifier,
    at: Timestamp,
) -> StorageResult<bool> {
    Ok(match records::get(reader, SetupKey::new(verifier))? {
        Some(setup) if setup.member.is_none() => setup_usable(reader, verifier, &setup, at)?,
        _ => false,
    })
}
