//! The pure planner for one local replica slot. The reconciler reads the
//! facts, asks [`plan_slot`] what to do, and performs that one action.

use super::can_start;
use crate::workload_host::Execution;
use canaveral_domain::{
    ErrorCode, Node, NodeActor, Object, PermanentConditionType, PermanentExecution,
    PermanentProtection, PermanentState, PlacementRequest, ReplicaState, VolumeAccess,
};

/// The committed facts one decision about a slot rests on.
pub(super) struct SlotInput<'a> {
    /// The node this reconciler runs for.
    pub(super) node: NodeActor,
    pub(super) object: Object,
    pub(super) replica: u16,
    pub(super) view: &'a PermanentExecution,
    /// The node the slot's capacity is assigned to, if any.
    pub(super) assignment: Option<NodeActor>,
    /// The local node record. It is read only once a decision needs it, so
    /// `None` means not read yet.
    pub(super) local: Option<&'a Node>,
}

/// The one action the reconciler takes for a slot.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum SlotAction {
    /// The slot is assigned or permitted to another node.
    RemoteDispatch,
    /// The slot's volume condition no longer matches its volume access.
    RefreshVolumes,
    RefreshReadiness(Execution),
    GrantAttachments(Execution),
    /// Observe and drive the permitted execution.
    Drive(Execution),
    /// The permitted execution stopped and is no longer tracked: remove its
    /// journal, then read the local node.
    Forget(Execution),
    /// The next decision needs the local node record.
    ReadLocalNode,
    /// Hand the slot's capacity assignment back.
    Release,
    FinishScaleDown,
    ConfirmRemoval,
    ProtectionUnavailable,
    /// Plan a placement for the request on this node, then assign it.
    Place(PlacementRequest),
    /// Grant a report permit for the assigned capacity.
    Permit,
    Blocked(ErrorCode),
    Idle,
}

pub(super) fn plan_slot(input: &SlotInput) -> SlotAction {
    let SlotInput {
        node,
        object,
        replica,
        view,
        assignment,
        local,
    } = *input;
    let resource = &view.resource;
    if assignment.is_some_and(|assigned| assigned != node)
        || view.permit.is_some_and(|permit| permit.node != node)
    {
        return SlotAction::RemoteDispatch;
    }
    let deleting = resource.state == PermanentState::Deleting;
    let scaling_down = replica >= resource.spec.replica_count()
        && view.retiring_replica.is_some_and(|last| replica <= last);
    let protected = view.protection != PermanentProtection::Local;
    if !deleting && !scaling_down && !protected {
        let desired = match view.volumes.access {
            VolumeAccess::Blocked(ErrorCode::VolumeWriterBusy) => {
                Some(PermanentConditionType::VolumeWriterBusy)
            }
            VolumeAccess::Blocked(ErrorCode::VolumeDetachHeld) => {
                Some(PermanentConditionType::VolumeDetachHeld)
            }
            VolumeAccess::Blocked(_) | VolumeAccess::RequiresAttachment => {
                Some(PermanentConditionType::VolumeNotReady)
            }
            VolumeAccess::Ready => None,
        };
        let replica_label = format!("Replica {replica}");
        let current = resource.conditions.iter().find(|condition| {
            matches!(
                condition.kind,
                PermanentConditionType::VolumeWriterBusy
                    | PermanentConditionType::VolumeDetachHeld
                    | PermanentConditionType::VolumeNotReady
            ) && condition.message.as_deref() == Some(replica_label.as_str())
        });
        if desired != current.map(|condition| condition.kind) {
            return SlotAction::RefreshVolumes;
        }
    }
    if view
        .runs
        .iter()
        .any(|run| run.work.replica == replica && Some(run.work.permit) != view.permit)
    {
        return SlotAction::Idle;
    }
    if let Some(permit) = view.permit {
        let execution = Execution {
            object,
            replica,
            permit,
        };
        if view.refresh_service_readiness {
            return SlotAction::RefreshReadiness(execution);
        }
        let tracked = view.runs.iter().any(|run| run.work == execution);
        let stopped = resource.observed.iter().any(|report| {
            report.replica == replica
                && report.permit_id == permit.id
                && report.state == ReplicaState::Stopped
        });
        if tracked || !stopped {
            if !tracked && can_start(view, execution) {
                match view.volumes.access {
                    VolumeAccess::Blocked(reason) => return SlotAction::Blocked(reason),
                    VolumeAccess::RequiresAttachment => {
                        return SlotAction::GrantAttachments(execution)
                    }
                    VolumeAccess::Ready => {}
                }
            }
            return SlotAction::Drive(execution);
        }
        // The journal is removed before the local node is first read.
        if local.is_none() {
            return SlotAction::Forget(execution);
        }
    }
    let Some(local) = local else {
        return SlotAction::ReadLocalNode;
    };
    let eligible_role = resource
        .spec
        .placement_for(resource.project, local)
        .is_some_and(|request| local.cluster.roles.host.contains(&request.role));
    let current_reservation = view.reservation.is_some_and(|reserved| {
        reserved.node == node && reserved.generation == resource.generation
    });
    if assignment.is_some()
        && (deleting
            || scaling_down
            || protected
            || view.permit.is_some_and(|permit| {
                !view.restart_reserved && permit.reservation_revision == view.reservation_revision
            })
            || !current_reservation
            || !eligible_role
            || local.cluster.placement.draining
            || local.cluster.placement.fenced)
    {
        return SlotAction::Release;
    }
    if scaling_down {
        // Cleanup and capacity release are independent. The committed span
        // and its project quota still contract from the highest ordinal.
        if view.retiring_replica != Some(replica) {
            return SlotAction::Idle;
        }
        return SlotAction::FinishScaleDown;
    }
    if deleting {
        if replica + 1 == resource.spec.replica_count() {
            return SlotAction::ConfirmRemoval;
        }
        return SlotAction::Idle;
    }
    if protected {
        return SlotAction::ProtectionUnavailable;
    }
    if view.restart_blocked {
        return SlotAction::Idle;
    }
    let Some(mut request) = resource.spec.placement_for(resource.project, local) else {
        return SlotAction::Idle; // ingress owns routes
    };
    if let VolumeAccess::Blocked(reason) = view.volumes.access {
        return SlotAction::Blocked(reason);
    }
    if view.volumes.node.is_some_and(|volumes| volumes != node) {
        return SlotAction::Blocked(ErrorCode::VolumeNotReady);
    }
    request.required_node = Some(node.node_id);
    if assignment.is_none() {
        SlotAction::Place(request)
    } else {
        SlotAction::Permit
    }
}

#[cfg(test)]
mod tests;
