//! The Compute owner's apply checks for virtual machines.
//!
//! `crate::apply::compute` is distinct from the VM spec module
//! `crate::compute`.

use crate::apply::*;

/// Whether `work` is the current, committed and placed VM replica that a
/// protected lease may bind to: the node's runnable permit, the exact
/// reservation at the permit's generation and reservation revision, the
/// project's live resource at that generation and ready volumes. VMs pin no
/// service images, so no image or registry check applies.
pub(crate) fn committed_vm_work(
    reader: &impl Reader,
    node: &Node,
    project: ProjectScope,
    work: PermanentWork,
) -> StorageResult<bool> {
    if node.id != work.node().node_id {
        return Ok(false);
    }
    let check = || -> Decision<bool> {
        let view = permanent::execution(
            reader,
            Identity::Node(work.node()),
            work.object,
            work.replica,
        )?;
        Ok(view.runnable
            && view.permit == Some(work.permit)
            && view.reservation
                == Some(PermanentReservation {
                    object: work.object,
                    replica: work.replica,
                    generation: work.generation(),
                    node: work.node(),
                })
            && view.reservation_revision == work.permit.reservation_revision
            && view.resource.project == project
            && view.resource.state != PermanentState::Deleting
            && view.resource.generation == work.generation()
            && view.volumes.access == VolumeAccess::Ready)
    };
    match check() {
        Ok(result) => Ok(result),
        Err(Failure::Rejected(_)) => Ok(false),
        Err(Failure::Store(error)) => Err(error),
    }
}

#[cfg(test)]
#[path = "compute_tests.rs"]
mod compute_tests;
