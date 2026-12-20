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
    observed_at: Option<Timestamp>,
) -> StorageResult<Result<StatelessReplacement, ErrorCode>> {
    match replace(tx, admission, loss, revocation, observed_at) {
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
    observed_at: Option<Timestamp>,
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
    let (value, work) = source_work(tx, admission)?;
    if value.generation != source.generation {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    let PermanentWork {
        object,
        replica,
        permit,
    } = work;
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
            && (permit.protection == PermanentProtection::Local || permanent::cluster_vm_host(node))
            && fences.allows(actor, &node.cluster.identity.mesh_public_key)
    };
    let observed_at =
        observed_at.filter(|_| permit.protection == PermanentProtection::FailoverProtected);
    let mut candidates = Vec::new();
    for (node, ledger) in nodes.iter().filter(|(node, _)| eligible(node)) {
        if let Some(observed_at) = observed_at {
            let actor = NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            };
            if node.inventory.platform != HostPlatform::Linux
                || !crate::cluster_records::host_contact::vm_host_recent(
                    &scope::OwnerView::reader(tx),
                    actor,
                    observed_at,
                )?
            {
                continue;
            }
        }
        if let Some(mut request) = value.spec.placement_for(value.project, node) {
            request.failover = true;
            candidates.push(explain_node(&request, PlacementNode { node, ledger }));
        }
    }
    let (destination, revision) = match summarize(candidates.into_iter()) {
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
    fence_and_release(tx, work, at)?;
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

/// Decide which loss action to propose. Apply rechecks the same condition.
pub fn lost_vm_needs_release(
    reader: &impl Reader,
    admission: LeaseAdmission,
) -> StorageResult<Option<bool>> {
    let source = admission.execution;
    let Some(reservation) = mutation::replacement_reservation(reader, source.workload_id)? else {
        return Ok(None);
    };
    match permanent::row(reader, reservation.object) {
        Ok(value) => Ok(Some(obsolete(&value, source.generation))),
        Err(Failure::Rejected(_)) => Ok(None),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// Release a superseded or deleting VM under the store's verified loss and
/// mesh exclusion proof, inside the same savepoint as a replacement.
pub fn release_lost_vm(
    tx: &mut impl Transaction,
    admission: LeaseAdmission,
) -> StorageResult<Result<(), ErrorCode>> {
    let mut release = || -> Decision<()> {
        let (value, work) = source_work(tx, admission)?;
        if !obsolete(&value, work.generation()) {
            return Err(ErrorCode::PermanentPlacementStale.into());
        }
        storage::ensure_detached(tx, work.permit)?;
        let at = maintenance::clock(tx)?.at;
        fence_and_release(tx, work, at)
    };
    match release() {
        Ok(()) => Ok(Ok(())),
        Err(Failure::Rejected(reason)) => Ok(Err(reason)),
        Err(Failure::Store(error)) => Err(error),
    }
}

fn obsolete(value: &PermanentResource, generation: Version) -> bool {
    value.state == PermanentState::Deleting || value.generation != generation
}

fn source_work(
    reader: &impl Reader,
    admission: LeaseAdmission,
) -> Decision<(PermanentResource, PermanentWork)> {
    let source = admission.execution;
    let Some(reservation) = mutation::replacement_reservation(reader, source.workload_id)? else {
        return Err(ErrorCode::PermanentPlacementStale.into());
    };
    let value = permanent::row(reader, reservation.object)?;
    let object = reservation.object;
    let replica = reservation.replica;
    let Some(permit) = permanent::report_permit(reader, object, replica)? else {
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
        || permanent_assignment(object, replica) != source.workload_id
    {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    if permit.protection == PermanentProtection::FailoverProtected && !value.spec.cluster_vm() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok((
        value,
        PermanentWork {
            object,
            replica,
            permit,
        },
    ))
}

fn fence_and_release(
    tx: &mut impl Transaction,
    work: PermanentWork,
    at: Timestamp,
) -> Decision<()> {
    let workload = permanent_assignment(work.object, work.replica);
    let revision = mutation::lease_revision(tx, work.node(), workload)?;
    let mut release = super::cluster::unassign(tx, work.node(), workload, revision, at)?;
    mutation::fence_vm_permit(&mut release, work.permit);
    write_plan(tx, release)?;
    Ok(())
}

pub(super) fn write_plan(tx: &mut impl Transaction, plan: Plan) -> StorageResult<()> {
    for (key, row) in plan.writes {
        tx.put(key, row)?;
    }
    for (subject, event) in plan.events {
        tx.append_change(subject, event)?;
    }
    Ok(())
}
