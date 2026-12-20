use crate::NodeActor;
use serde::{de::Error, Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Mesh authority is written only while applying a committed Raft entry.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeshFences {
    #[serde(deserialize_with = "decode_revocations")]
    pub revocations: BTreeMap<u64, MeshRevocation>,
    pub read_back: BTreeMap<Uuid, MeshReadBack>,
}

// Tagged snapshot rows buffer nested fields, including JSON object keys as
// strings. Decode those revision keys without changing the existing format.
fn decode_revocations<'de, D: Deserializer<'de>>(
    decoder: D,
) -> Result<BTreeMap<u64, MeshRevocation>, D::Error> {
    BTreeMap::<String, MeshRevocation>::deserialize(decoder)?
        .into_iter()
        .map(|(key, fence)| {
            let revision = key.parse::<u64>().map_err(D::Error::custom)?;
            if key != revision.to_string() {
                return Err(D::Error::custom("invalid mesh revocation revision"));
            }
            Ok((revision, fence))
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeshRevocation {
    pub target: NodeActor,
    /// A founder demoted before it published a mesh key has no key to
    /// revoke. Its incarnation still needs fencing and verified cleanup.
    pub public_key: String,
    pub cleaned: Option<NodeActor>,
    /// Successor admitted through recovery, distinct from token enrolment.
    /// Keep the marker after cleanup so only that promotion can replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_incarnation: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeshReadBack {
    pub incarnation: u64,
    pub through: u64,
}

impl MeshFences {
    pub const MAX_REVOCATIONS: usize = 1_024;
    pub const MAX_READ_BACK: usize = 1_024;

    pub(crate) fn valid(&self) -> bool {
        self.revocations.len() <= Self::MAX_REVOCATIONS
            && self.read_back.len() <= Self::MAX_READ_BACK
            && self.revocations.iter().all(|(&index, fence)| {
                index != 0
                    && !fence.target.node_id.is_nil()
                    && fence.target.incarnation != 0
                    && fence
                        .recovery_incarnation
                        .is_none_or(|next| fence.target.incarnation.checked_add(1) == Some(next))
                    && fence.cleaned.is_none_or(|cleaned| {
                        cleaned.node_id == fence.target.node_id
                            && cleaned.incarnation > fence.target.incarnation
                    })
            })
            && self
                .read_back
                .iter()
                .all(|(id, read)| !id.is_nil() && read.incarnation != 0 && read.through != 0)
    }

    pub fn allows(&self, actor: NodeActor, public_key: &str) -> bool {
        self.revocations.values().all(|fence| {
            (fence.public_key.is_empty() || public_key != fence.public_key)
                && (actor.node_id != fence.target.node_id
                    || fence
                        .cleaned
                        .is_some_and(|cleaned| actor.incarnation >= cleaned.incarnation))
        })
    }

    pub fn acknowledged(&self, survivor: NodeActor, revision: u64) -> bool {
        self.read_back.get(&survivor.node_id).is_some_and(|read| {
            read.incarnation == survivor.incarnation && read.through >= revision
        })
    }

    pub fn needs_ack(&self, survivor: NodeActor, through: u64) -> bool {
        self.revocations
            .range(..=through)
            .any(|(&index, fence)| fence.target != survivor && !self.acknowledged(survivor, index))
    }
}
