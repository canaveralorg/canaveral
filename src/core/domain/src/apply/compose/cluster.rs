//! Cluster events that reach other owners: placement holds and fences,
//! assignments, unassignments and node removal.
//!
//! Cluster decides each one from its own records and the facts gathered
//! here, and returns what it committed; the fan-out to Compute, Network,
//! Storage and Environment runs from here only, in a fixed order.

use super::*;
use crate::cluster::{AssignmentFacts, NodeExclusion};
use mutation::PlacementHolds;

/// Whether `mutation` is a Cluster event this module composes.
fn composes(mutation: &Mutation) -> bool {
    matches!(
        mutation,
        Mutation::AssignPermanent { .. }
            | Mutation::Assign { .. }
            | Mutation::SetPlacementHold { .. }
            | Mutation::SetNodeDraining { .. }
            | Mutation::Unassign { .. }
            | Mutation::WithdrawUnadmittedVm { .. }
            | Mutation::RemoveNode { .. }
    )
}

/// Prepares a Cluster command: the composed events here, every other one in
/// Cluster's own handler with the Network fact it reads.
pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    identity: Identity,
    command: &CommandV2,
    mutation: &Mutation,
) -> Decision<Plan> {
    if !composes(mutation) {
        let host_networks = match mutation {
            Mutation::ConfigureNode {
                node,
                tenancy: Some(_),
                ..
            } => !committed_host_networks(reader, node.node_id)?.is_empty(),
            Mutation::EnrolNode { node_id, .. } => {
                !committed_host_networks(reader, *node_id)?.is_empty()
            }
            _ => false,
        };
        return mutation::cluster_commands(reader, identity, command, mutation, host_networks);
    }
    let at = command.at;
    match mutation {
        Mutation::AssignPermanent {
            object,
            replica,
            generation,
            node,
            expected_revision,
        } => {
            let resource = permanent::row(reader, *object)?;
            let protection = permanent::protection(reader, *object)?;
            if (protection != PermanentProtection::Local && !resource.spec.cluster_vm())
                || resource.state != PermanentState::Desired
                || resource.generation != *generation
                || *replica >= resource.spec.replica_count()
            {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            if permanent::restart_blocked(reader, *object, *replica, *generation)? {
                return Err(ErrorCode::PermanentBusy.into());
            }
            let needs = storage::requirements(
                reader,
                permanent::resource_object(&resource),
                resource.project,
                &resource.spec.volume_ids(),
                *replica,
                None,
            )?;
            if let VolumeAccess::Blocked(reason) = needs.access {
                return Err(reason.into());
            }
            if needs.node.is_some_and(|required| required != *node) {
                return Err(ErrorCode::VolumeNotReady.into());
            }
            let target = mutation::cluster_view::node_at(reader, *node)?;
            let request = resource
                .spec
                .placement_for(resource.project, &target)
                .ok_or(ErrorCode::InvalidRequest)?;
            let workload_id = permanent_assignment(*object, *replica);
            let slot = PermanentSlot {
                object: *object,
                replica: *replica,
                generation: *generation,
            };
            let mut plan = assign(
                reader,
                holds,
                command,
                *node,
                *expected_revision,
                workload_id,
                &request,
                Some(&slot),
            )?;
            record_permanent_assignment(&mut plan, workload_id, slot, *node);
            Ok(plan)
        }
        Mutation::Assign {
            node,
            expected_revision,
            workload_id,
            request,
            slot,
        } => assign(
            reader,
            holds,
            command,
            *node,
            *expected_revision,
            *workload_id,
            request,
            slot.as_ref(),
        ),
        Mutation::SetPlacementHold {
            node,
            expected_revision,
            hold,
        } => set_placement_hold(reader, holds, *node, *expected_revision, *hold, at),
        Mutation::SetNodeDraining { node, draining } => {
            set_node_draining(reader, holds, *node, *draining, command.if_match, at)
        }
        Mutation::WithdrawUnadmittedVm { work } => withdraw_unadmitted_vm(reader, *work, at),
        Mutation::Unassign {
            node,
            expected_revision,
            workload_id,
        } => {
            if holds.is_lease(reader, *workload_id)? {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            permanent::ensure_permanent_stopped(reader, *workload_id)?;
            unassign(reader, *node, *workload_id, *expected_revision, at)
        }
        Mutation::RemoveNode { node, force } => {
            let Some((mut plan, copies)) =
                mutation::remove_node(reader, *node, *force, command.if_match, at)?
            else {
                return Ok(Plan::new(Applied::Empty));
            };
            storage::mark_node_copies_stale(&mut plan, reader, *node, &copies)?;
            permanent::prune_node_cleanup(&mut plan, reader, *node)?;
            plan.outcome = Applied::Empty;
            Ok(plan)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(super) fn record_permanent_assignment(
    plan: &mut Plan,
    workload: Uuid,
    slot: PermanentSlot,
    node: NodeActor,
) {
    plan.put(
        RecordKey::PermanentReservation(workload),
        Record::PermanentReservation(PermanentReservation {
            object: slot.object,
            replica: slot.replica,
            generation: slot.generation,
            node,
        }),
    );
}

/// A refusal kept as data, so Cluster applies it in its own order. Store
/// failures still end the command at once.
fn refusal<T>(decision: Decision<T>) -> StorageResult<Result<T, ErrorCode>> {
    match decision {
        Ok(value) => Ok(Ok(value)),
        Err(Failure::Rejected(code)) => Ok(Err(code)),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// Gathers the slot (Compute and Container) and the hold (Environment) for
/// one assignment, has Cluster admit and reserve it, then consumes the hold
/// in the same plan.
#[allow(clippy::too_many_arguments)]
fn assign<H: PlacementHolds>(
    reader: &impl Reader,
    holds: &H,
    command: &CommandV2,
    node: NodeActor,
    expected_revision: Version,
    workload_id: Uuid,
    request: &PlacementRequest,
    slot: Option<&PermanentSlot>,
) -> Decision<Plan> {
    let (value, ledger) = mutation::assignment_target(reader, node, expected_revision)?;
    let slot = refusal(permanent::bind_slot(
        reader,
        &value,
        workload_id,
        request,
        slot,
    ))?;
    let hold = refusal(holds.for_assignment(reader, node.node_id, command.at, &command.mutation))?;
    let facts = AssignmentFacts {
        slot,
        hold: hold.as_ref().map(|_| ()).map_err(|code| *code),
        reserved: mutation::assignment_reserved(reader, workload_id)?,
    };
    let mut plan = mutation::reserve(
        value,
        ledger,
        expected_revision,
        workload_id,
        request,
        &facts,
        command.at,
    )?;
    if let Ok(Some(hold)) = hold {
        holds.consume(&mut plan, reader, node.node_id, hold)?;
    }
    Ok(plan)
}

fn withdraw_unadmitted_vm(
    reader: &impl Reader,
    work: PermanentWork,
    at: Timestamp,
) -> Decision<Plan> {
    let workload = permanent_assignment(work.object, work.replica);
    if !matches!(
        work.object.collection,
        Collection::Permanent {
            resource_kind: PermanentKind::Vm,
            ..
        }
    ) || work.permit.protection != PermanentProtection::FailoverProtected
        || permanent::report_permit(reader, work.object, work.replica)? != Some(work.permit)
        || mutation::replacement_reservation(reader, workload)?
            != Some(PermanentReservation {
                object: work.object,
                replica: work.replica,
                node: work.node(),
                generation: work.generation(),
            })
    {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    if crate::cluster_records::permit_has_admission(
        &scope::OwnerView::reader(reader),
        work.permit.id,
    )? {
        return Err(ErrorCode::PermanentBusy.into());
    }
    storage::ensure_detached(reader, work.permit)?;
    let revision = mutation::lease_revision(reader, work.node(), workload)?;
    let mut plan = unassign(reader, work.node(), workload, revision, at)?;
    mutation::fence_vm_permit(&mut plan, work.permit);
    Ok(plan)
}

/// A placement hold. Cluster reads Network's ingress fact only when an
/// unfencing needs it; a committed fence then reaches the other owners in this order: Compute's
/// drain, Compute's fence, the project networks, ingress, and for each
/// released workload Environment's lease fence and the pruned assignment
/// rows, with Environment's returned charges written once at the end.
fn set_placement_hold(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    node: NodeActor,
    expected_revision: Version,
    hold: PlacementHold,
    at: Timestamp,
) -> Decision<Plan> {
    let ingress_claims = || network::node_has_ingress_claims(reader, node);
    let Some((mut plan, exclusion)) =
        mutation::set_placement_hold(reader, node, expected_revision, hold, ingress_claims, at)?
    else {
        return Ok(Plan::new(Applied::Empty));
    };
    if hold.draining && (!hold.fenced || exclusion.is_some()) {
        permanent::drain(&mut plan, reader, node)?;
    }
    if let Some(exclusion) = exclusion {
        fence(&mut plan, reader, holds, &exclusion)?;
    }
    Ok(plan)
}

/// An operator's drain or undrain: the committed `SetPlacementHold`
/// transition at the ledger revision current when the command applies, with
/// the fence kept. Cluster checks the node's version, standing and phase 1
/// role first. Setting the current value writes nothing and returns the node.
fn set_node_draining(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    node: NodeActor,
    draining: bool,
    version: Option<Version>,
    at: Timestamp,
) -> Decision<Plan> {
    let (current, revision) = mutation::drain_target(reader, node, version)?;
    if current.cluster.placement.draining == draining {
        return Ok(Plan::new(Applied::Resource(Resource::Node(current))));
    }
    let hold = PlacementHold {
        fenced: false,
        draining,
    };
    set_placement_hold(reader, holds, node, revision, hold, at)
}

/// Carries a committed fence to every owner that holds state on the node.
fn fence(
    plan: &mut Plan,
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    exclusion: &NodeExclusion,
) -> Decision<()> {
    let node = exclusion.node;
    permanent::fence(plan, reader, node)?;
    project_network::fence(plan, reader, node)?;
    network::fence_node(plan, reader, node)?;
    let mut returned = <_>::default();
    for &workload in &exclusion.released {
        permanent::retire_released_vm(plan, reader, workload, node)?;
        holds.fence(plan, &mut returned, reader, workload, node)?;
        plan.put(RecordKey::AssignmentRevision(workload), Record::Pruned);
        plan.put(RecordKey::PermanentReservation(workload), Record::Pruned);
        plan.put(RecordKey::AssignmentNode(workload), Record::Pruned);
    }
    holds.finish_fence(plan, returned);
    Ok(())
}

/// Cluster releases the reservation, then Network retires the workload's
/// project address. Network reads the committed reservation and revision,
/// not the rows this plan prunes.
pub(super) fn unassign(
    reader: &impl Reader,
    node: NodeActor,
    workload_id: Uuid,
    revision: Version,
    at: Timestamp,
) -> Decision<Plan> {
    let Some(mut plan) = mutation::unassign(reader, node, workload_id, revision, at)? else {
        return Ok(Plan::new(Applied::Empty));
    };
    permanent::retire_released_vm(&mut plan, reader, workload_id, node)?;
    project_network::retire_member(&mut plan, reader, node, workload_id)?;
    Ok(plan)
}

/// Environment admits a lease: an assignment of `lease_id` to the node the
/// admission chose.
pub(in crate::apply) fn ephemeral_assign(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    _identity: Identity,
    command: &CommandV2,
    expected: &EphemeralAdmission,
    lease_id: Uuid,
    request: PlacementRequest,
) -> Decision<Plan> {
    assign(
        reader,
        holds,
        command,
        expected.node,
        expected.expected_revision,
        lease_id,
        &request,
        None,
    )
}

/// Environment ends a lease: an unassignment at the ledger's current
/// revision.
pub(in crate::apply) fn ephemeral_unassign(
    reader: &impl Reader,
    node: NodeActor,
    workload_id: Uuid,
    at: Timestamp,
) -> Decision<Plan> {
    let revision = mutation::lease_revision(reader, node, workload_id)?;
    unassign(reader, node, workload_id, revision, at)
}
