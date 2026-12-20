//! Composition: the only place that calls several owners for one event.
//!
//! An owner decides from its own records and from facts it is given. When an
//! event crosses owners, the module here gathers the other owners' facts in
//! the command's transaction, passes them to the deciding owner as data, and
//! then stages each owner's writes in the order the event has always had.
//! Owners never call each other for these events.

use super::*;

pub(super) mod cluster;
mod rejoin;
mod replace_vm;
pub use rejoin::{
    promote_rejoined_node, rejoin_node, RejoinCertificate, RejoinCleanup, RejoinRequest,
};
pub use replace_vm::{
    lost_vm_needs_release, release_lost_vm, replace_stateless_vm, replacement_receipt,
    StatelessReplacement,
};
