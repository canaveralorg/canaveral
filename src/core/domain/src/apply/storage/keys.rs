//! Storage's typed record keys: volume copies, their identities, floors,
//! usage, attachment grants, recovery audits and image pins.
//!
//! Storage reads these records through [`OwnerView`] and stages them with
//! [`Plan::stage`], so a write made on another owner's plan, such as a
//! node's removal marking its copies stale, is certified as Storage's own.
//!
//! The payloads of the Storage-only [`RecordKey`] variants are sealed: each
//! newtype's field is private and its constructor is visible inside
//! `crate::apply::storage` only, so `RecordKey::ExecutionVolumes(..)` does not
//! compile anywhere else. The serde form of each newtype is that of the
//! value it wraps, so stored bytes, primary keys and snapshot order do not
//! change. Image pins stay unsealed until their remaining test writer moves
//! to Storage's helpers; Storage still stages them through a typed key.
//!
//! [`OwnerView`]: crate::apply::scope::OwnerView
//! [`Plan::stage`]: crate::apply::mutation::Plan::stage

use crate::apply::obj;
use crate::apply::scope::{OwnedKey, Owner};
use crate::{
    Collection, EphemeralScope, Object, PinnedServiceImages, ProjectScope, Record, RecordKey,
    Resource, StorageResult, StoreError, Subject, Timestamp, Version, VolumeCopy,
    VolumeEngineFloor, VolumeRecoveryAction, VolumeRecoveryAudit,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Declares a sealed transparent newtype over a [`RecordKey`] payload.
macro_rules! sealed {
    ($(#[$doc:meta])* $name:ident($inner:ty)) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name($inner);

        impl $name {
            pub(in crate::apply::storage) fn new(value: $inner) -> Self {
                Self(value)
            }

            /// The value the key wraps.
            pub fn get(self) -> $inner {
                self.0
            }
        }
    };
}

/// Implements [`OwnedKey`] for a Storage key: how it names its record, and
/// which record its value is stored as.
macro_rules! owned {
    (
        $key:ty, $value:ty,
        key |$this:ident| $record_key:expr,
        decode $($pattern:pat => $decoded:expr),+;
        encode |$input:ident| $encoded:expr $(,)?
    ) => {
        impl OwnedKey for $key {
            const OWNER: Owner = Owner::Storage;
            type Value = $value;

            fn record_key(&self) -> RecordKey {
                let $this = self;
                $record_key
            }

            fn decode(record: Record) -> StorageResult<$value> {
                match record {
                    $($pattern => Ok($decoded),)+
                    _ => Err(StoreError::Corrupt),
                }
            }

            fn encode($input: $value) -> Record {
                $encoded
            }
        }
    };
}

sealed!(
    /// The key of a volume's copy: the volume object.
    VolumeCopyKey(Object)
);
sealed!(
    /// The key of a copy's identity: the copy ID.
    CopyIdentityKey(Uuid)
);
sealed!(
    /// The key of a node's floor revision: the node ID.
    FloorRevisionKey(Uuid)
);
sealed!(
    /// The key of the volumes granted to an execution: its permit ID.
    ExecutionVolumesKey(Version)
);
sealed!(
    /// The key of an execution's stopped-consumer evidence: its permit ID.
    ConsumerStoppedKey(Version)
);
sealed!(
    /// The key of a project's or organisation's volume usage.
    VolumeUsageKey(EphemeralScope)
);
sealed!(
    /// The key of a node's last volume operation ID: the node ID.
    OperationSequenceKey(Uuid)
);

/// The key of a recovery audit record. Its serde form is the struct variant
/// it replaced, field for field.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct RecoveryAuditKey {
    actor: Uuid,
    operation_id: Uuid,
    object: Object,
    action: VolumeRecoveryAction,
    at: Timestamp,
}

impl RecoveryAuditKey {
    pub(in crate::apply::storage) fn new(
        actor: Uuid,
        operation_id: Uuid,
        object: Object,
        action: VolumeRecoveryAction,
        at: Timestamp,
    ) -> Self {
        Self {
            actor,
            operation_id,
            object,
            action,
            at,
        }
    }
}

/// Who holds a copy ID: a live volume, or nobody since the copy was retired.
/// A retired ID stays taken.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CopyOwner {
    Live(Object),
    Retired,
}

owned!(
    VolumeCopyKey, Option<VolumeCopy>,
    key |key| RecordKey::VolumeCopy(*key),
    decode Record::VolumeCopy(copy) => Some(*copy);
    encode |copy| copy.map_or(Record::Pruned, |copy| Record::VolumeCopy(Box::new(copy))),
);
owned!(
    CopyIdentityKey, CopyOwner,
    key |key| RecordKey::VolumeCopyIdentity(*key),
    decode Record::VolumeCopyOwner(object) => CopyOwner::Live(object), Record::Tombstone => CopyOwner::Retired;
    encode |owner| match owner {
        CopyOwner::Live(object) => Record::VolumeCopyOwner(object),
        CopyOwner::Retired => Record::Tombstone,
    },
);
owned!(
    RecoveryAuditKey, VolumeRecoveryAudit,
    key |key| RecordKey::VolumeRecoveryAudit(*key),
    decode Record::VolumeRecoveryAudit(audit) => audit;
    encode |audit| Record::VolumeRecoveryAudit(audit),
);
owned!(
    FloorRevisionKey, Version,
    key |key| RecordKey::VolumeFloorRevision(*key),
    decode Record::ExecutionRevision(revision) => revision;
    encode |revision| Record::ExecutionRevision(revision),
);
owned!(
    ExecutionVolumesKey, Option<Vec<Object>>,
    key |key| RecordKey::ExecutionVolumes(*key),
    decode Record::VolumeObjects(objects) => Some(objects);
    encode |objects| objects.map_or(Record::Pruned, Record::VolumeObjects),
);
owned!(
    ConsumerStoppedKey, Option<Version>,
    key |key| RecordKey::VolumeConsumerStopped(*key),
    decode Record::ExecutionRevision(permit) => Some(permit);
    encode |permit| permit.map_or(Record::Pruned, Record::ExecutionRevision),
);
owned!(
    VolumeUsageKey, Option<u64>,
    key |key| RecordKey::VolumeUsage(*key),
    decode Record::VolumeBytes(bytes) => Some(bytes);
    encode |bytes| bytes.map_or(Record::Pruned, Record::VolumeBytes),
);
owned!(
    OperationSequenceKey, Version,
    key |key| RecordKey::VolumeOperationSequence(*key),
    decode Record::ExecutionRevision(operation_id) => operation_id;
    encode |operation_id| Record::ExecutionRevision(operation_id),
);

/// The image pin of a permanent service: its object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct PinsKey(pub(in crate::apply::storage) Object);

owned!(
    PinsKey, Option<PinnedServiceImages>,
    key |key| RecordKey::PinnedServiceImages(key.0),
    decode Record::PinnedServiceImages(pins) => Some(pins);
    encode |pins| pins.map_or(Record::Pruned, Record::PinnedServiceImages),
);

/// A volume's row in its project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct VolumeKey(pub(in crate::apply::storage) Object);

owned!(
    VolumeKey, Resource,
    key |key| RecordKey::Subject(Subject::Object(key.0)),
    decode Record::Resource(resource) => resource;
    encode |resource| Record::Resource(resource),
);

/// A volume's row in its project's live set, which lists volumes that are
/// not yet deleted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct LiveKey {
    pub(in crate::apply::storage) project: ProjectScope,
    pub(in crate::apply::storage) volume_id: Uuid,
}

owned!(
    LiveKey, Option<Resource>,
    key |key| RecordKey::Subject(Subject::Object(obj(
        Collection::LiveVolumes {
            project: key.project,
        },
        key.volume_id,
    ))),
    decode Record::Resource(resource) => Some(resource);
    encode |resource| resource.map_or(Record::Pruned, Record::Resource),
);

/// A consumer's reference to a volume of its project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct ReferenceKey {
    pub(in crate::apply::storage) project: ProjectScope,
    pub(in crate::apply::storage) volume_id: Uuid,
    /// The consumer's row in the references collection.
    pub(in crate::apply::storage) consumer: Uuid,
}

owned!(
    ReferenceKey, Option<Object>,
    key |key| RecordKey::Subject(Subject::Object(obj(
        Collection::VolumeReferences {
            project: key.project,
            volume_id: key.volume_id,
        },
        key.consumer,
    ))),
    decode Record::Grant(consumer) => Some(consumer);
    encode |consumer| consumer.map_or(Record::Pruned, Record::Grant),
);

/// A volume's engine floor on the node holding its copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct FloorKey {
    pub(in crate::apply::storage) node_id: Uuid,
    pub(in crate::apply::storage) volume_id: Uuid,
}

owned!(
    FloorKey, VolumeEngineFloor,
    key |key| RecordKey::Subject(Subject::Object(obj(
        Collection::VolumeEngineFloors {
            node_id: key.node_id,
        },
        key.volume_id,
    ))),
    decode Record::VolumeEngineFloor(floor) => floor;
    encode |floor| Record::VolumeEngineFloor(floor),
);

/// Storage keys for tests outside Storage, which cannot build them.
#[cfg(test)]
pub(in crate::apply) mod testing {
    use super::*;

    pub(in crate::apply) fn usage(scope: EphemeralScope) -> RecordKey {
        VolumeUsageKey::new(scope).record_key()
    }

    pub(in crate::apply) fn copy_identity(copy_id: Uuid) -> RecordKey {
        CopyIdentityKey::new(copy_id).record_key()
    }

    pub(in crate::apply) fn recovery_audit(
        actor: Uuid,
        operation_id: Uuid,
        object: Object,
        action: VolumeRecoveryAction,
        at: Timestamp,
    ) -> RecordKey {
        RecoveryAuditKey::new(actor, operation_id, object, action, at).record_key()
    }
}

#[cfg(test)]
mod tests {
    /// This file's own source, so the test can pin the visibility that seals
    /// Storage's keys: a `compile_fail` doctest runs outside the crate and
    /// cannot try to build a key from another module of this crate.
    const SOURCE: &str = include_str!("keys.rs");

    #[test]
    fn sealed_keys_are_built_inside_storage_only() {
        let constructor = concat!("fn ", "new(");
        let constructors: Vec<&str> = SOURCE
            .lines()
            .map(str::trim)
            .filter(|line| line.contains(constructor) && !line.contains('"'))
            .collect();
        // The `sealed!` macro's constructor and the recovery audit key's.
        assert_eq!(constructors.len(), 2, "{constructors:?}");
        for line in constructors {
            assert!(
                line.starts_with(concat!("pub(in crate::apply::storage) ", "fn new(")),
                "a Storage key constructor is visible outside Storage: {line}"
            );
        }

        let lines: Vec<&str> = SOURCE.lines().map(str::trim).collect();
        // The macro's newtype field stays private, so the tuple constructor
        // is no back door.
        assert!(lines.contains(&"pub struct $name($inner);"));
        // The recovery audit key's fields stay private.
        for field in ["actor", "operation_id", "object", "action", "at"] {
            assert!(!lines
                .iter()
                .any(|line| line.starts_with("pub") && line.contains(&format!(" {field}: "))));
        }
        // ExecutionVolumes is one of the sealed newtypes.
        assert!(lines.contains(&"ExecutionVolumesKey(Version)"));
    }
}
