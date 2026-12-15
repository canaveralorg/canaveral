use crate::permanent::PermanentExecution;
use canaveral_domain_cluster::PermanentRun;
use canaveral_domain_container::{self as owner, ServiceSlot};
pub use owner::{VisitAction, VisitPlacement};

fn slot(view: &PermanentExecution) -> ServiceSlot<&[PermanentRun]> {
    ServiceSlot {
        state: view.resource.state,
        generation: view.resource.generation,
        replicas: view.resource.spec.replica_count(),
        retiring_replica: view.retiring_replica,
        permit: view.permit,
        reservation: view.reservation,
        runs: &view.runs,
        restart_blocked: view.restart_blocked,
        restart_reserved: view.restart_reserved,
    }
}

pub fn slot_withdrawing(view: &PermanentExecution, replica: u16) -> Option<bool> {
    owner::slot_withdrawing(&slot(view), replica)
}

pub fn plan_visit(
    view: &PermanentExecution,
    placement: Option<&VisitPlacement>,
    replica: u16,
) -> VisitAction {
    owner::plan_visit(&slot(view), placement, replica)
}
