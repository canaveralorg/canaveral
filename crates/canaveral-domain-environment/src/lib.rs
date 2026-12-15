#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Environment, above Compute and Container in the owner order of
//! [docs/ownership.md](../../../docs/ownership.md): ephemeral
//! specs and policies, scopes, capacity and usage, admission, placement,
//! preemption and queue summaries, and the lease scope and target types
//! published to Access. The crate links only `canaveral-domain-foundation`
//! and `canaveral-domain-cluster`. `canaveral-domain` re-exports every public
//! item at its crate root, so `canaveral_domain::X` paths are unchanged; the
//! records Environment keeps, and the handlers that read them, stay in the
//! domain's `apply::environment`.

use canaveral_domain_cluster::*;
use canaveral_domain_foundation::*;

mod environment;
mod lease_scope;

pub use environment::*;
pub use lease_scope::*;

#[cfg(test)]
mod tests;
