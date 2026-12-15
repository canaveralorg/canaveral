//! Container apply handlers: service readiness and remote placement.
//!
//! This is `crate::apply::container`, distinct from the crate-level
//! container specification module.
//!
//! Container reads and stages its own records only through the typed keys
//! below: a service's tracked runs, restart state, protection class, restart
//! streaks and retiring replica span through [`ServiceView`], which is built
//! for a service object only, and the remote placement progress and probe
//! health that Container owns for every permanent object through
//! [`progress`] and [`health`]. The keys and encodings are the stored ones,
//! so rows and snapshots are unchanged.

pub(in crate::apply) mod placement;
pub(in crate::apply) mod readiness;
pub(in crate::apply) mod restart;

use crate::apply::scope::{OwnedKey, Owner, OwnerView, Staged};
use crate::apply::*;
use readiness::Health;

/// A service slot's run of confirmed exits at one generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct RestartStreak {
    pub generation: Version,
    pub count: u32,
}

/// The values Container's records hold, each with its one stored encoding.
trait ContainerValue: Sized {
    fn decode(record: Record) -> StorageResult<Self>;
    fn encode(self) -> Record;
}

/// Declares the codec of a value stored as one [`Record`] variant.
macro_rules! container_value {
    ($value:ty => $variant:ident) => {
        impl ContainerValue for $value {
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

container_value!(Vec<PermanentRun> => PermanentRuns);
container_value!(PermanentRestart => PermanentRestart);
container_value!(PermanentProtection => PermanentProtection);
container_value!(u16 => ServiceReplicaSpan);
container_value!(RemoteProgress => RemoteProgress);

impl ContainerValue for Health {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::ServiceHealth(health) => Ok(*health),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::ServiceHealth(Box::new(self))
    }
}

impl ContainerValue for RestartStreak {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::ServiceRestartStreak { generation, count } => Ok(Self { generation, count }),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::ServiceRestartStreak {
            generation: self.generation,
            count: self.count,
        }
    }
}

/// Declares a Container key over one [`RecordKey`] variant. Its fields are
/// private, so only this module builds one; a `None` value prunes the row.
macro_rules! container_key {
    ($(#[$doc:meta])* $name:ident($($field:ident: $inner:ty),+) => $variant:ident, $value:ty) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        struct $name($($inner),+);

        impl OwnedKey for $name {
            const OWNER: Owner = Owner::Container;
            type Value = Option<$value>;

            fn record_key(&self) -> RecordKey {
                let Self($($field),+) = *self;
                RecordKey::$variant($($field),+)
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                <$value as ContainerValue>::decode(record).map(Some)
            }

            fn encode(value: Self::Value) -> Record {
                value.map_or(Record::Pruned, ContainerValue::encode)
            }
        }
    };
}

container_key!(
    /// The runs tracked for a service.
    RunsKey(object: Object) => PermanentRuns, Vec<PermanentRun>
);
container_key!(
    /// The exit restart state of one service replica slot.
    RestartKey(object: Object, replica: u16) => PermanentRestart, PermanentRestart
);
container_key!(
    /// A service's protection class.
    ProtectionKey(object: Object) => PermanentProtection, PermanentProtection
);
container_key!(
    /// The confirmed exits of one service replica slot.
    RestartStreakKey(object: Object, replica: u16) => ServiceRestartStreak, RestartStreak
);
container_key!(
    /// The replica span a scaled-down service still retires.
    ReplicaSpanKey(object: Object) => ServiceReplicaSpan, u16
);
container_key!(
    /// Remote placement progress of one replica slot.
    ProgressKey(object: Object, replica: u16) => RemoteProgress, RemoteProgress
);
container_key!(
    /// The probe health an execution reported, by report permit.
    HealthKey(permit: Version) => ServiceHealth, Health
);

/// Container's typed read and staging port for one service's by-kind
/// records: its tracked runs, its replicas' restart state and restart
/// streaks, its protection class and its retiring replica span. It is built
/// only for a service object, so it cannot name another kind's rows; the
/// generic permanent flow keeps writing those.
#[derive(Clone, Copy, Debug)]
pub(in crate::apply) struct ServiceView {
    object: Object,
}

impl ServiceView {
    /// The view of `object`, or `None` when it is not a service.
    pub(in crate::apply) fn of(object: Object) -> Option<Self> {
        matches!(
            object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service,
                ..
            }
        )
        .then_some(Self { object })
    }

    /// Stages the service's tracked runs; `None` prunes them.
    pub(in crate::apply) fn runs(self, runs: Option<Vec<PermanentRun>>) -> Staged {
        Staged::new(RunsKey(self.object), runs)
    }

    /// One replica's restart state.
    pub(in crate::apply) fn restart(
        self,
        view: &OwnerView<'_>,
        replica: u16,
    ) -> StorageResult<Option<PermanentRestart>> {
        Ok(view.get(&RestartKey(self.object, replica))?.flatten())
    }

    /// Stages one replica's restart state; `None` prunes it.
    pub(in crate::apply) fn stage_restart(
        self,
        replica: u16,
        restart: Option<PermanentRestart>,
    ) -> Staged {
        Staged::new(RestartKey(self.object, replica), restart)
    }

    /// Stages the service's protection class; `None` prunes it.
    pub(in crate::apply) fn protection(self, protection: Option<PermanentProtection>) -> Staged {
        Staged::new(ProtectionKey(self.object), protection)
    }

    /// One replica slot's restart streak.
    pub(in crate::apply) fn restart_streak(
        self,
        view: &OwnerView<'_>,
        replica: u16,
    ) -> StorageResult<Option<RestartStreak>> {
        Ok(view.get(&RestartStreakKey(self.object, replica))?.flatten())
    }

    /// Stages one replica slot's restart streak; `None` prunes it.
    pub(in crate::apply) fn stage_restart_streak(
        self,
        replica: u16,
        streak: Option<RestartStreak>,
    ) -> Staged {
        Staged::new(RestartStreakKey(self.object, replica), streak)
    }

    /// The replica span the service still retires, if one is stored.
    pub(in crate::apply) fn replica_span(self, view: &OwnerView<'_>) -> StorageResult<Option<u16>> {
        Ok(view.get(&ReplicaSpanKey(self.object))?.flatten())
    }

    /// Stages the retiring replica span; `None` prunes it.
    pub(in crate::apply) fn stage_replica_span(self, span: Option<u16>) -> Staged {
        Staged::new(ReplicaSpanKey(self.object), span)
    }
}

/// One replica slot's remote placement progress. Container owns it for
/// every permanent object.
pub(in crate::apply) fn progress(
    view: &OwnerView<'_>,
    object: Object,
    replica: u16,
) -> StorageResult<Option<RemoteProgress>> {
    Ok(view.get(&ProgressKey(object, replica))?.flatten())
}

/// Stages one replica slot's remote placement progress; `None` prunes it.
pub(in crate::apply) fn stage_progress(
    object: Object,
    replica: u16,
    progress: Option<RemoteProgress>,
) -> Staged {
    Staged::new(ProgressKey(object, replica), progress)
}

/// The probe health reported under `permit`, if any.
pub(in crate::apply) fn health(
    view: &OwnerView<'_>,
    permit: Version,
) -> StorageResult<Option<Health>> {
    Ok(view.get(&HealthKey(permit))?.flatten())
}

/// Stages the probe health reported under `permit`; `None` prunes it.
pub(in crate::apply) fn stage_health(permit: Version, health: Option<Health>) -> Staged {
    Staged::new(HealthKey(permit), health)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(resource_kind: PermanentKind) -> Object {
        Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(1),
                    project_id: Uuid::from_u128(2),
                },
                resource_kind,
            },
            id: Uuid::from_u128(0xc7_0010),
        }
    }

    #[test]
    fn the_service_view_stages_only_service_records_as_container() {
        for kind in [PermanentKind::Vm, PermanentKind::Route] {
            assert!(ServiceView::of(object(kind)).is_none(), "{kind:?}");
        }
        assert!(ServiceView::of(Object {
            collection: Collection::PermanentReconcile,
            id: Uuid::from_u128(0xc7_0010),
        })
        .is_none());

        let service = object(PermanentKind::Service);
        let view = ServiceView::of(service).unwrap();
        let restart = PermanentRestart {
            generation: 2,
            attempts: 1,
            retry_at: Some(3),
        };
        let streak = RestartStreak {
            generation: 2,
            count: 4,
        };
        let writes = [
            view.runs(None),
            view.stage_restart(1, Some(restart)),
            view.protection(Some(PermanentProtection::Local)),
            view.stage_restart_streak(1, Some(streak)),
            view.stage_replica_span(Some(3)),
            stage_health(9, None),
            stage_progress(service, 1, None),
        ]
        .map(Staged::into_write);
        assert_eq!(
            writes,
            [
                (RecordKey::PermanentRuns(service), Record::Pruned),
                (
                    RecordKey::PermanentRestart(service, 1),
                    Record::PermanentRestart(restart)
                ),
                (
                    RecordKey::PermanentProtection(service),
                    Record::PermanentProtection(PermanentProtection::Local)
                ),
                (
                    RecordKey::ServiceRestartStreak(service, 1),
                    Record::ServiceRestartStreak {
                        generation: 2,
                        count: 4
                    }
                ),
                (
                    RecordKey::ServiceReplicaSpan(service),
                    Record::ServiceReplicaSpan(3)
                ),
                (RecordKey::ServiceHealth(9), Record::Pruned),
                (RecordKey::RemoteProgress(service, 1), Record::Pruned),
            ]
        );
        for (key, _) in &writes {
            assert_eq!(scope::key_owner(key), Owner::Container, "{key:?}");
        }
    }

    #[test]
    fn the_service_view_reads_staged_rows_over_committed_ones() {
        let service = object(PermanentKind::Service);
        let view = ServiceView::of(service).unwrap();
        let mut tx = crate::store::MemoryTransaction::default();
        tx.put(
            RecordKey::ServiceRestartStreak(service, 0),
            Record::ServiceRestartStreak {
                generation: 1,
                count: 2,
            },
        )
        .unwrap();
        tx.put(
            RecordKey::ServiceReplicaSpan(service),
            Record::ServiceReplicaSpan(4),
        )
        .unwrap();
        let staged = [view.stage_replica_span(None).into_write()];
        let owner = OwnerView::new(&tx, &staged);
        assert_eq!(
            view.restart_streak(&owner, 0).unwrap(),
            Some(RestartStreak {
                generation: 1,
                count: 2
            })
        );
        assert_eq!(view.replica_span(&owner).unwrap(), None);
        assert_eq!(view.restart(&owner, 0).unwrap(), None);
        tx.put(RecordKey::ServiceHealth(5), Record::ServiceReplicaSpan(1))
            .unwrap();
        assert!(matches!(
            health(&OwnerView::reader(&tx), 5),
            Err(StoreError::Corrupt)
        ));
    }
}
