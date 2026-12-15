//! Container apply handlers: service readiness and remote placement.
//!
//! This is `crate::apply::container`, distinct from the crate-level
//! container specification module.

pub(in crate::apply) mod placement;
pub(in crate::apply) mod readiness;
pub(in crate::apply) mod restart;
