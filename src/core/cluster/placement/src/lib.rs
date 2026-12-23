#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Cluster, above Identity in the owner order of
//! [docs/ownership.md](../../../docs/ownership.md): node membership
//! and identity, capacity ledgers, placement, protected-execution leases, the
//! execution permit, host contact and the control role's rules. The crate
//! links only `canaveral-domain-foundation`. `canaveral-domain` re-exports
//! every public item at its crate root, so `canaveral_domain::X` paths are
//! unchanged, and keeps Cluster's records and the checks that read them in
//! its `cluster_records` adapter.

use canaveral_domain_foundation::*;

mod capacity;
mod consensus;
mod control;
mod fence;
mod host_contact;
mod node;
mod permit;
mod placement;
mod protected;
mod resources;
pub mod settings;

pub use capacity::*;
pub use consensus::*;
pub use control::*;
pub use fence::NodeExclusion;
pub use host_contact::HostContact;
pub use node::*;
pub use permit::*;
pub use placement::*;
pub use protected::*;
pub use resources::*;
