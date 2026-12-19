//! The installation recovery key (D124).
//!
//! The operator's CLI generates an Ed25519 key pair on the operator's machine
//! and keeps the private key offline. The cluster state holds only the public
//! key. Rotation proves possession of the current private key with a
//! signature over the new public key, the installation ID and a single-use
//! nonce. Nothing here ever receives private key material.

use crate::Timestamp;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Domain separation for the rotation signature. The CLI builds the same
/// bytes; `rotation_message` is the reference its test compares against.
pub const RECOVERY_ROTATION_CONTEXT: &[u8] = b"canaveral recovery key rotation v1\0";

/// The most rotation nonces a record keeps. Each rotation is a deliberate
/// operator action, so the bound is never reached in practice; reaching it
/// refuses further rotations instead of forgetting a nonce.
pub const MAX_RECOVERY_ROTATIONS: usize = 4096;

/// The registered public key and the nonces its rotations have used.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryKey {
    pub public_key: [u8; 32],
    /// 1 at registration, raised by each rotation.
    pub revision: u64,
    pub registered_at: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub used_nonces: BTreeSet<Uuid>,
}

/// What an operator may read about the registered key: never the key bytes'
/// private counterpart, and only the fingerprint of the public key.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoveryKeyStatus {
    pub fingerprint: String,
    pub revision: u64,
    pub registered_at: Timestamp,
}

impl RecoveryKey {
    pub fn status(&self) -> RecoveryKeyStatus {
        RecoveryKeyStatus {
            fingerprint: recovery_key_fingerprint(&self.public_key),
            revision: self.revision,
            registered_at: self.registered_at,
        }
    }
}

/// `sha256:` and the lowercase hex SHA-256 digest of the raw public key.
pub fn recovery_key_fingerprint(public_key: &[u8; 32]) -> String {
    let digest = Sha256::digest(public_key);
    let mut out = String::from("sha256:");
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Whether `public_key` is a usable Ed25519 verifying key: a valid point
/// that is not of small order.
pub fn valid_recovery_public_key(public_key: &[u8; 32]) -> bool {
    VerifyingKey::from_bytes(public_key).is_ok_and(|key| !key.is_weak())
}

/// The exact bytes the current recovery key signs to rotate to `new_key`.
pub fn rotation_message(installation_id: Uuid, nonce: Uuid, new_key: &[u8; 32]) -> Vec<u8> {
    let mut message = Vec::with_capacity(RECOVERY_ROTATION_CONTEXT.len() + 64);
    message.extend_from_slice(RECOVERY_ROTATION_CONTEXT);
    message.extend_from_slice(installation_id.as_bytes());
    message.extend_from_slice(nonce.as_bytes());
    message.extend_from_slice(new_key);
    message
}

/// Strict Ed25519 verification of a rotation signed by `current`.
pub fn verify_rotation(
    current: &[u8; 32],
    installation_id: Uuid,
    nonce: Uuid,
    new_key: &[u8; 32],
    signature: &[u8; 64],
) -> bool {
    let Ok(current) = VerifyingKey::from_bytes(current) else {
        return false;
    };
    current
        .verify_strict(
            &rotation_message(installation_id, nonce, new_key),
            &Signature::from_bytes(signature),
        )
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn rotation_verifies_only_the_exact_signed_binding() {
        let current = SigningKey::from_bytes(&[7; 32]);
        let next = SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes();
        let installation = Uuid::from_u128(1);
        let nonce = Uuid::from_u128(2);
        let signature = current
            .sign(&rotation_message(installation, nonce, &next))
            .to_bytes();
        let key = current.verifying_key().to_bytes();
        assert!(verify_rotation(
            &key,
            installation,
            nonce,
            &next,
            &signature
        ));
        assert!(!verify_rotation(
            &key,
            Uuid::from_u128(3),
            nonce,
            &next,
            &signature
        ));
        assert!(!verify_rotation(
            &key,
            installation,
            Uuid::from_u128(3),
            &next,
            &signature
        ));
        assert!(!verify_rotation(
            &next,
            installation,
            nonce,
            &next,
            &signature
        ));
        let mut forged = signature;
        forged[0] ^= 1;
        assert!(!verify_rotation(&key, installation, nonce, &next, &forged));
        assert!(valid_recovery_public_key(&key));
        assert!(!valid_recovery_public_key(&[0; 32]));
        let fingerprint = recovery_key_fingerprint(&key);
        assert!(fingerprint.starts_with("sha256:") && fingerprint.len() == 71);
    }
}

/// Serde for a 64-byte signature, which serde's array support stops short of.
pub(crate) mod signature_bytes {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &[u8; 64], out: S) -> Result<S::Ok, S::Error> {
        out.collect_seq(value.iter())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<[u8; 64], D::Error> {
        Vec::<u8>::deserialize(input)?
            .try_into()
            .map_err(|_| D::Error::custom("expected 64 signature bytes"))
    }
}
