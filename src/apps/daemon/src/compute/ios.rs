//! Host-side cleanup of committed iOS simulator leases.

use canaveral_domain::{
    EphemeralKind, EphemeralRequest, EphemeralState, Mutation, NodeActor, WorkloadKind,
};
use canaveral_mobile::{Assignment, Code, Ended, IosDevice, IosDriver, MobileError};
use uuid::Uuid;

/// Remove the local device for an ended request read at a committed barrier.
/// The caller supplies the same immutable assignment used to create it and
/// commits the returned mutation as this host.
///
/// The driver owns stop and removal proof. Cleanup still works after opt-in
/// is withdrawn. The lease ID is also the removal request ID so a host restart
/// or an uncertain control response can replay the same native receipt.
pub fn remove_ended(
    driver: &IosDriver,
    node: NodeActor,
    request: &EphemeralRequest,
    assignment: &Assignment<IosDevice>,
) -> canaveral_mobile::Result<Option<Mutation>> {
    remove_with(node, request, assignment, |assignment, id, ended| {
        driver.remove(assignment, id, ended)
    })
}

/// Identity to persist in the native assignment when creating the device.
/// Use the lease ID as both the native machine ID and the lease ID.
pub fn assignment_context(request: &EphemeralRequest) -> String {
    format!(
        "{}/{}/{}/{}",
        request.project.organisation_id, request.project.project_id, request.id, request.generation
    )
}

pub(crate) fn remove_with(
    node: NodeActor,
    request: &EphemeralRequest,
    assignment: &Assignment<IosDevice>,
    remove: impl FnOnce(&Assignment<IosDevice>, Uuid, Ended) -> canaveral_mobile::Result<()>,
) -> canaveral_mobile::Result<Option<Mutation>> {
    let ended = match request.state {
        EphemeralState::Released => Ended::Released,
        EphemeralState::Expired => Ended::Expired,
        EphemeralState::Preempted => Ended::Preempted,
        _ => return Ok(None),
    };
    let Some(lease) = request.lease.filter(|lease| {
        request.spec.kind == EphemeralKind::MobileDevice
            && request.spec.workload_kind == WorkloadKind::IosSimulator
            && lease.node == node
            && lease.ended_as == Some(request.state)
            && assignment.machine_id == lease.id
            && assignment.lease == lease.id
            && assignment.context == assignment_context(request)
    }) else {
        return Err(MobileError::new(
            Code::Ownership,
            "The iOS lease does not match the local assignment.",
        ));
    };
    remove(assignment, lease.id, ended)?;
    Ok(Some(Mutation::DestroyEphemeral {
        project: request.project,
        request_id: request.id,
        generation: request.generation,
        lease_id: lease.id,
    }))
}
