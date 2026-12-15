#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Foundation, the bottom of the owner order in
//! [docs/core/ownership.md](../../../docs/core/ownership.md): the IDs,
//! versions, time values and errors every other owner names. The crate links
//! no other workspace crate. `canaveral-domain` re-exports every item at its
//! crate root, so `canaveral_domain::X` paths are unchanged.

mod fingerprint;
mod model;
mod node;
mod permanent;
mod store;

pub use fingerprint::*;
pub use model::*;
pub use node::*;
pub use permanent::*;
pub use store::*;

#[cfg(test)]
mod tests;
