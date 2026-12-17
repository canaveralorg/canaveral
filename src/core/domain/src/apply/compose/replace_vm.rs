use super::*;
use crate::{persistence::mesh_fences, LeaseBinding};
use canaveral_domain_cluster::{explain_node, summarize, PlacementDecision, PlacementNode};

/// A durable receipt for one exact source execution. Its operation binds the
/// installation, source, loss confirmation and mesh revocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatelessReplacement {
    pub operation: Uuid,
    pub source: Uuid,
    pub loss: LeasePosition,
    pub revocation: u64,
    pub work: PermanentWork,
    pub execution_generation: Uuid,
}

impl StatelessReplacement {
    pub fn operation_id(
        installation: Uuid,
        source: Uuid,
        loss: LeasePosition,
        revocation: u64,
    ) -> Uuid {
        let identity = (installation, source, loss, revocation);
        let fingerprint =
            Fingerprint::of(&serde_json::to_vec(&identity).expect("serializable identity"));
        Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length"))
    }
}

pub fn replacement_receipt(
    reader: &dyn Reader,
    source: Uuid,
) -> StorageResult<Option<StatelessReplacement>> {
    match reader.get(&RecordKey::StatelessReplacement(source))? {
        None => Ok(None),
        Some(Record::StatelessReplacement(receipt)) if receipt.source == source => {
            Ok(Some(receipt))
        }
        _ => Err(StoreError::Corrupt),
    }
}

/// Apply only under a store-owned savepoint, after checking loss and network
/// exclusion against the committed prefix. A domain refusal rolls back every
/// staged write and change event.
pub fn replace_stateless_vm(
    tx: &mut impl Transaction,
    admission: LeaseAdmission,
    loss: LeasePosition,
    revocation: u64,
) -> StorageResult<Result<StatelessReplacement, ErrorCode>> {
    match replace(tx, admission, loss, revocation) {
        Ok(receipt) => Ok(Ok(receipt)),
        Err(Failure::Rejected(reason)) => Ok(Err(reason)),
        Err(Failure::Store(error)) => Err(error),
    }
}

fn replace(
    tx: &mut impl Transaction,
    admission: LeaseAdmission,
    loss: LeasePosition,
    revocation: u64,
) -> Decision<StatelessReplacement> {
    let source = admission.execution;
    let operation = StatelessReplacement::operation_id(
        source.installation_id,
        source.execution_generation,
        loss,
        revocation,
    );
    let generation = Fingerprint::of(operation.as_bytes());
    let generation = Uuid::from_bytes(generation.bytes()[..16].try_into().expect("fixed length"));
    if generation.is_nil()
        || generation == source.execution_generation
        || crate::cluster_records::ledger(&scope::OwnerView::reader(tx), generation)?.is_some()
    {
        return Err(ErrorCode::OperationConflict.into());
    }
    let Some(reservation) = mutation::replacement_reservation(tx, source.workload_id)? else {
        return Err(ErrorCode::PermanentPlacementStale.into());
    };
    let value = permanent::row(tx, reservation.object)?;
    let object = reservation.object;
    let replica = reservation.replica;
    let Some(permit) = permanent::report_permit(tx, object, replica)? else {
        return Err(ErrorCode::PermanentPlacementStale.into());
    };
    if admission.binding != LeaseBinding::Vm
        || !matches!(&value.spec.workload, PermanentConfig::Vm(vm)
            if matches!(vm.boot, VmBoot::Linux { .. }) && vm.volumes.is_empty())
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if permit.id != admission.permit_id
        || permit.node != source.node
        || reservation.node != source.node
        || reservation.generation != source.generation
        || value.generation != source.generation
        || permanent_assignment(object, replica) != source.workload_id
    {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    storage::ensure_detached(tx, permit)?;
    let at = maintenance::clock(tx)?.at;
    let fences = mesh_fences(tx)?;
    let nodes = mutation::placement_nodes(tx)?;
    let eligible = |node: &Node| {
        let actor = canaveral_domain_cluster::NodeActor {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
        };
        node.id != source.node.node_id
            && fences.allows(actor, &node.cluster.identity.mesh_public_key)
    };
    let candidates =
        nodes
            .iter()
            .filter(|(node, _)| eligible(node))
            .filter_map(|(node, ledger)| {
                let mut request = value.spec.placement_for(value.project, node)?;
                request.failover = true;
                Some(explain_node(&request, PlacementNode { node, ledger }))
            });
    let (destination, revision) = match summarize(candidates) {
        PlacementDecision::Place {
            node,
            expected_revision,
            ..
        } => (node, expected_revision),
        PlacementDecision::Blocked { reason, .. } => return Err(reason.into()),
    };
    let target = mutation::cluster_view::node_at(tx, destination)?;
    let mut request = value
        .spec
        .placement_for(value.project, &target)
        .ok_or(StoreError::Corrupt)?;
    request.failover = true;
    let revision_to_release = mutation::lease_revision(tx, source.node, source.workload_id)?;
    let release =
        super::cluster::unassign(tx, source.node, source.workload_id, revision_to_release, at)?;
    write_plan(tx, release)?;
    mutation::mark_replaced_vm_fenced(tx, permit, loss.index)?;
    let slot = PermanentSlot {
        object,
        replica,
        generation: source.generation,
    };
    let assign = CommandV2 {
        actor: Actor::Internal,
        at,
        operation: None,
        if_match: None,
        mutation: Mutation::Assign {
            node: destination,
            expected_revision: revision,
            workload_id: source.workload_id,
            request,
            slot: Some(slot),
        },
    };
    let mut plan = super::cluster::prepare(
        tx,
        &environment::Holds,
        Identity::Internal,
        &assign,
        &assign.mutation,
    )?;
    super::cluster::record_permanent_assignment(&mut plan, source.workload_id, slot, destination);
    write_plan(tx, plan)?;
    let plan = permanent::prepare(
        tx,
        &environment::Quota,
        Identity::Internal,
        &CommandV2 {
            mutation: Mutation::PermitPermanentReport {
                object,
                replica,
                generation: source.generation,
                node: destination,
            },
            ..assign
        },
    )?;
    let Applied::PermanentPermit(permit) = plan.outcome else {
        return Err(StoreError::Corrupt.into());
    };
    write_plan(tx, plan)?;
    let receipt = StatelessReplacement {
        operation,
        source: source.execution_generation,
        loss,
        revocation,
        work: PermanentWork {
            object,
            replica,
            permit,
        },
        execution_generation: generation,
    };
    tx.put(
        RecordKey::StatelessReplacement(receipt.source),
        Record::StatelessReplacement(receipt),
    )?;
    tx.put(
        RecordKey::ReplacementGeneration(permit.id),
        Record::LeaseExecution(generation),
    )?;
    Ok(receipt)
}

fn write_plan(tx: &mut impl Transaction, plan: Plan) -> StorageResult<()> {
    for (key, row) in plan.writes {
        tx.put(key, row)?;
    }
    for (subject, event) in plan.events {
        tx.append_change(subject, event)?;
    }
    Ok(())
}
