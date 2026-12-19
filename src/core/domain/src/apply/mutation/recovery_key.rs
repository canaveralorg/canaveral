//! The installation recovery key's commands (D124). The record holds only
//! the public key; the CLI keeps the private key on the operator's machine.

use super::*;
use crate::{valid_recovery_public_key, verify_rotation, RecoveryKey, MAX_RECOVERY_ROTATIONS};

/// The registered key, if any.
pub(in crate::apply) fn current(reader: &impl Reader) -> StorageResult<Option<RecoveryKey>> {
    match reader.get(&RecordKey::RecoveryKey)? {
        None => Ok(None),
        Some(Record::RecoveryKey(key)) => Ok(Some(*key)),
        _ => Err(StoreError::Corrupt),
    }
}

/// Registers the first key. Replacing a key needs `rotate`.
pub(super) fn register(
    reader: &impl Reader,
    at: Timestamp,
    public_key: &[u8; 32],
) -> Decision<Plan> {
    if !valid_recovery_public_key(public_key) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if current(reader)?.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let key = RecoveryKey {
        public_key: *public_key,
        revision: 1,
        registered_at: at,
        used_nonces: Default::default(),
    };
    Ok(write(key))
}

/// Replaces the key when the current key signed the new key, this
/// installation's ID and a nonce no earlier rotation used. `if_match` names
/// the revision the operator read, so two rotations cannot race.
pub(super) fn rotate(
    reader: &impl Reader,
    at: Timestamp,
    if_match: Option<Version>,
    public_key: &[u8; 32],
    nonce: Uuid,
    signature: &[u8; 64],
) -> Decision<Plan> {
    if !valid_recovery_public_key(public_key) || nonce.is_nil() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let Some(mut key) = current(reader)? else {
        return Err(ErrorCode::NotFound.into());
    };
    // A replayed rotation names a nonce already spent, whichever key signed it.
    if key.used_nonces.contains(&nonce) {
        return Err(ErrorCode::RecoveryKeyNonceUsed.into());
    }
    expect_version(key.revision, if_match)?;
    let installation = crate::persistence::installation_row(reader)?.ok_or(StoreError::Corrupt)?;
    if !verify_rotation(
        &key.public_key,
        installation.id,
        nonce,
        public_key,
        signature,
    ) {
        return Err(ErrorCode::RecoveryKeySignatureInvalid.into());
    }
    if *public_key == key.public_key || key.used_nonces.len() >= MAX_RECOVERY_ROTATIONS {
        return Err(ErrorCode::InvalidRequest.into());
    }
    key.public_key = *public_key;
    key.revision = key.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    key.registered_at = at;
    key.used_nonces.insert(nonce);
    Ok(write(key))
}

fn write(key: RecoveryKey) -> Plan {
    let mut plan = Plan::new(Applied::Empty);
    plan.put(RecordKey::RecoveryKey, Record::RecoveryKey(Box::new(key)));
    plan
}
