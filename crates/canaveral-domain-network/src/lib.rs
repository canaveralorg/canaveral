#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Network, above Cluster in the owner order of
//! [docs/core/ownership.md](../../../docs/core/ownership.md): ingress
//! routes and budgets, hostnames with their orders, keys and certificates,
//! and the shape of a project's private network. The crate links only
//! `canaveral-domain-foundation`. `canaveral-domain` re-exports the ingress
//! and hostname items at its crate root and the project network items at
//! `canaveral_domain::network`, so their paths are unchanged; the records
//! Network keeps, and the handlers that read them, stay in the domain.

use canaveral_domain_foundation::*;

pub mod hostname;
pub mod hostname_keys;
pub mod hostname_order;
pub mod ingress;
pub mod project;

pub use hostname::*;
pub use hostname_keys::*;
pub use hostname_order::*;
pub use ingress::*;
