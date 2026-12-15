//! Composition of the local VM lane. The real VM adapter and substitutions
//! enter the reconciler through the same workload port. The daemon startup
//! in `compose/serve.rs` leaves this lane inactive pending the host adapters.

use crate::{reconcile::Reconciler, workload_host::WorkloadDriver};
use canaveral_domain::NodeActor;
use std::path::PathBuf;

/// Register a VM workload driver with the local reconciler and its journal.
pub fn vm_reconciler<D: WorkloadDriver>(
    node: NodeActor,
    journal: PathBuf,
    driver: D,
) -> Reconciler<D> {
    Reconciler::new(node, journal, driver)
}

#[cfg(test)]
#[path = "substitution.rs"]
mod substitution;
