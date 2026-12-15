#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Storage, above Cluster in the owner order of
//! [docs/ownership.md](../../../docs/ownership.md): volumes, their
//! specs, copies and requirements, volume operations, events and reports,
//! recovery and its audit, and the engine floors. The crate links only
//! `canaveral-domain-foundation` and `canaveral-domain-cluster`.
//! `canaveral-domain` re-exports every public item at its crate root, so
//! `canaveral_domain::X` paths are unchanged; the records Storage keeps, and
//! the handlers that read them, stay in the domain's `apply::storage`. The
//! volume engine is the separate `canaveral-volume` crate.

use canaveral_domain_cluster::*;
use canaveral_domain_foundation::*;

mod storage;

pub use storage::*;

#[cfg(test)]
mod tests;
