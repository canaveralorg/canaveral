#![forbid(unsafe_code)]

//! Phase 0 types and deterministic state machine. See docs/core/foundation.md.

mod apply;
#[cfg(doctest)]
mod boundary_fixtures;
mod cluster;
mod compute;
mod container;
mod ephemeral;
mod hostname;
mod hostname_keys;
mod hostname_order;
mod identity;
mod ingress;
mod lease_scope;
mod model;
pub mod network;
mod permanent;
pub mod persistence;
mod remote_service;
mod routes;
mod store;
mod wire;

pub use apply::{
    apply, committed_host_networks, committed_project_network, host_project_networks,
    ingress_limits, project_member_address, read_view, routed_project_slices, scan_changes,
    validate_setup_note, LeaseCredential, Maintenance, ReceiptQueue, PRUNE_LIMIT, RECEIPT_QUOTA,
    RECEIPT_REPLAY_WINDOW,
};
// The record layout is public only as `canaveral_domain::persistence::*`.
// Domain modules keep their crate-root paths.
pub(crate) use apply::{Reader, Record, RecordKey, Transaction};
pub use cluster::*;
pub use compute::{VmBoot, VmSpec};
pub use container::*;
pub use ephemeral::*;
pub use hostname::*;
pub use hostname_keys::*;
pub use hostname_order::*;
pub use identity::*;
pub use ingress::*;
pub use lease_scope::*;
pub use model::*;
pub use network::{
    disjoint_workload_range, HostProjectNetwork, ProjectNetwork, ProjectNetworkSlice,
    RetiredProjectAddress, MAX_HOST_PROJECT_NETWORKS,
};
pub use permanent::*;
pub use remote_service::*;
pub use routes::{HttpRoute, HTTP_ROUTES};
pub use store::*;
pub use wire::{WatchMessage, WatchRefusal};

// Private aliases that keep the pre-move crate paths alive for files outside
// Cluster that still name them.
// TODO(CVRL-95 S10): point those files at `crate::cluster::...` and remove these.
mod host_contact {
    pub(crate) use crate::cluster::host_contact::*;
}
mod lease {
    pub(crate) use crate::cluster::protected::*;
}
mod scheduler {
    pub(crate) use crate::cluster::placement::*;
}

#[cfg(any(test, feature = "testing"))]
pub mod testing;

mod storage;
pub use storage::*;

pub mod container_output;
