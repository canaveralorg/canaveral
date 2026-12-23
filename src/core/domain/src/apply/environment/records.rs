//! Environment's typed view of its own record families: the queue and
//! per-scope service counters, quota policies, ceilings and held usage, lease
//! assignments, preemption holds and their trigger index, terminal history,
//! shape indexes, refusal counters and request generations.
//!
//! Environment reads these records through [`OwnerView`] and stages them
//! through [`Plan::stage`] only. Each key below is built inside Environment,
//! so no other owner can name one of these records through a typed key;
//! other owners use the ports in `apply::environment` (`Quota`, `Holds`,
//! `lease_facts`, `live_lease`, `usage`, `policy`) and Environment's queries.
//!
//! The payloads keep their stored encoding: each key maps to the same
//! [`RecordKey`] variant and each value to the same [`Record`] variant as
//! before, so the SQLite rows and snapshots are byte-identical.
//!
//! Environment's subjects (requests and the waiting, terminal, rank, shape
//! and hold-deadline indexes) are still read and written as subjects.

use super::*;
use crate::apply::scope::{OwnedKey, Owner, OwnerView, Staged};
use std::collections::VecDeque;

/// A project's refusal counter for the current minute.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RefusalRow {
    pub minute: u64,
    pub count: u16,
}

/// A project's terminal history: request IDs with their terminal objects,
/// oldest first.
pub(super) type History = VecDeque<(Uuid, Object)>;

/// The values Environment's records hold, each with its one stored encoding.
trait EnvironmentValue: Sized {
    fn decode(record: Record) -> StorageResult<Self>;
    fn encode(self) -> Record;
}

/// Declares the codec of a value stored as one [`Record`] variant.
macro_rules! environment_value {
    ($value:ty => $variant:ident) => {
        impl EnvironmentValue for $value {
            fn decode(record: Record) -> StorageResult<Self> {
                match record {
                    Record::$variant(value) => Ok(value),
                    _ => Err(StoreError::Corrupt),
                }
            }

            fn encode(self) -> Record {
                Record::$variant(self)
            }
        }
    };
}

environment_value!(Queue => EphemeralQueue);
environment_value!(Service => EphemeralService);
environment_value!(EphemeralUsage => EphemeralUsage);
environment_value!(EphemeralPolicy => EphemeralPolicy);
environment_value!(Hold => EphemeralHold);
environment_value!(HoldRef => EphemeralHoldRef);
environment_value!(Object => EphemeralObject);
environment_value!(History => EphemeralHistory);
environment_value!(u32 => EphemeralShapeCount);
environment_value!(Uuid => EphemeralShapeId);
environment_value!(u64 => EphemeralGeneration);

impl EnvironmentValue for RefusalRow {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::EphemeralRefusals { minute, count } => Ok(Self { minute, count }),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::EphemeralRefusals {
            minute: self.minute,
            count: self.count,
        }
    }
}

/// Declares a sealed Environment key over one [`RecordKey`] variant.
macro_rules! environment_key {
    ($(#[$doc:meta])* $name:ident($($field:ident: $inner:ty),*) => $variant:ident, $value:ty) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(super) struct $name { $($field: $inner),* }

        impl $name {
            pub(super) fn new($($field: $inner),*) -> Self {
                Self { $($field),* }
            }
        }

        impl OwnedKey for $name {
            const OWNER: Owner = Owner::Environment;
            type Value = $value;

            fn record_key(&self) -> RecordKey {
                RecordKey::$variant($(self.$field),*)
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                <$value as EnvironmentValue>::decode(record)
            }

            fn encode(value: Self::Value) -> Record {
                <$value as EnvironmentValue>::encode(value)
            }
        }
    };
}

environment_key!(
    /// The request object a lease ID is assigned to.
    AssignmentKey(lease_id: Uuid) => EphemeralAssignment, Object
);
environment_key!(
    /// The policy an organisation or project configured.
    PolicyKey(scope: EphemeralScope) => EphemeralPolicy, EphemeralPolicy
);
environment_key!(
    /// The ceiling an operator set for an organisation.
    CeilingKey(organisation: Uuid) => EphemeralCeiling, EphemeralPolicy
);
environment_key!(
    /// The quota an organisation or project holds.
    UsageKey(scope: EphemeralScope) => EphemeralUsage, EphemeralUsage
);
environment_key!(
    /// The fair-share counters of an organisation or project.
    ServiceKey(scope: EphemeralScope) => EphemeralService, Service
);
environment_key!(
    /// A project's terminal history.
    HistoryKey(project: ProjectScope) => EphemeralHistory, History
);
environment_key!(
    /// How many shapes a project's waiting requests use.
    ShapeCountKey(project: ProjectScope) => EphemeralShapeCount, u32
);
environment_key!(
    /// A project's refusal counter.
    RefusalsKey(project: ProjectScope) => EphemeralRefusals, RefusalRow
);
environment_key!(
    /// The last generation a project assigned.
    GenerationKey(project: ProjectScope) => EphemeralGeneration, u64
);
environment_key!(
    /// The preemption hold on a node.
    HoldKey(node: Uuid) => EphemeralHold, Hold
);
environment_key!(
    /// The hold a waiting request triggered, by request object.
    TriggerKey(request: Object) => EphemeralTrigger, HoldRef
);

/// The installation's queue counters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct QueueKey;

impl OwnedKey for QueueKey {
    const OWNER: Owner = Owner::Environment;
    type Value = Queue;

    fn record_key(&self) -> RecordKey {
        RecordKey::EphemeralQueue
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        Queue::decode(record)
    }

    fn encode(value: Self::Value) -> Record {
        value.encode()
    }
}

/// The sequence a project gave one request shape.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ShapeIdKey {
    project: ProjectScope,
    fit: String,
}

impl ShapeIdKey {
    pub(super) fn new(project: ProjectScope, fit: String) -> Self {
        Self { project, fit }
    }
}

impl OwnedKey for ShapeIdKey {
    const OWNER: Owner = Owner::Environment;
    type Value = Uuid;

    fn record_key(&self) -> RecordKey {
        RecordKey::EphemeralShapeId {
            project: self.project,
            fit: self.fit.clone(),
        }
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        Uuid::decode(record)
    }

    fn encode(value: Self::Value) -> Record {
        value.encode()
    }
}

/// Reads one of Environment's records as committed in `reader`.
pub(super) fn get<K: OwnedKey>(reader: &impl Reader, key: &K) -> StorageResult<Option<K::Value>> {
    OwnerView::reader(reader).get(key)
}

/// Whether any row is held under one of Environment's keys in `reader`.
pub(super) fn contains<K: OwnedKey>(reader: &impl Reader, key: &K) -> StorageResult<bool> {
    OwnerView::reader(reader).contains(key)
}

pub(crate) fn memory_assignment_ids(
    rows: &std::collections::BTreeMap<RecordKey, Record>,
    after: Option<Uuid>,
    limit: usize,
) -> StorageResult<Vec<Uuid>> {
    use std::ops::Bound::{Excluded, Included};

    let start = after.map_or(
        Included(RecordKey::EphemeralAssignment(Uuid::nil())),
        |id| Excluded(RecordKey::EphemeralAssignment(id)),
    );
    let end = Included(RecordKey::EphemeralAssignment(Uuid::from_u128(u128::MAX)));
    rows.range((start, end))
        .take(limit)
        .map(|(key, _)| match key {
            RecordKey::EphemeralAssignment(id) => Ok(*id),
            _ => Err(StoreError::Corrupt),
        })
        .collect()
}

/// Stages a write of one of Environment's records.
pub(super) fn stage<K: OwnedKey>(plan: &mut Plan, key: K, value: K::Value) {
    plan.stage(Staged::new(key, value));
}

/// Stages the removal of one of Environment's records.
pub(super) fn stage_prune<K: OwnedKey>(plan: &mut Plan, key: K) {
    let key = key.record_key();
    #[cfg(any(test, feature = "testing"))]
    plan.ported.push(key.clone());
    plan.put(key, Record::Pruned);
}

/// Writes one of Environment's records to `tx` directly, as maintenance
/// does.
pub(super) fn put_now<K: OwnedKey>(
    tx: &mut impl Transaction,
    key: K,
    value: K::Value,
) -> StorageResult<()> {
    tx.put(key.record_key(), K::encode(value))
}

/// Removes one of Environment's records from `tx` directly, as maintenance
/// does.
pub(super) fn prune_now<K: OwnedKey>(tx: &mut impl Transaction, key: K) -> StorageResult<()> {
    tx.put(key.record_key(), Record::Pruned)
}
