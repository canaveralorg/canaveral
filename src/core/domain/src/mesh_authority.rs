use crate::NodeActor;
use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::BTreeMap, fmt};
use uuid::Uuid;

/// Mesh authority is written only while applying a committed Raft entry.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeshFences {
    #[serde(deserialize_with = "decode_revocations")]
    pub revocations: BTreeMap<MeshRevision, MeshRevocation>,
    pub read_back: BTreeMap<Uuid, MeshReadBack>,
}

/// Where a revocation sits in the journal: `index` is the Raft log index of
/// the entry whose application committed it, the same revision a mesh plan
/// and a read-back name, and `slot` its place among the revocations that
/// one entry committed. A read-back through an index covers every slot at
/// that index, because one plan revision carries them all.
///
/// An ordinary entry commits at most one revocation, at slot 0. Only the
/// sole-voter entry that opens a recovery epoch commits several: one for
/// each node the approval lists, in node ID order (D123). Slot 0 keeps the
/// bare index as its JSON key, so every existing journal reads unchanged;
/// a later slot is written `index.slot`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct MeshRevision {
    pub index: u64,
    pub slot: u32,
}

impl MeshRevision {
    /// The one revocation an ordinary entry at `index` commits.
    pub const fn at(index: u64) -> Self {
        Self { index, slot: 0 }
    }

    /// Parse the canonical key form only, so one revision has one key.
    fn parse(key: &str) -> Option<Self> {
        let (index, slot) = match key.split_once('.') {
            Some((index, slot)) => (index, slot.parse::<u32>().ok().filter(|&slot| slot != 0)?),
            None => (key, 0),
        };
        let revision = Self {
            index: index.parse().ok()?,
            slot,
        };
        (revision.to_string() == key).then_some(revision)
    }
}

impl From<u64> for MeshRevision {
    fn from(index: u64) -> Self {
        Self::at(index)
    }
}

impl fmt::Display for MeshRevision {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.slot {
            0 => write!(out, "{}", self.index),
            slot => write!(out, "{}.{slot}", self.index),
        }
    }
}

impl Serialize for MeshRevision {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.collect_str(self)
    }
}

// Tagged snapshot rows buffer nested fields, including JSON object keys as
// strings. Decode those revision keys without changing the existing format.
fn decode_revocations<'de, D: Deserializer<'de>>(
    decoder: D,
) -> Result<BTreeMap<MeshRevision, MeshRevocation>, D::Error> {
    BTreeMap::<String, MeshRevocation>::deserialize(decoder)?
        .into_iter()
        .map(|(key, fence)| {
            let revision = MeshRevision::parse(&key)
                .ok_or_else(|| D::Error::custom("invalid mesh revocation revision"))?;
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

    /// Whether the journal is well formed: the check every stored and
    /// snapshot row passes.
    pub fn valid(&self) -> bool {
        self.revocations.len() <= Self::MAX_REVOCATIONS
            && self.read_back.len() <= Self::MAX_READ_BACK
            && self.revocations.iter().all(|(&revision, fence)| {
                revision.index != 0
                    // Slots fill in order, each for another node.
                    && (revision.slot == 0
                        || self
                            .at(revision.index)
                            .take(revision.slot as usize)
                            .enumerate()
                            .all(|(slot, (earlier, other))| {
                                earlier.slot as usize == slot
                                    && other.target.node_id != fence.target.node_id
                            }))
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
            .range(
                ..=MeshRevision {
                    index: through,
                    slot: u32::MAX,
                },
            )
            .any(|(&revision, fence)| {
                fence.target != survivor && !self.acknowledged(survivor, revision.index)
            })
    }

    /// Every revocation the entry at `index` committed, in slot order.
    pub fn at(&self, index: u64) -> impl Iterator<Item = (MeshRevision, &MeshRevocation)> + '_ {
        self.revocations
            .range(
                MeshRevision::at(index)..=MeshRevision {
                    index,
                    slot: u32::MAX,
                },
            )
            .map(|(&revision, fence)| (revision, fence))
    }

    /// The newest log index that committed a revocation.
    pub fn latest_index(&self) -> Option<u64> {
        self.revocations
            .keys()
            .next_back()
            .map(|revision| revision.index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence(node: u128) -> MeshRevocation {
        MeshRevocation {
            target: NodeActor {
                node_id: Uuid::from_u128(node),
                incarnation: 1,
            },
            public_key: format!("key-{node}"),
            cleaned: None,
            recovery_incarnation: None,
        }
    }

    fn journal(entries: &[(u64, u32, u128)]) -> MeshFences {
        MeshFences {
            revocations: entries
                .iter()
                .map(|&(index, slot, node)| (MeshRevision { index, slot }, fence(node)))
                .collect(),
            read_back: BTreeMap::new(),
        }
    }

    #[test]
    fn revocations_one_entry_commits_share_its_index_in_slots() {
        // Slot 0 keeps the bare index as its key, so every existing journal
        // encodes and decodes exactly as before.
        let ordinary = journal(&[(3, 0, 1), (7, 0, 2)]);
        let json = serde_json::to_value(&ordinary).unwrap();
        assert_eq!(
            json["revocations"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["3", "7"]
        );
        assert_eq!(
            serde_json::from_value::<MeshFences>(json).unwrap(),
            ordinary
        );

        let cut = journal(&[(3, 0, 1), (9, 0, 4), (9, 1, 5), (9, 2, 6)]);
        assert!(cut.valid());
        let json = serde_json::to_string(&cut).unwrap();
        assert!(json.contains("\"9.1\"") && json.contains("\"9.2\""));
        assert_eq!(serde_json::from_str::<MeshFences>(&json).unwrap(), cut);
        assert_eq!(cut.latest_index(), Some(9));
        assert_eq!(
            cut.at(9)
                .map(|(revision, fence)| (revision.slot, fence.target.node_id))
                .collect::<Vec<_>>(),
            (0..3)
                .map(|slot| (slot, Uuid::from_u128(4 + u128::from(slot))))
                .collect::<Vec<_>>()
        );
        assert_eq!(cut.at(8).count(), 0);

        // One read-back through the index acknowledges every slot at it, and
        // one through an earlier index acknowledges none of them.
        let survivor = NodeActor {
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let mut read = cut.clone();
        read.read_back.insert(
            survivor.node_id,
            MeshReadBack {
                incarnation: 1,
                through: 8,
            },
        );
        assert!(read.needs_ack(survivor, 9));
        assert!(!read.needs_ack(survivor, 8));
        read.read_back.get_mut(&survivor.node_id).unwrap().through = 9;
        assert!(!read.needs_ack(survivor, 9));
        for node in 4..=6 {
            assert!(!cut.allows(fence(node).target, "fresh"));
            assert!(!cut.allows(survivor, &format!("key-{node}")));
        }
        assert!(cut.allows(survivor, "key-2"));
    }

    #[test]
    fn a_revision_has_one_key_and_slots_fill_in_order_for_distinct_nodes() {
        for key in ["9.0", "09", "9.01", "9.", ".1", "9.1.1", "9.-1", "x", ""] {
            let json = format!(
                r#"{{"revocations":{{"{key}":{}}},"read_back":{{}}}}"#,
                serde_json::to_string(&fence(1)).unwrap()
            );
            assert!(serde_json::from_str::<MeshFences>(&json).is_err(), "{key}");
        }
        for gap in [
            &[(9, 1, 4)][..],
            &[(9, 0, 4), (9, 2, 5)],
            &[(9, 0, 4), (9, 1, 4)],
            &[(0, 0, 4)],
        ] {
            assert!(!journal(gap).valid(), "{gap:?}");
        }
        assert!(journal(&[(9, 0, 4), (9, 1, 5), (10, 0, 4)]).valid());
    }
}
