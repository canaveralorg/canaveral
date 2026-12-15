use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn into_bytes(self) -> [u8; 32] {
        self.0
    }

    pub fn bytes(self) -> [u8; 32] {
        self.0
    }

    /// Hash canonical, validated intent. Never pass a password or raw token.
    pub fn of(canonical_intent: &[u8]) -> Self {
        Self(Sha256::digest(canonical_intent).into())
    }
}
