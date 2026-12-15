//! Negative-compile fixtures for the crate's module boundaries.
//!
//! This module exists only under `cfg(doctest)` and holds doc comments only.
//! Each fixture is a `compile_fail` block that reaches a private path, paired
//! with a twin plain block that reaches the permitted path. Stable rustdoc
//! does not check error codes, so the twin proves that the failure comes from
//! privacy and not from a typo or a missing item.
//!
//! Later owner units add their fixtures here, one heading per boundary, in the
//! same shape.
//!
//! # Persistence facade
//!
//! Storage reaches the record layout through the persistence facade, never
//! through the private `apply` module.
//!
//! ```compile_fail
//! use canaveral_domain::apply::Transaction;
//! ```
//!
//! ```
//! use canaveral_domain::persistence::Transaction;
//! ```
//!
//! # Record layout at the crate root
//!
//! The crate root does not re-export the record layout. Code outside the
//! domain names it through the persistence facade.
//!
//! ```compile_fail
//! use canaveral_domain::RecordKey;
//! ```
//!
//! ```
//! use canaveral_domain::persistence::RecordKey;
//! ```
//!
//! # sealed-protected-execution-keys
//!
//! Only Cluster builds the keys of its protected-execution records. Another
//! crate can decode a stored key through the persistence facade and read its
//! value, but cannot build one.
//!
//! ```compile_fail
//! use canaveral_domain::persistence::{ContactId, RecordKey};
//! let key = RecordKey::HostContact(ContactId(uuid::Uuid::nil()));
//! ```
//!
//! ```
//! use canaveral_domain::persistence::RecordKey;
//! let json = r#"{"kind":"host_contact","value":"00000000-0000-0000-0000-000000000001"}"#;
//! let key: RecordKey = serde_json::from_str(json).unwrap();
//! let RecordKey::HostContact(id) = &key else {
//!     panic!("not a host contact key");
//! };
//! assert_eq!(id.get(), uuid::Uuid::from_u128(1));
//! assert_eq!(serde_json::to_string(&key).unwrap(), json);
//! ```
//!
//! # sealed-storage-keys
//!
//! Only Storage builds the keys of its volume records. Another crate can
//! decode a stored key through the persistence facade and read its value,
//! but cannot build one.
//!
//! These fixtures guard the seal as another crate sees it. The first only
//! shows that the variant's payload is a key type, not a bare version: it
//! would still fail with a public constructor. The second shows that the key
//! type has no public path, so another crate cannot reach its constructor at
//! all. Inside this crate the seal is the constructor's
//! `pub(in crate::apply::storage)` visibility and the newtypes' private
//! fields, which `compile_fail` cannot reach; the unit test
//! `apply::storage::keys::tests::sealed_keys_are_built_inside_storage_only`
//! pins those instead.
//!
//! ```compile_fail
//! use canaveral_domain::persistence::RecordKey;
//! let key = RecordKey::ExecutionVolumes(1);
//! ```
//!
//! ```compile_fail
//! use canaveral_domain::persistence::{ExecutionVolumesKey, RecordKey};
//! let key = RecordKey::ExecutionVolumes(ExecutionVolumesKey::new(1));
//! ```
//!
//! ```
//! use canaveral_domain::persistence::RecordKey;
//! let json = r#"{"kind":"execution_volumes","value":1}"#;
//! let key: RecordKey = serde_json::from_str(json).unwrap();
//! let RecordKey::ExecutionVolumes(id) = &key else {
//!     panic!("not an execution volumes key");
//! };
//! assert_eq!(id.get(), 1);
//! assert_eq!(serde_json::to_string(&key).unwrap(), json);
//! ```
//!
//! # environment-owner-view
//!
//! Environment's records are read through Environment's view. Another crate
//! can name `RecordKey::EphemeralQueue` and fetch its row through the
//! persistence facade, as a storage backend must, but cannot read the
//! queue's counters out of it; it reads them through the query facade.
//!
//! These fixtures document the facade as another crate sees it. They cannot
//! guard the rule inside this crate: the payload's fields were already
//! private to every other crate before they were narrowed from
//! `pub(in crate::apply)` to `pub(in crate::apply::environment)`, so the
//! `compile_fail` block fails either way. Inside this crate the rule is
//! pinned twice. The boundary check's `recordFamilies` entries in
//! `tools/ci/boundaries.json` fail any domain file outside Environment that
//! names one of its record keys (`check-boundaries.test.mjs`: "the committed
//! registry keeps Environment's records inside Environment"), and the unit
//! test
//! `apply::environment::queue::tests::stored_counters_are_private_to_environment`
//! fails when a stored queue or service field is visible to a sibling owner.
//!
//! ```compile_fail
//! use canaveral_domain::persistence::{Reader, Record, RecordKey};
//! fn waiting(reader: &impl Reader) -> u64 {
//!     match reader.get(&RecordKey::EphemeralQueue) {
//!         Ok(Some(Record::EphemeralQueue(queue))) => queue.waiting,
//!         _ => 0,
//!     }
//! }
//! ```
//!
//! ```
//! use canaveral_domain::persistence::Reader;
//! use canaveral_domain::{read_view, Actor, Query, QueryKind, StorageResult, View};
//! fn waiting(reader: &impl Reader, actor: Actor) -> StorageResult<Option<u64>> {
//!     let query = Query {
//!         actor,
//!         at: 0,
//!         kind: QueryKind::EphemeralQueue,
//!     };
//!     Ok(match read_view(reader, query)? {
//!         Ok(versioned) => match versioned.value {
//!             View::EphemeralQueue(summary) => Some(summary.waiting),
//!             _ => None,
//!         },
//!         Err(_) => None,
//!     })
//! }
//! ```
//!
//! # compute-vm-view
//!
//! Only Compute stages a virtual machine's by-kind records, through its
//! `VmView` port in `apply::compute`; another crate reaches Compute through
//! its published spec types only. Inside this crate the seal is the port's
//! `pub(in crate::apply)` visibility and the private fields of its keys,
//! which `compile_fail` cannot reach; the unit test
//! `apply::compute::compute_tests::the_vm_view_stages_only_vm_records_as_compute`
//! pins that it stages VM rows only, under Compute.
//!
//! ```compile_fail
//! use canaveral_domain::apply::compute::VmView;
//! ```
//!
//! ```
//! use canaveral_domain::{VmBoot, VmSpec};
//! ```
//!
//! # container-service-view
//!
//! Only Container reads and stages a service's by-kind records, its restart
//! streaks, retiring replica span, remote placement progress and probe
//! health, through its `ServiceView` port and key functions in
//! `apply::container`; another crate reaches Container through its published
//! spec and wire types only. Inside this crate the seal is the port's
//! `pub(in crate::apply)` visibility and its keys' private fields, which
//! `compile_fail` cannot reach; the unit test
//! `apply::container::tests::the_service_view_stages_only_service_records_as_container`
//! pins that it stages service rows only, under Container, and the boundary
//! check's `recordFamilies` entries fail any other domain file that names
//! `RecordKey::RemoteProgress` or `RecordKey::ServiceHealth`.
//!
//! ```compile_fail
//! use canaveral_domain::apply::container::ServiceView;
//! ```
//!
//! ```
//! use canaveral_domain::{RemoteProgress, ServiceSpec};
//! ```
//!
//! # network-project-view
//!
//! Only Network reads and stages its project network, host slice, slot,
//! slice sequence and mesh admission records, through the read and stage
//! functions of `apply::network::records`, whose keys are private to that
//! module; another crate reaches the project network through Network's
//! published queries only. Inside this crate the boundary check's
//! `recordFamilies` entries fail any domain file outside Network that names
//! one of these record keys, and its Network peer rule fails a Network file
//! other than `apply/network/ports.rs` that names a Cluster key such as
//! `RecordKey::PermanentReservation` or Container's readiness.
//!
//! ```compile_fail
//! use canaveral_domain::apply::network::records::project_network;
//! ```
//!
//! ```
//! use canaveral_domain::network::{host_networks, HostProjectNetwork};
//! ```
