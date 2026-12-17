//! The coordinator's adapter for Cluster's records: the protected-execution
//! ledgers, permits and host contacts, the execution standing a node's
//! records give it, the control role's effect on a node row and the relay
//! rules over forwarded commands. Cluster's own types live in
//! [`crate::cluster`] and name no record, reader or command.

mod control;
pub(crate) mod host_contact;
mod loss_detector;
pub(crate) mod protected;
mod relay;
mod standing;

pub use control::*;
pub use loss_detector::*;
pub use protected::*;
pub use relay::*;
pub(crate) use standing::{container_admission_retirement, execution_standing, slot_reservation};
