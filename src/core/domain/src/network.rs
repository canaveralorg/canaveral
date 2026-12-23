//! Network: project network state and the reads a host needs from it.
//!
//! The values live in Network's crate, `canaveral_domain_network::project`,
//! and are re-exported here. The committed records are read by the adapter in
//! `apply`; the functions here are the Network owner's public reads over
//! that adapter.

pub(crate) mod endpoints;
pub(crate) mod mesh;
pub(crate) mod route;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

use crate::{NodeActor, PermanentWork, Reader, StorageResult};
use std::net::Ipv4Addr;

pub use canaveral_domain_network::project::{
    disjoint_workload_range, HostProjectNetwork, ProjectNetwork, ProjectNetworkSlice,
    RetiredProjectAddress, MAX_HOST_PROJECT_NETWORKS,
};
pub(crate) use canaveral_domain_network::project::{
    ingress_address_conflicts, Slice, ENDPOINT_OFFSETS, HOST_SLOTS,
};
pub(crate) use endpoints::endpoint_snapshot;
pub use endpoints::{
    EndpointCandidate, ProjectEndpoint, ProjectEndpointAliases, ProjectEndpointSnapshot,
    MAX_PROJECT_ENDPOINTS,
};
pub use mesh::MeshPlacementAdmission;
pub use route::admit_hostnames;

/// Read aliases only after authorizing `snapshot`, from the same committed
/// store transaction that produced it.
pub fn project_endpoint_aliases(
    reader: &impl Reader,
    snapshot: &ProjectEndpointSnapshot,
) -> StorageResult<ProjectEndpointAliases> {
    crate::apply::project_endpoint_aliases(reader, snapshot)
}

/// Prefixes visible to one host: routed, nonempty slices of the projects in
/// which that exact incarnation has an active slice.
pub fn routed_slices(
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<Vec<ProjectNetworkSlice>> {
    crate::apply::routed_project_slices(reader, node)
}

/// Every project network with a slice on this exact host incarnation.
pub fn host_networks(
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<Vec<HostProjectNetwork>> {
    crate::apply::host_project_networks(reader, node)
}

/// The address of the exact current consumer reservation, for the host that
/// runs it. Whether the execution is runnable under its permit is checked in
/// `apply`, which composes Compute's execution view with this network.
pub fn member_address(
    reader: &impl Reader,
    caller: NodeActor,
    work: PermanentWork,
) -> StorageResult<Option<Ipv4Addr>> {
    crate::apply::project_member_address(reader, caller, work)
}
