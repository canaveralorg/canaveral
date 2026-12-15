//! A project's private network: the cluster pool, its per-host slices and the
//! addresses retired from them. The record adapter in `apply` reads and
//! writes these values; this module owns their shape.

use crate::{NodeActor, ProjectScope, Version};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use uuid::Uuid;

/// The dedicated cluster pool gives 256 projects one /20 each. A project
/// has 64 host slices (/26), with 61 workload addresses per slice.
pub(crate) const POOL: u32 = u32::from_be_bytes([10, 128, 0, 0]);
pub(crate) const PROJECT_PREFIX: u8 = 20;
pub(crate) const HOST_PREFIX: u8 = 26;
pub(crate) const HOST_SLOTS: u8 = 1 << (HOST_PREFIX - PROJECT_PREFIX);
pub(crate) const ENDPOINT_OFFSETS: std::ops::Range<u8> = 2..63;
pub const MAX_HOST_PROJECT_NETWORKS: usize = 8;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectNetwork {
    pub(crate) slot: u8,
    #[serde(deserialize_with = "numbered_slots")]
    pub(crate) slices: BTreeMap<u8, Slice>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Slice {
    pub(crate) node: NodeActor,
    pub(crate) generation: Version,
    pub(crate) members: BTreeMap<Uuid, u8>,
    #[serde(default)]
    pub(crate) routed: bool,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "numbered_slots"
    )]
    pub(crate) retired: BTreeMap<u8, Version>,
}

// Snapshot rows are tagged envelopes. Their buffered maps retain JSON
// object keys as strings, including keys serialized from numeric slots.
fn numbered_slots<'de, D, V>(decoder: D) -> Result<BTreeMap<u8, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    BTreeMap::<String, V>::deserialize(decoder)?
        .into_iter()
        .map(|(key, value)| {
            let slot = key.parse::<u8>().map_err(serde::de::Error::custom)?;
            if slot.to_string() != key {
                return Err(serde::de::Error::custom(
                    "noncanonical project network slot",
                ));
            }
            Ok((slot, value))
        })
        .collect()
}

/// A generation binds authority and cleanup to one incarnation of a slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectNetworkSlice {
    pub node: NodeActor,
    pub generation: Version,
    pub base: Ipv4Addr,
    pub prefix: u8,
    pub empty: bool,
    pub routed: bool,
}

/// Cleanup evidence binds a previous address use to a reservation revision
/// within the exact slice generation and host incarnation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetiredProjectAddress {
    pub generation: Version,
    pub retirement: Version,
    pub address: Ipv4Addr,
}

impl ProjectNetwork {
    pub(crate) fn base(&self, host_slot: u8) -> u32 {
        POOL + (u32::from(self.slot) << (32 - PROJECT_PREFIX))
            + (u32::from(host_slot) << (32 - HOST_PREFIX))
    }

    pub(crate) fn slice(&self, node: Uuid) -> Option<(u8, &Slice)> {
        self.slices
            .iter()
            .find_map(|(&slot, slice)| (slice.node.node_id == node).then_some((slot, slice)))
    }

    pub fn slices(&self) -> impl Iterator<Item = ProjectNetworkSlice> + '_ {
        self.slices
            .iter()
            .map(|(&slot, slice)| ProjectNetworkSlice {
                node: slice.node,
                generation: slice.generation,
                base: self.base(slot).into(),
                prefix: HOST_PREFIX,
                empty: slice.members.is_empty(),
                routed: slice.routed,
            })
    }

    pub fn retired_addresses(
        &self,
        node: NodeActor,
    ) -> impl Iterator<Item = RetiredProjectAddress> + '_ {
        self.slice(node.node_id)
            .filter(|(_, slice)| slice.node == node)
            .into_iter()
            .flat_map(move |(slot, slice)| {
                slice
                    .retired
                    .iter()
                    .map(move |(&offset, &retirement)| RetiredProjectAddress {
                        generation: slice.generation,
                        retirement,
                        address: (self.base(slot) + u32::from(offset)).into(),
                    })
            })
    }

    pub(crate) fn assignments(&self) -> impl Iterator<Item = (NodeActor, Uuid)> + '_ {
        self.slices.values().flat_map(|slice| {
            slice
                .members
                .keys()
                .map(|&assignment| (slice.node, assignment))
        })
    }

    pub fn address(&self, node: NodeActor, assignment: Uuid) -> Option<Ipv4Addr> {
        let (slot, slice) = self.slice(node.node_id)?;
        if slice.node != node {
            return None;
        }
        let offset = slice.members.get(&assignment)?;
        Some((self.base(slot) + u32::from(*offset)).into())
    }

    /// The address of a consumer's own reservation `assignment` on the exact
    /// incarnation `node`, or `None` when the consumer is outside this
    /// network.
    pub fn consumer_address(&self, node: NodeActor, assignment: Uuid) -> Option<Ipv4Addr> {
        self.address(node, assignment)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostProjectNetwork {
    pub project: ProjectScope,
    pub slice: ProjectNetworkSlice,
    pub retired: Vec<RetiredProjectAddress>,
}

/// Reject workload ranges that intersect the committed routing pool.
pub fn disjoint_workload_range(base: Ipv4Addr, prefix: u8) -> bool {
    (16..=28).contains(&prefix)
        && u32::from(base) & (u32::MAX >> prefix) == 0
        && u32::from(base) >> 20 != POOL >> 20
}

pub(crate) fn ingress_address_conflicts(address: Ipv4Addr) -> bool {
    u32::from(address) >> 20 == POOL >> 20
}
