//! A recovery approval signed with the offline installation recovery key
//! (D124).
//!
//! The operator's CLI signs the approval on the operator's machine. Every
//! survivor verifies the signature with its durable copy of the registered
//! public key and checks the binding against its own frozen state, without
//! quorum. The signed bytes are canonical and versioned: a domain-separation
//! prefix, fixed-width integers and length-prefixed sorted node lists, so two
//! different approvals never produce the same message.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Domain separation for approval signatures. The CLI builds the same bytes;
/// `approval_message` is the reference its test compares against.
pub const RECOVERY_APPROVAL_CONTEXT: &[u8] = b"canaveral recovery approval v1\0";

/// The longest an approval may stay valid, from creation to expiry.
pub const MAX_RECOVERY_APPROVAL_LIFETIME_SECS: u64 = 60 * 60;

/// How far a survivor's wall clock may run behind the operator's machine
/// before an approval counts as created in the future.
pub const RECOVERY_APPROVAL_CLOCK_SKEW_SECS: u64 = 5 * 60;

/// The largest signed approval a survivor parses. A phase 1 approval is well
/// under 2 KiB; the bound keeps a hostile input from costing memory.
pub const MAX_RECOVERY_APPROVAL_BYTES: usize = 64 * 1024;

/// A full Raft log ID: term, the leader that committed it, and index.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoveryLogPosition {
    pub term: u64,
    pub leader: Uuid,
    pub index: u64,
}

/// What the operator approves: one forced recovery of one stable roster.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoveryApproval {
    pub installation_id: Uuid,
    /// The old epoch the survivors give up.
    pub epoch: u64,
    /// The recovery epoch the candidate would start: always `epoch + 1`.
    pub new_epoch: u64,
    /// The survivor that would boot the selected image under its own ID.
    pub candidate: Uuid,
    /// The log ID of the stable voter configuration every survivor froze.
    pub activation: RecoveryLogPosition,
    /// Every voter of that configuration. The survivors are `voters - lost`.
    pub voters: BTreeSet<Uuid>,
    /// Voters the operator states are powered off or disconnected.
    pub lost: BTreeSet<Uuid>,
    /// Host-only nodes the operator states are powered off or disconnected.
    #[serde(default)]
    pub lost_hosts: BTreeSet<Uuid>,
    /// Unix seconds on the operator's machine.
    pub created_at: u64,
    /// Unix seconds after which no survivor accepts the approval.
    pub expires_at: u64,
    /// Single use on each survivor; also the approval's identity.
    pub nonce: Uuid,
}

/// An approval and the recovery key's Ed25519 signature over
/// [`approval_message`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignedRecoveryApproval {
    pub approval: RecoveryApproval,
    /// Base64url without padding in JSON.
    #[serde(with = "signature_text")]
    pub signature: [u8; 64],
}

/// Why an approval's own fields cannot describe a recovery, before any
/// survivor state is consulted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalWindow {
    Valid,
    /// The approval expired at or before `now`.
    Expired,
    /// Created further in the future than the allowed clock skew.
    NotYetValid,
    /// Expiry not after creation, or a lifetime beyond the maximum.
    InvalidLifetime,
}

/// Why bytes handed to a survivor are not a signed approval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalFormatError {
    /// Larger than [`MAX_RECOVERY_APPROVAL_BYTES`].
    TooLarge,
    /// Not the exact JSON form the CLI writes: a missing, unknown or
    /// duplicate field, a wrong type, or a signature that is not 64 bytes of
    /// unpadded base64url.
    Malformed,
}

impl SignedRecoveryApproval {
    /// Parse the JSON the CLI writes. Unknown fields are refused, so an
    /// approval cannot carry data its signature does not cover.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ApprovalFormatError> {
        if bytes.len() > MAX_RECOVERY_APPROVAL_BYTES {
            return Err(ApprovalFormatError::TooLarge);
        }
        serde_json::from_slice(bytes).map_err(|_| ApprovalFormatError::Malformed)
    }
}

impl RecoveryApproval {
    /// Classify the approval's validity window at `now`, in Unix seconds.
    pub fn window(&self, now: u64) -> ApprovalWindow {
        if self.expires_at <= self.created_at
            || self.expires_at - self.created_at > MAX_RECOVERY_APPROVAL_LIFETIME_SECS
        {
            ApprovalWindow::InvalidLifetime
        } else if now >= self.expires_at {
            ApprovalWindow::Expired
        } else if self.created_at > now.saturating_add(RECOVERY_APPROVAL_CLOCK_SKEW_SECS) {
            ApprovalWindow::NotYetValid
        } else {
            ApprovalWindow::Valid
        }
    }
}

/// The exact bytes the recovery key signs for `approval`.
pub fn approval_message(approval: &RecoveryApproval) -> Vec<u8> {
    let lists = approval.voters.len() + approval.lost.len() + approval.lost_hosts.len();
    let mut message = Vec::with_capacity(RECOVERY_APPROVAL_CONTEXT.len() + 128 + 16 * lists);
    message.extend_from_slice(RECOVERY_APPROVAL_CONTEXT);
    message.extend_from_slice(approval.installation_id.as_bytes());
    message.extend_from_slice(&approval.epoch.to_be_bytes());
    message.extend_from_slice(&approval.new_epoch.to_be_bytes());
    message.extend_from_slice(approval.candidate.as_bytes());
    message.extend_from_slice(&approval.activation.term.to_be_bytes());
    message.extend_from_slice(approval.activation.leader.as_bytes());
    message.extend_from_slice(&approval.activation.index.to_be_bytes());
    for list in [&approval.voters, &approval.lost, &approval.lost_hosts] {
        // A BTreeSet iterates in sorted order, so the bytes are canonical.
        message.extend_from_slice(&(list.len() as u64).to_be_bytes());
        for node in list {
            message.extend_from_slice(node.as_bytes());
        }
    }
    message.extend_from_slice(&approval.created_at.to_be_bytes());
    message.extend_from_slice(&approval.expires_at.to_be_bytes());
    message.extend_from_slice(approval.nonce.as_bytes());
    message
}

/// Strict Ed25519 verification of `signed` against the registered key.
pub fn verify_approval(public_key: &[u8; 32], signed: &SignedRecoveryApproval) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    !key.is_weak()
        && key
            .verify_strict(
                &approval_message(&signed.approval),
                &Signature::from_bytes(&signed.signature),
            )
            .is_ok()
}

mod signature_text {
    use super::*;
    use serde::{de::Error, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &[u8; 64], out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(&URL_SAFE_NO_PAD.encode(value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<[u8; 64], D::Error> {
        let text = String::deserialize(input)?;
        URL_SAFE_NO_PAD
            .decode(text)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| D::Error::custom("expected a base64url Ed25519 signature"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn approval() -> RecoveryApproval {
        RecoveryApproval {
            installation_id: Uuid::from_u128(10),
            epoch: 1,
            new_epoch: 2,
            candidate: Uuid::from_u128(1),
            activation: RecoveryLogPosition {
                term: 2,
                leader: Uuid::from_u128(1),
                index: 4,
            },
            voters: (1..=4).map(Uuid::from_u128).collect(),
            lost: (3..=4).map(Uuid::from_u128).collect(),
            lost_hosts: [Uuid::from_u128(9)].into(),
            created_at: 1_000,
            expires_at: 1_600,
            nonce: Uuid::from_u128(42),
        }
    }

    fn sign(key: &SigningKey, approval: RecoveryApproval) -> SignedRecoveryApproval {
        let signature = key.sign(&approval_message(&approval)).to_bytes();
        SignedRecoveryApproval {
            approval,
            signature,
        }
    }

    #[test]
    fn every_signed_field_changes_the_message() {
        let base = approval();
        let reference = approval_message(&base);
        assert!(reference.starts_with(RECOVERY_APPROVAL_CONTEXT));
        let changes: [fn(&mut RecoveryApproval); 12] = [
            |a| a.installation_id = Uuid::from_u128(11),
            |a| a.epoch += 1,
            |a| a.new_epoch += 1,
            |a| a.candidate = Uuid::from_u128(2),
            |a| a.activation.term += 1,
            |a| a.activation.leader = Uuid::from_u128(2),
            |a| a.activation.index += 1,
            |a| {
                a.voters.insert(Uuid::from_u128(5));
            },
            |a| {
                a.lost.remove(&Uuid::from_u128(4));
            },
            |a| a.lost_hosts.clear(),
            |a| a.expires_at += 1,
            |a| a.nonce = Uuid::from_u128(43),
        ];
        for change in changes {
            let mut changed = base.clone();
            change(&mut changed);
            assert_ne!(approval_message(&changed), reference);
        }
        let mut created = base.clone();
        created.created_at += 1;
        assert_ne!(approval_message(&created), reference);
        // Moving a node between lists is not ambiguous.
        let mut moved = base.clone();
        moved.lost.remove(&Uuid::from_u128(4));
        moved.lost_hosts.insert(Uuid::from_u128(4));
        assert_ne!(approval_message(&moved), reference);
    }

    #[test]
    fn approvals_verify_only_under_the_signing_key() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let signed = sign(&key, approval());
        assert!(verify_approval(&public, &signed));
        let other = SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes();
        assert!(!verify_approval(&other, &signed));
        let mut forged = signed.clone();
        forged.signature[0] ^= 1;
        assert!(!verify_approval(&public, &forged));
        let mut altered = signed.clone();
        altered.approval.candidate = Uuid::from_u128(2);
        assert!(!verify_approval(&public, &altered));
        assert!(!verify_approval(&[0; 32], &signed));
        // The JSON form round-trips and rejects unknown fields.
        let text = serde_json::to_string(&signed).unwrap();
        assert_eq!(
            serde_json::from_str::<SignedRecoveryApproval>(&text).unwrap(),
            signed
        );
        let extra = text.replacen('{', "{\"extra\":1,", 1);
        assert!(serde_json::from_str::<SignedRecoveryApproval>(&extra).is_err());
    }

    #[test]
    fn a_signature_from_another_context_does_not_verify() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let base = approval();
        // The same fields signed under the rotation context.
        let mut message = approval_message(&base);
        message.splice(
            ..RECOVERY_APPROVAL_CONTEXT.len(),
            crate::RECOVERY_ROTATION_CONTEXT.iter().copied(),
        );
        let rotation_context = SignedRecoveryApproval {
            approval: base.clone(),
            signature: key.sign(&message).to_bytes(),
        };
        assert!(!verify_approval(&public, &rotation_context));
        // A genuine rotation signature by the same key.
        let rotation = crate::rotation_message(base.installation_id, base.nonce, &public);
        let rotated = SignedRecoveryApproval {
            approval: base.clone(),
            signature: key.sign(&rotation).to_bytes(),
        };
        assert!(!verify_approval(&public, &rotated));
        // The bare fields without any context.
        let bare = SignedRecoveryApproval {
            approval: base.clone(),
            signature: key
                .sign(&approval_message(&base)[RECOVERY_APPROVAL_CONTEXT.len()..])
                .to_bytes(),
        };
        assert!(!verify_approval(&public, &bare));
        // A weak (small-order) key never verifies, whatever the signature.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        assert!(!verify_approval(&identity, &sign(&key, base)));
    }

    #[test]
    fn only_the_exact_json_form_parses() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let signed = sign(&key, approval());
        let text = serde_json::to_string(&signed).unwrap();
        assert_eq!(
            SignedRecoveryApproval::from_json(text.as_bytes()),
            Ok(signed.clone())
        );
        let value = serde_json::to_value(&signed).unwrap();
        let signature = value["signature"].as_str().unwrap().to_owned();
        type Edit = Box<dyn Fn(&mut serde_json::Value)>;
        let short = signature[..signature.len() - 4].to_owned();
        let padded = format!("{signature}==");
        let standard = URL_SAFE_NO_PAD
            .decode(&signature)
            .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes))
            .unwrap();
        let edits: Vec<(&str, Edit)> = vec![
            (
                "unknown top-level field",
                Box::new(|v| v["extra"] = 1.into()),
            ),
            (
                "unknown approval field",
                Box::new(|v| v["approval"]["extra"] = 1.into()),
            ),
            (
                "missing nonce",
                Box::new(|v| {
                    v["approval"].as_object_mut().unwrap().remove("nonce");
                }),
            ),
            (
                "missing signature",
                Box::new(|v| {
                    v.as_object_mut().unwrap().remove("signature");
                }),
            ),
            (
                "negative epoch",
                Box::new(|v| v["approval"]["epoch"] = (-1).into()),
            ),
            (
                "invalid UUID",
                Box::new(|v| v["approval"]["candidate"] = "node-1".into()),
            ),
            (
                "voters not a list",
                Box::new(|v| v["approval"]["voters"] = "all".into()),
            ),
            (
                "short signature",
                Box::new(move |v| v["signature"] = short.clone().into()),
            ),
            (
                "padded signature",
                Box::new(move |v| v["signature"] = padded.clone().into()),
            ),
            (
                "standard alphabet",
                Box::new(move |v| v["signature"] = standard.clone().into()),
            ),
            (
                "signature as bytes",
                Box::new(|v| v["signature"] = serde_json::json!(vec![0u8; 64])),
            ),
        ];
        for (name, edit) in edits {
            let mut changed = value.clone();
            edit(&mut changed);
            if changed == value {
                continue;
            }
            assert_eq!(
                SignedRecoveryApproval::from_json(changed.to_string().as_bytes()),
                Err(ApprovalFormatError::Malformed),
                "{name}"
            );
        }
        // A duplicate field is refused rather than resolved either way.
        let duplicate = text.replacen("\"epoch\":1,", "\"epoch\":1,\"epoch\":2,", 1);
        assert_ne!(duplicate, text);
        assert_eq!(
            SignedRecoveryApproval::from_json(duplicate.as_bytes()),
            Err(ApprovalFormatError::Malformed)
        );
        for bytes in [&b""[..], b"null", b"[]", b"{", &[0xff, 0xfe]] {
            assert_eq!(
                SignedRecoveryApproval::from_json(bytes),
                Err(ApprovalFormatError::Malformed)
            );
        }
        let mut large = text.into_bytes();
        large.resize(MAX_RECOVERY_APPROVAL_BYTES + 1, b' ');
        assert_eq!(
            SignedRecoveryApproval::from_json(&large),
            Err(ApprovalFormatError::TooLarge)
        );
    }

    #[test]
    fn the_window_refuses_expired_future_and_overlong_approvals() {
        let base = approval();
        assert_eq!(base.window(1_000), ApprovalWindow::Valid);
        assert_eq!(base.window(1_599), ApprovalWindow::Valid);
        assert_eq!(base.window(1_600), ApprovalWindow::Expired);
        assert_eq!(
            base.window(1_000 - RECOVERY_APPROVAL_CLOCK_SKEW_SECS),
            ApprovalWindow::Valid
        );
        assert_eq!(
            base.window(999 - RECOVERY_APPROVAL_CLOCK_SKEW_SECS),
            ApprovalWindow::NotYetValid
        );
        let mut long = base.clone();
        long.expires_at = long.created_at + MAX_RECOVERY_APPROVAL_LIFETIME_SECS + 1;
        assert_eq!(long.window(1_000), ApprovalWindow::InvalidLifetime);
        let mut inverted = base;
        inverted.expires_at = inverted.created_at;
        assert_eq!(inverted.window(900), ApprovalWindow::InvalidLifetime);
    }
}
