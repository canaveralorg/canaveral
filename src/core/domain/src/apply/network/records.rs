//! Network's typed view of its own record families.
//!
//! Network reads these records through [`OwnerView`] and stages them through
//! [`Plan::stage`] only. Each key below is private to this module, so no
//! other owner can name one of these records through a typed key; Network's
//! own files outside `apply::network` (`apply::project_network` and
//! `apply::project_endpoints`) use the read and stage functions below, and
//! other owners use Network's facade. The boundary check's `recordFamilies`
//! entries fail any other domain file that names one of these families.
//!
//! The payloads keep their stored encoding: each key maps to the same
//! [`RecordKey`] variant and each value to the same [`Record`] variant as
//! before, so the SQLite rows and snapshots are byte-identical.

use crate::apply::scope::{OwnedKey, Owner, OwnerView, Staged};
use crate::apply::*;

/// Declares a private Network key over one [`RecordKey`] variant whose value
/// is stored as one [`Record`] variant, with a read and a stage function.
/// Staging `None` prunes the row.
macro_rules! network_record {
    (
        $(#[$doc:meta])*
        $key:ident($($field:ident: $inner:ty),+) => $variant:ident, $value:ty, $record:ident;
        read $read:ident; stage $stage:ident
    ) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        struct $key($($inner),+);

        impl OwnedKey for $key {
            const OWNER: Owner = Owner::Network;
            type Value = Option<$value>;

            fn record_key(&self) -> RecordKey {
                let Self($($field),+) = *self;
                RecordKey::$variant($($field),+)
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                match record {
                    Record::$record(value) => Ok(Some(value)),
                    _ => Err(StoreError::Corrupt),
                }
            }

            fn encode(value: Self::Value) -> Record {
                value.map_or(Record::Pruned, Record::$record)
            }
        }

        $(#[$doc])*
        pub(in crate::apply) fn $read(
            view: &OwnerView<'_>,
            $($field: $inner),*
        ) -> StorageResult<Option<$value>> {
            Ok(view.get(&$key($($field),*))?.flatten())
        }

        $(#[$doc])*
        /// Staging `None` prunes it.
        pub(in crate::apply) fn $stage($($field: $inner,)* value: Option<$value>) -> Staged {
            Staged::new($key($($field),*), value)
        }
    };
}

// The unit-variant keys spell their `RecordKey` without fields.
macro_rules! network_unit_record {
    (
        $(#[$doc:meta])*
        $key:ident => $variant:ident, $value:ty, $record:ident;
        read $read:ident; stage $stage:ident
    ) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        struct $key;

        impl OwnedKey for $key {
            const OWNER: Owner = Owner::Network;
            type Value = Option<$value>;

            fn record_key(&self) -> RecordKey {
                RecordKey::$variant
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                match record {
                    Record::$record(value) => Ok(Some(value)),
                    _ => Err(StoreError::Corrupt),
                }
            }

            fn encode(value: Self::Value) -> Record {
                value.map_or(Record::Pruned, Record::$record)
            }
        }

        $(#[$doc])*
        pub(in crate::apply) fn $read(view: &OwnerView<'_>) -> StorageResult<Option<$value>> {
            Ok(view.get(&$key)?.flatten())
        }

        $(#[$doc])*
        /// Staging `None` prunes it.
        pub(in crate::apply) fn $stage(value: Option<$value>) -> Staged {
            Staged::new($key, value)
        }
    };
}

network_record!(
    /// A project's network: its slot and per-host slices.
    ProjectNetworkKey(project: ProjectScope) => ProjectNetwork, ProjectNetwork, ProjectNetwork;
    read project_network; stage stage_project_network
);
network_record!(
    /// The projects with a slice on a host.
    ProjectNetworkHostKey(node: Uuid) => ProjectNetworkHost, Vec<ProjectScope>, ProjectNetworkHost;
    read host_networks; stage stage_host_networks
);
network_unit_record!(
    /// The project slots in use.
    ProjectNetworkSlotsKey => ProjectNetworkSlots, Vec<u8>, ProjectNetworkSlots;
    read network_slots; stage stage_network_slots
);
network_unit_record!(
    /// The last slice generation issued.
    ProjectNetworkSequenceKey => ProjectNetworkSequence, Version, ExecutionRevision;
    read network_sequence; stage stage_network_sequence
);
// Ingress still stages its own routes and claims through raw keys until
// CVRL-100 converts it; `ingress_sources` only reads them.
network_record!(
    /// The ingress routes a project claimed.
    #[allow(dead_code)]
    IngressProjectKey(project: ProjectScope) => IngressProject, Vec<Object>, IngressRoutes;
    read ingress_project_routes; stage stage_ingress_project_routes
);
network_record!(
    /// The ingress claim of one route.
    #[allow(dead_code)]
    IngressClaimKey(route: Object) => IngressClaim, Box<IngressClaim>, IngressClaim;
    read ingress_claim; stage stage_ingress_claim
);

/// A node's mesh placement admission. A row of another kind under the key
/// reads as no admission, as the placement gate always read it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MeshAdmissionKey(Uuid);

impl OwnedKey for MeshAdmissionKey {
    const OWNER: Owner = Owner::Network;
    type Value = Option<MeshPlacementAdmission>;

    fn record_key(&self) -> RecordKey {
        RecordKey::MeshPlacementAdmission(self.0)
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        Ok(match record {
            Record::MeshPlacementAdmission(grant) => Some(grant),
            _ => None,
        })
    }

    fn encode(value: Self::Value) -> Record {
        value.map_or(Record::Pruned, Record::MeshPlacementAdmission)
    }
}

/// A node's mesh placement admission, if one is held.
pub(in crate::apply) fn mesh_admission(
    view: &OwnerView<'_>,
    node: Uuid,
) -> StorageResult<Option<MeshPlacementAdmission>> {
    Ok(view.get(&MeshAdmissionKey(node))?.flatten())
}

/// Stages a node's mesh placement admission.
pub(in crate::apply) fn stage_mesh_admission(node: Uuid, grant: MeshPlacementAdmission) -> Staged {
    Staged::new(MeshAdmissionKey(node), Some(grant))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryTransaction;

    const PROJECT: ProjectScope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };

    #[test]
    fn network_records_stage_their_stored_keys_as_network() {
        let network = ProjectNetwork {
            slot: 3,
            slices: Default::default(),
        };
        let node = Uuid::from_u128(4);
        let writes = [
            stage_project_network(PROJECT, Some(network.clone())),
            stage_project_network(PROJECT, None),
            stage_host_networks(node, Some(vec![PROJECT])),
            stage_network_slots(Some(vec![3])),
            stage_network_sequence(Some(7)),
        ]
        .map(Staged::into_write);
        assert_eq!(
            writes,
            [
                (
                    RecordKey::ProjectNetwork(PROJECT),
                    Record::ProjectNetwork(network)
                ),
                (RecordKey::ProjectNetwork(PROJECT), Record::Pruned),
                (
                    RecordKey::ProjectNetworkHost(node),
                    Record::ProjectNetworkHost(vec![PROJECT])
                ),
                (
                    RecordKey::ProjectNetworkSlots,
                    Record::ProjectNetworkSlots(vec![3])
                ),
                (
                    RecordKey::ProjectNetworkSequence,
                    Record::ExecutionRevision(7)
                ),
            ]
        );
        for (key, _) in &writes {
            assert_eq!(scope::key_owner(key), Owner::Network, "{key:?}");
        }
    }

    #[test]
    fn network_records_read_through_the_owner_view() {
        let mut tx = MemoryTransaction::default();
        tx.put(
            RecordKey::ProjectNetworkSequence,
            Record::ExecutionRevision(5),
        )
        .unwrap();
        tx.put(RecordKey::ProjectNetworkSlots, Record::ExecutionRevision(1))
            .unwrap();
        tx.put(
            RecordKey::MeshPlacementAdmission(Uuid::from_u128(9)),
            Record::ExecutionRevision(1),
        )
        .unwrap();
        let staged = [stage_network_sequence(None).into_write()];
        assert_eq!(network_sequence(&OwnerView::reader(&tx)).unwrap(), Some(5));
        assert_eq!(
            network_sequence(&OwnerView::new(&tx, &staged)).unwrap(),
            None
        );
        assert!(matches!(
            network_slots(&OwnerView::reader(&tx)),
            Err(StoreError::Corrupt)
        ));
        // A foreign row under the admission key reads as no admission.
        assert_eq!(
            mesh_admission(&OwnerView::reader(&tx), Uuid::from_u128(9)).unwrap(),
            None
        );
    }
}
