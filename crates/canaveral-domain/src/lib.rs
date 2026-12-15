#![forbid(unsafe_code)]

//! Phase 0 types and deterministic state machine. See docs/core/foundation.md.

mod apply;
#[cfg(doctest)]
mod boundary_fixtures;
mod cluster_records;
mod compute;
mod container;
mod model;
pub mod network;
mod operation;
mod permanent;
pub mod persistence;
mod remote_service;
mod store;
mod wire;

pub use apply::{
    apply, ingress_limits, read_view, scan_changes, validate_setup_note, LeaseCredential,
    Maintenance, ReceiptQueue, PRUNE_LIMIT, RECEIPT_QUOTA, RECEIPT_REPLAY_WINDOW,
};
// The record layout is public only as `canaveral_domain::persistence::*`.
// Domain modules keep their crate-root paths.
pub(crate) use apply::{Reader, Record, RecordKey, Transaction};
pub use canaveral_domain_cluster::*;
pub use canaveral_domain_identity::*;
// Cluster's crate, at the module path domain code names it by.
pub(crate) use canaveral_domain_cluster as cluster;
// Scheduler helpers Cluster's crate makes public for the coordinator. These
// named imports shadow the glob above, so the crate root keeps them
// crate-private, as they were before the lift.
#[allow(unused_imports, hidden_glob_reexports)]
pub(crate) use canaveral_domain_cluster::{
    allocation, explain_node, runs_direct, summarize, summarize_spread, AdmissionRefusal,
};
pub use canaveral_domain_environment::*;
pub use canaveral_domain_network::{hostname::*, hostname_keys::*, hostname_order::*, ingress::*};
pub use canaveral_domain_storage::*;
pub use cluster_records::*;
pub use compute::{VmBoot, VmSpec};
pub use container::*;
// The challenge receipt is public in Network's crate for the hostname
// handlers. This named import shadows the glob above, so the crate root
// keeps it crate-private, as it was before the lift.
#[allow(unused_imports, hidden_glob_reexports)]
pub(crate) use canaveral_domain_network::HostnameChallengeReceipt;
pub use model::*;
pub use permanent::*;
pub use remote_service::*;
pub use store::*;
pub use wire::{WatchMessage, WatchRefusal};

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub mod container_output;
