#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Identity, above Foundation in the owner order of
//! [docs/ownership.md](../../../docs/ownership.md): the Identity
//! resources, the credential formats and the role policy that grants actions.
//! The crate links only `canaveral-domain-foundation`. `canaveral-domain`
//! re-exports every item at its crate root, so `canaveral_domain::X` paths are
//! unchanged.

use canaveral_domain_foundation::*;

#[path = "authentication/credentials.rs"]
mod credentials;
#[path = "permissions/policy.rs"]
mod policy;
mod resources;

pub use credentials::*;
pub use policy::*;
pub use resources::*;
