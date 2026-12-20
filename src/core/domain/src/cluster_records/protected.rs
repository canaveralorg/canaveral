//! Committed admission for an already placed, lease-protected execution.
//!
//! This is Cluster's port for its protected-execution records: the lease
//! ledger, the permit binding and the host contact. Other owners read them
//! through the readers below and stage changes through the writers, which
//! return typed [`Staged`] writes in a fixed order or a refusal. The keys
//! themselves are sealed in [`records`].
use crate::apply::{OwnerView, Staged};
use crate::persistence::installation_epoch;
use crate::{
    permanent_assignment, Collection, Command, ErrorCode, Fingerprint, HostContact, HostRole,
    LeaseAdmission, LeaseBinding, LeaseLedger, LeaseRefusal, LeaseRenewal, Mutation, Node,
    NodeActor, NodeState, Object, PermanentKind, PermanentProtection, PermanentState,
    PermanentWork, ProjectScope, Reader, Record, RecordKey, RemotePlacement, RemoteResult,
    Resource, StorageResult, StoreError, Subject, Version, LEASE_DURATION_NS,
};
use uuid::Uuid;

pub(crate) mod records;
pub use records::{AdmissionId, ContactId, PermitId};

/// Why an admission was refused. The apply arm maps it to the error code
/// that receipts replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AdmitRefusal {
    Lease(LeaseRefusal),
    /// Another admission holds the execution or the permit.
    Taken,
}

/// Why a renewal was refused. The apply arm maps it to the error code that
/// receipts replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RenewRefusal {
    Lease(LeaseRefusal),
    Code(ErrorCode),
}

pub fn lease_admission(
    reader: &dyn Reader,
    execution_generation: Uuid,
) -> StorageResult<Option<LeaseAdmission>> {
    Ok(ledger(&OwnerView::reader(reader), execution_generation)?
        .filter(|record| !record.retired())
        .map(|record| record.admission()))
}

/// Inspect one key of a complete transactional inventory. Check the permit
/// index in both directions so an orphan cannot hide an execution. Emit each
/// ledger once, including retired rows whose last grant can still be draining.
pub fn lease_inventory_row(
    reader: &dyn Reader,
    key: &RecordKey,
) -> StorageResult<Option<LeaseLedger>> {
    let view = OwnerView::reader(reader);
    match key {
        RecordKey::LeaseAdmission(id) => {
            let entry = view.get(id)?.ok_or(StoreError::Corrupt)?;
            let admission = entry.admission();
            if id.get() != admission.execution.execution_generation
                || view.get(&PermitId::new(admission.permit_id))? != Some(id.get())
            {
                return Err(StoreError::Corrupt);
            }
            Ok(Some(entry))
        }
        RecordKey::LeasePermit(permit) => {
            let id = view.get(permit)?.ok_or(StoreError::Corrupt)?;
            let entry = ledger(&view, id)?.ok_or(StoreError::Corrupt)?;
            if entry.admission().permit_id != permit.get() {
                return Err(StoreError::Corrupt);
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Check an in-memory transaction's protected-execution inventory for one
/// incarnation. SQLite supplies its own indexed traversal of the same ledger.
pub(crate) fn active_protected_execution_in_keys<'a>(
    reader: &dyn Reader,
    keys: impl Iterator<Item = &'a RecordKey>,
    node: NodeActor,
) -> StorageResult<bool> {
    let epoch = installation_epoch(reader)?;
    for key in keys {
        if lease_inventory_row(reader, key)?.is_some_and(|ledger| {
            let execution = ledger.admission().execution;
            !ledger.retired() && execution.node == node && execution.epoch == epoch
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A restored grant must still name a live ledger and the same permit.
/// Retired or superseded grants cannot be restored as active receipts.
pub fn check_inventory_grant(
    reader: &dyn Reader,
    request: &LeaseRenewal,
    term: u64,
) -> StorageResult<()> {
    check_inventory_grant_in(reader, request, term, installation_epoch(reader)?)
}

/// [`check_inventory_grant`] for a grant written in `epoch`, which a store
/// after recovery keeps as a hold from an earlier epoch. The grant must name
/// an execution of that epoch, never of a later one, and `epoch` may not be
/// past the committed epoch.
pub fn check_inventory_grant_in(
    reader: &dyn Reader,
    request: &LeaseRenewal,
    term: u64,
    epoch: u64,
) -> StorageResult<()> {
    let key = RecordKey::LeaseAdmission(AdmissionId::new(request.execution.execution_generation));
    let entry = lease_inventory_row(reader, &key)?.ok_or(StoreError::Corrupt)?;
    if entry.retired()
        || entry.admission().execution != request.execution
        || epoch > installation_epoch(reader)?
        || request.execution.epoch != epoch
        || request.duration_nanos != LEASE_DURATION_NS
        || !matches!(entry.record(request, term)?, Err(ErrorCode::AlreadyExists))
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

/// The lease ledger of an execution, retired or not.
pub(crate) fn ledger(
    view: &OwnerView<'_>,
    execution_generation: Uuid,
) -> StorageResult<Option<LeaseLedger>> {
    view.get(&AdmissionId::new(execution_generation))
}

/// Admits a protected execution: the permit binding, then the ledger. An
/// identical live admission stages nothing.
pub(crate) fn admit(
    view: &OwnerView<'_>,
    admission: &LeaseAdmission,
    bindings: &dyn ExecutionBindings,
) -> StorageResult<Result<Vec<Staged>, AdmitRefusal>> {
    if let Err(refusal) = check_admission(view.committed(), admission, bindings)? {
        return Ok(Err(AdmitRefusal::Lease(refusal)));
    }
    let id = admission.execution.execution_generation;
    let permit = PermitId::new(admission.permit_id);
    Ok(match ledger(view, id)? {
        Some(current) if !current.retired() && current.admission() == *admission => Ok(Vec::new()),
        Some(_) => Err(AdmitRefusal::Taken),
        None if !view.contains(&permit)? => Ok(vec![
            Staged::new(permit, id),
            Staged::new(AdmissionId::new(id), LeaseLedger::new(*admission)),
        ]),
        None => Err(AdmitRefusal::Taken),
    })
}

/// Records an accepted renewal on the ledger, then the host contact it
/// proves.
pub(crate) fn renew(
    view: &OwnerView<'_>,
    renewal: &LeaseRenewal,
    committing_term: u64,
    bindings: &dyn ExecutionBindings,
) -> StorageResult<Result<Vec<Staged>, RenewRefusal>> {
    if let Err(refusal) = check_renewal(view.committed(), renewal, bindings)? {
        return Ok(Err(RenewRefusal::Lease(refusal)));
    }
    let id = renewal.execution.execution_generation;
    let current = ledger(view, id)?.ok_or(StoreError::Corrupt)?;
    let recorded = match current.record(renewal, committing_term)? {
        Ok(recorded) => recorded,
        Err(code) => return Ok(Err(RenewRefusal::Code(code))),
    };
    let contact = match super::host_contact::observe(view, renewal.execution.node, None)? {
        Ok(contact) => contact,
        Err(code) => return Ok(Err(RenewRefusal::Code(code))),
    };
    Ok(Ok(vec![
        Staged::new(AdmissionId::new(id), recorded),
        stage_host_contact(contact),
    ]))
}

/// Retires an execution's ledger. `None` when it was never admitted; empty
/// when it is already retired.
pub(crate) fn retire(
    view: &OwnerView<'_>,
    execution_generation: Uuid,
) -> StorageResult<Option<Vec<Staged>>> {
    let Some(mut current) = ledger(view, execution_generation)? else {
        return Ok(None);
    };
    if current.retired() {
        return Ok(Some(Vec::new()));
    }
    current.retire();
    Ok(Some(vec![Staged::new(
        AdmissionId::new(execution_generation),
        current,
    )]))
}

/// A VM's assignment survives a move. Resolve only the immutable permit
/// binding, then check every fact shared by the work and its admission.
/// Detached cleanup may name an earlier permit than the current replica.
pub(crate) fn live_vm_admission(
    view: &OwnerView<'_>,
    work: PermanentWork,
) -> StorageResult<Option<LeaseLedger>> {
    if !matches!(
        work.object.collection,
        Collection::Permanent {
            resource_kind: PermanentKind::Vm,
            ..
        }
    ) {
        return Ok(None);
    }
    let Some(id) = view.get(&PermitId::new(work.permit.id))? else {
        return Ok(None);
    };
    let entry = ledger(view, id)?.ok_or(StoreError::Corrupt)?;
    let admission = entry.admission();
    let execution = admission.execution;
    if admission.binding != LeaseBinding::Vm
        || admission.permit_id != work.permit.id
        || execution.execution_generation != id
        || execution.workload_id != permanent_assignment(work.object, work.replica)
        || execution.node != work.node()
        || execution.generation != work.generation()
    {
        return Err(StoreError::Corrupt);
    }
    Ok((!entry.retired()).then_some(entry))
}

pub(crate) fn permit_has_admission(
    view: &OwnerView<'_>,
    permit_id: Version,
) -> StorageResult<bool> {
    view.contains(&PermitId::new(permit_id))
}

pub(crate) fn vm_admission_retirement(
    view: &OwnerView<'_>,
    work: PermanentWork,
) -> StorageResult<Option<Staged>> {
    Ok(live_vm_admission(view, work)?.map(retire_ledger))
}

fn retire_ledger(mut entry: LeaseLedger) -> Staged {
    entry.retire();
    Staged::new(
        AdmissionId::new(entry.admission().execution.execution_generation),
        entry,
    )
}

/// The permit port Container consumes: retires the live admission bound to
/// this exact container work, if there is one.
pub(crate) fn retire_for_work(
    view: &OwnerView<'_>,
    work: PermanentWork,
) -> StorageResult<Option<Staged>> {
    Ok(container_admission(view, work)?
        .filter(|entry| !entry.retired())
        .map(retire_ledger))
}

/// Stages an observed host contact under its node.
pub(crate) fn stage_host_contact(contact: HostContact) -> Staged {
    Staged::new(ContactId::new(contact.node.node_id), contact)
}

/// The execution generation reserved by a qualified replacement, if any.
pub(crate) fn replacement_generation(
    reader: &dyn Reader,
    permit: Version,
) -> StorageResult<Option<Uuid>> {
    match reader.get(&RecordKey::ReplacementGeneration(permit))? {
        Some(Record::LeaseExecution(generation)) => Ok(Some(generation)),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

/// Whether to apply the entire command at retirement durability. Node
/// fences may release multiple VMs. An older permit can have a recorded
/// stop and a live admission, so its release also needs this durability.
/// Only actual ledger writes select signing evidence to remove.
pub fn may_retire_vm(Command::V2(command): &Command) -> bool {
    use crate::{PermanentObservationState, PermanentRunUpdate, ReplicaState};
    let object = match &command.mutation {
        Mutation::SetPlacementHold { hold, .. } => return hold.fenced,
        Mutation::Unassign { .. } | Mutation::RetireProtectedExecution { .. } => return true,
        Mutation::EditPermanent { object, .. }
        | Mutation::ConfirmPermanentRemoval { object, .. }
        | Mutation::PermitPermanentReport { object, .. }
        | Mutation::FencePermanentExecution { object, .. } => object,
        Mutation::ReportPermanent { object, report } if report.state == ReplicaState::Stopped => {
            object
        }
        Mutation::UpdatePermanentRun {
            work,
            update: PermanentRunUpdate::Cleaned | PermanentRunUpdate::AbandonVmStart { .. },
        } => &work.object,
        Mutation::UpdatePermanentRun {
            work,
            update: PermanentRunUpdate::Observe(sample),
        } if sample.state == PermanentObservationState::Absent => &work.object,
        _ => return false,
    };
    matches!(
        object.collection,
        Collection::Permanent {
            resource_kind: PermanentKind::Vm,
            ..
        }
    )
}

/// Find a terminal remote report's exact protected execution. The caller
/// must apply the authenticated, ordered report before using this mapping.
pub fn terminal_remote_work(Command::V2(command): &Command) -> Option<PermanentWork> {
    let Mutation::RemotePlacement { action, .. } = &command.mutation else {
        return None;
    };
    match &**action {
        RemotePlacement::Report { progress, .. }
            if matches!(
                progress.result,
                RemoteResult::Exited { .. } | RemoteResult::Refused { .. } | RemoteResult::Absent
            ) =>
        {
            Some(progress.work)
        }
        _ => None,
    }
}

pub(crate) fn container_admission(
    view: &OwnerView<'_>,
    work: PermanentWork,
) -> StorageResult<Option<LeaseLedger>> {
    match view.get(&PermitId::new(work.permit.id))? {
        Some(id) => Ok(ledger(view, id)?
            .filter(|ledger| {
                matches!(ledger.admission().binding, LeaseBinding::Container { work: bound, .. } if bound == work)
            })),
        None => Ok(None),
    }
}

/// The local signing confirmation can be dropped only after the domain
/// retired this precise admission in the same apply transaction.
pub fn retired_container_execution(
    reader: &dyn Reader,
    work: PermanentWork,
) -> StorageResult<Option<Uuid>> {
    Ok(container_admission(&OwnerView::reader(reader), work)?
        .filter(|ledger| ledger.retired())
        .map(|ledger| ledger.admission().execution.execution_generation))
}

pub(crate) fn container_fence_floor(
    reader: &dyn Reader,
    node: NodeActor,
    executions: &[Uuid],
) -> StorageResult<Vec<Uuid>> {
    let node_floor = match reader.get(&RecordKey::PermanentFence(node))? {
        Some(Record::ExecutionRevision(revision)) => revision,
        None => 0,
        _ => return Err(StoreError::Corrupt),
    };
    let drain_floor = match reader.get(&RecordKey::PermanentDrain(node))? {
        Some(Record::ExecutionRevision(revision)) => revision,
        None => 0,
        _ => return Err(StoreError::Corrupt),
    };
    let view = OwnerView::reader(reader);
    let mut fenced = Vec::new();
    for &id in executions {
        let Some(ledger) = ledger(&view, id)? else {
            continue;
        };
        let LeaseBinding::Container { work, .. } = ledger.admission().binding else {
            continue;
        };
        if work.node() != node {
            continue;
        }
        let replaced = match reader.get(&RecordKey::Subject(Subject::Object(work.object)))? {
            Some(Record::Resource(Resource::Permanent(value))) => {
                value.state == PermanentState::Deleting
                    || value.generation != work.generation()
                    || work.replica >= value.spec.replica_count()
            }
            Some(Record::Pruned) | None => true,
            _ => return Err(StoreError::Corrupt),
        };
        if ledger.retired()
            || replaced
            || drain_floor >= work.permit.id
            || node_floor >= work.permit.id
            || reader
                .get(&RecordKey::PermanentExecutionFence(work.permit.id))?
                .is_some()
        {
            fenced.push(id);
        }
    }
    fenced.sort_unstable();
    fenced.dedup();
    Ok(fenced)
}

/// Whether the owner of the bound work has committed it. Cluster checks the
/// node, epoch, roster and permit fields itself and then asks this question
/// exactly once; composition answers it from Compute for VM work and from
/// Container for service work, so Cluster names neither.
pub(crate) trait ExecutionBindings {
    /// Whether `work` is the committed, placed VM replica on `node`.
    fn committed_vm(
        &self,
        reader: &dyn Reader,
        node: &Node,
        project: ProjectScope,
        work: PermanentWork,
    ) -> StorageResult<bool>;

    /// Whether `work` is the committed container replica for `launch` on
    /// `node`.
    fn committed_container(
        &self,
        reader: &dyn Reader,
        node: &Node,
        project: ProjectScope,
        work: PermanentWork,
        launch: Fingerprint,
    ) -> StorageResult<bool>;
}

pub(crate) fn check_admission(
    reader: &dyn Reader,
    admission: &LeaseAdmission,
    bindings: &dyn ExecutionBindings,
) -> StorageResult<Result<(), LeaseRefusal>> {
    let execution = admission.execution;
    if execution.epoch != installation_epoch(reader)? {
        return Ok(Err(LeaseRefusal::UnsupportedEpoch));
    }
    if super::protected_host_authority_closed(reader, execution.node)? {
        return Ok(Err(LeaseRefusal::NotAdmitted));
    }
    if admission.permit_id == 0
        || !admission.admission.is_valid()
        || !(admission.roster.is_valid() || admission.roster.is_genesis())
        || admission.roster.index > admission.admission.index
        || admission.required_revocation > admission.admission.index
        || admission.voter_keys_digest == [0; 32]
        || execution.workload_id.is_nil()
        || execution.generation == 0
        || execution.execution_generation.is_nil()
        || execution.boot_origin.is_nil()
        || execution.supervisor_origin == 0
    {
        return Ok(Err(LeaseRefusal::InvalidRequest));
    }
    if !matches!(
        reader.get(&RecordKey::Subject(Subject::Installation))?,
        Some(Record::Resource(Resource::Installation(installation)))
            if installation.id == execution.installation_id
    ) {
        return Ok(Err(LeaseRefusal::NotAdmitted));
    }
    let node = match reader.get(&RecordKey::Subject(Subject::Object(Object {
        collection: Collection::Nodes,
        id: execution.node.node_id,
    })))? {
        Some(Record::Resource(Resource::Node(node)))
            if node.cluster.state == NodeState::Active
                && node.cluster.incarnation == execution.node.incarnation =>
        {
            node
        }
        _ => return Ok(Err(LeaseRefusal::NotAdmitted)),
    };
    if replacement_generation(reader, admission.permit_id)?
        .is_some_and(|generation| generation != execution.execution_generation)
    {
        return Ok(Err(LeaseRefusal::ExecutionMismatch));
    }
    match admission.binding {
        LeaseBinding::Vm => {
            if !node.cluster.roles.host.contains(&HostRole::Vm) {
                return Ok(Err(LeaseRefusal::NotAdmitted));
            }
            // The binding is the committed reservation and permit behind the
            // workload ID, so a VM admission needs no extra record fields.
            let reservation =
                match reader.get(&RecordKey::PermanentReservation(execution.workload_id))? {
                    Some(Record::PermanentReservation(reservation)) => reservation,
                    None => return Ok(Err(LeaseRefusal::ExecutionMismatch)),
                    _ => return Err(StoreError::Corrupt),
                };
            let Collection::Permanent {
                project,
                resource_kind: PermanentKind::Vm,
            } = reservation.object.collection
            else {
                return Ok(Err(LeaseRefusal::ExecutionMismatch));
            };
            let permit = match reader.get(&RecordKey::PermanentPermit(
                reservation.object,
                reservation.replica,
            ))? {
                Some(Record::PermanentPermit(permit)) => Some(permit),
                None => None,
                _ => return Err(StoreError::Corrupt),
            };
            let Some(permit) = permit.filter(|permit| {
                permit.id == admission.permit_id
                    && permit.node == execution.node
                    && permit.generation == execution.generation
                    && permit.reservation_revision.is_some()
            }) else {
                return Ok(Err(LeaseRefusal::ExecutionMismatch));
            };
            if permanent_assignment(reservation.object, reservation.replica)
                != execution.workload_id
                || reservation.node != execution.node
                || reservation.generation != execution.generation
            {
                return Ok(Err(LeaseRefusal::ExecutionMismatch));
            }
            let work = PermanentWork {
                object: reservation.object,
                replica: reservation.replica,
                permit,
            };
            if bindings.committed_vm(reader, &node, project, work)? {
                Ok(Ok(()))
            } else {
                Ok(Err(LeaseRefusal::NotAdmitted))
            }
        }
        LeaseBinding::Container { work, launch } => {
            let Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            } = work.object.collection
            else {
                return Ok(Err(LeaseRefusal::ExecutionMismatch));
            };
            if permanent_assignment(work.object, work.replica) != execution.workload_id
                || work.node() != execution.node
                || work.generation() != execution.generation
                || work.permit.id != admission.permit_id
                || work.permit.protection != PermanentProtection::Local
                || work.permit.reservation_revision.is_none()
            {
                return Ok(Err(LeaseRefusal::ExecutionMismatch));
            }
            if node.cluster.tenancy == crate::NodeTenancy::Shared {
                return Ok(Err(LeaseRefusal::SharedContainerHost));
            }
            if bindings.committed_container(reader, &node, project, work, launch)? {
                Ok(Ok(()))
            } else {
                Ok(Err(LeaseRefusal::NotAdmitted))
            }
        }
    }
}

/// Validate solely against rows from one applied transaction or snapshot.
/// The caller checks the authenticated peer, applied position and Raft term.
/// The owners of the bound work answer through the composed binding facts.
pub fn check_lease_renewal(
    reader: &dyn Reader,
    renewal: &LeaseRenewal,
) -> StorageResult<Result<(), LeaseRefusal>> {
    check_renewal(reader, renewal, &crate::apply::execution::Bindings)
}

/// [`check_lease_renewal`] with the binding facts passed in.
pub(crate) fn check_renewal(
    reader: &dyn Reader,
    renewal: &LeaseRenewal,
    bindings: &dyn ExecutionBindings,
) -> StorageResult<Result<(), LeaseRefusal>> {
    if renewal.execution.epoch != installation_epoch(reader)? {
        return Ok(Err(LeaseRefusal::UnsupportedEpoch));
    }
    if renewal.challenge == 0 || renewal.duration_nanos != LEASE_DURATION_NS {
        return Ok(Err(LeaseRefusal::InvalidRequest));
    }
    let Some(admission) = lease_admission(reader, renewal.execution.execution_generation)? else {
        return Ok(Err(LeaseRefusal::NotAdmitted));
    };
    if admission.execution != renewal.execution
        || admission.permit_id != renewal.permit_id
        || admission.admission != renewal.admission
        || admission.required_revocation != renewal.required_revocation
    {
        return Ok(Err(LeaseRefusal::ExecutionMismatch));
    }
    if OwnerView::reader(reader).get(&PermitId::new(renewal.permit_id))?
        != Some(renewal.execution.execution_generation)
    {
        return Err(StoreError::Corrupt);
    }
    let expected = reader
        .renewal_roster()
        .unwrap_or(crate::persistence::RenewalRosterEvidence {
            position: admission.roster,
            voter_keys_digest: admission.voter_keys_digest,
        });
    if expected.position != renewal.roster
        || expected.voter_keys_digest != renewal.voter_keys_digest
    {
        return Ok(Err(LeaseRefusal::RosterMismatch));
    }
    check_admission(reader, &admission, bindings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryTransaction;
    use crate::{
        HostPlatform, Installation, LeasePosition, NodeInventory, ProtectedExecution, ReportPermit,
        Transaction,
    };
    use std::cell::Cell;

    const INSTALLATION: Uuid = Uuid::from_u128(1);
    const ACTOR: NodeActor = NodeActor {
        node_id: Uuid::from_u128(2),
        incarnation: 3,
    };

    /// Answers the binding question from a script and counts how often it
    /// is asked.
    struct Scripted {
        answer: bool,
        asked: Cell<u32>,
    }

    impl ExecutionBindings for Scripted {
        fn committed_vm(
            &self,
            _: &dyn Reader,
            _: &Node,
            _: ProjectScope,
            _: PermanentWork,
        ) -> StorageResult<bool> {
            unreachable!("a container binding never asks Compute")
        }

        fn committed_container(
            &self,
            _: &dyn Reader,
            node: &Node,
            _: ProjectScope,
            _: PermanentWork,
            _: Fingerprint,
        ) -> StorageResult<bool> {
            assert_eq!(node.id, ACTOR.node_id);
            self.asked.set(self.asked.get() + 1);
            Ok(self.answer)
        }
    }

    /// Only Cluster's own rows: the installation and an active node. No
    /// Container or Compute record exists.
    fn rows() -> MemoryTransaction {
        let mut tx = MemoryTransaction::default();
        tx.put(
            RecordKey::Subject(Subject::Installation),
            Record::Resource(Resource::Installation(Installation {
                id: INSTALLATION,
                name: "installation".into(),
                created_at: 1,
                version: 1,
            })),
        )
        .unwrap();
        let mut node = Node {
            id: ACTOR.node_id,
            name: "host".into(),
            created_at: 1,
            version: 1,
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 1,
                memory_bytes: 4096,
                gpu_memory_bytes: None,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
                reported_at: 1,
            },
            cluster: Box::default(),
        };
        node.cluster.incarnation = ACTOR.incarnation;
        node.cluster.state = NodeState::Active;
        node.cluster.tenancy = crate::NodeTenancy::Dedicated {
            organisation_id: Uuid::from_u128(4),
        };
        tx.put(
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Nodes,
                id: ACTOR.node_id,
            })),
            Record::Resource(Resource::Node(node)),
        )
        .unwrap();
        tx
    }

    fn admission() -> LeaseAdmission {
        let object = Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(4),
                    project_id: Uuid::from_u128(5),
                },
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::from_u128(6),
        };
        let work = PermanentWork {
            object,
            replica: 0,
            permit: ReportPermit {
                id: 7,
                reservation_revision: Some(8),
                protection: PermanentProtection::Local,
                node: ACTOR,
                generation: 9,
            },
        };
        let position = LeasePosition {
            term: 1,
            index: 10,
            leader: Uuid::from_u128(11),
        };
        LeaseAdmission {
            execution: ProtectedExecution {
                installation_id: INSTALLATION,
                workload_id: permanent_assignment(object, 0),
                node: ACTOR,
                generation: 9,
                execution_generation: Uuid::from_u128(12),
                epoch: crate::INITIAL_EPOCH,
                boot_origin: Uuid::from_u128(13),
                supervisor_origin: 14,
            },
            binding: LeaseBinding::Container {
                work,
                launch: Fingerprint::of(b"launch"),
            },
            permit_id: 7,
            admission: position,
            required_revocation: 0,
            roster: position,
            voter_keys_digest: [15; 32],
        }
    }

    #[test]
    fn lease_inventory_checks_both_keys_and_retains_retired_rows() {
        let admission = admission();
        let id = admission.execution.execution_generation;
        let key = RecordKey::LeaseAdmission(AdmissionId::new(id));
        let index = RecordKey::LeasePermit(PermitId::new(admission.permit_id));
        let mut ledger = LeaseLedger::new(admission);
        for retired in [false, true] {
            if retired {
                ledger.retire();
            }
            let mut tx = rows();
            tx.put(key.clone(), Record::LeaseLedger(Box::new(ledger)))
                .unwrap();
            assert_eq!(lease_inventory_row(&tx, &key), Err(StoreError::Corrupt));
            tx.put(index.clone(), Record::LeaseExecution(id)).unwrap();
            assert_eq!(lease_inventory_row(&tx, &key), Ok(Some(ledger)));
            assert_eq!(lease_inventory_row(&tx, &index), Ok(None));
            let alias = RecordKey::LeasePermit(PermitId::new(admission.permit_id + 1));
            tx.put(alias.clone(), Record::LeaseExecution(id)).unwrap();
            assert_eq!(lease_inventory_row(&tx, &alias), Err(StoreError::Corrupt));
            tx.put(index.clone(), Record::LeaseExecution(Uuid::nil()))
                .unwrap();
            assert_eq!(lease_inventory_row(&tx, &key), Err(StoreError::Corrupt));
            assert_eq!(lease_inventory_row(&tx, &index), Err(StoreError::Corrupt));
        }
    }

    #[test]
    fn admission_asks_the_binding_fact_once() {
        let tx = rows();
        for (answer, expected) in [(true, Ok(())), (false, Err(LeaseRefusal::NotAdmitted))] {
            let fact = Scripted {
                answer,
                asked: Cell::new(0),
            };
            assert_eq!(check_admission(&tx, &admission(), &fact).unwrap(), expected);
            assert_eq!(fact.asked.get(), 1);
        }
        // A refusal Cluster decides itself never reaches the fact.
        let fact = Scripted {
            answer: true,
            asked: Cell::new(0),
        };
        let mut stale = admission();
        stale.permit_id = 70;
        assert_eq!(
            check_admission(&tx, &stale, &fact).unwrap(),
            Err(LeaseRefusal::ExecutionMismatch)
        );
        assert_eq!(fact.asked.get(), 0);
    }

    #[test]
    fn admission_and_renewal_follow_committed_epoch() {
        let mut tx = rows();
        let mut admission = admission();
        let fact = Scripted {
            answer: true,
            asked: Cell::new(0),
        };
        assert_eq!(check_admission(&tx, &admission, &fact).unwrap(), Ok(()));
        tx.put(RecordKey::InstallationEpoch, Record::InstallationEpoch(2))
            .unwrap();
        assert_eq!(
            check_admission(&tx, &admission, &fact).unwrap(),
            Err(LeaseRefusal::UnsupportedEpoch)
        );
        let renewal = LeaseRenewal {
            execution: admission.execution,
            challenge: 1,
            sent_nanos: 1,
            roster: admission.roster,
            voter_keys_digest: admission.voter_keys_digest,
            duration_nanos: LEASE_DURATION_NS,
            term_floor: admission.roster.term,
            permit_id: admission.permit_id,
            admission: admission.admission,
            required_revocation: admission.required_revocation,
        };
        let id = admission.execution.execution_generation;
        let key = RecordKey::LeaseAdmission(AdmissionId::new(id));
        tx.put(
            RecordKey::LeasePermit(PermitId::new(admission.permit_id)),
            Record::LeaseExecution(id),
        )
        .unwrap();
        let old = LeaseLedger::new(admission)
            .record(&renewal, 1)
            .unwrap()
            .unwrap();
        tx.put(key.clone(), Record::LeaseLedger(Box::new(old)))
            .unwrap();
        assert!(!tx.has_active_protected_execution(ACTOR).unwrap());
        assert_eq!(
            check_inventory_grant(&tx, &renewal, 1),
            Err(StoreError::Corrupt)
        );
        // Kept as a hold of the epoch that wrote it, the old grant restores
        // only at that epoch, never as one of the current or a later epoch.
        assert_eq!(check_inventory_grant_in(&tx, &renewal, 1, 1), Ok(()));
        for epoch in [2, 3] {
            assert_eq!(
                check_inventory_grant_in(&tx, &renewal, 1, epoch),
                Err(StoreError::Corrupt)
            );
        }
        assert_eq!(
            check_renewal(&tx, &renewal, &fact).unwrap(),
            Err(LeaseRefusal::UnsupportedEpoch)
        );
        assert_eq!(fact.asked.get(), 1);
        admission.execution.epoch = 2;
        let renewal = LeaseRenewal {
            execution: admission.execution,
            ..renewal
        };
        let current = LeaseLedger::new(admission)
            .record(&renewal, 1)
            .unwrap()
            .unwrap();
        tx.put(key, Record::LeaseLedger(Box::new(current))).unwrap();
        assert!(tx.has_active_protected_execution(ACTOR).unwrap());
        assert_eq!(check_inventory_grant(&tx, &renewal, 1), Ok(()));
        assert_eq!(
            check_inventory_grant_in(&tx, &renewal, 1, 3),
            Err(StoreError::Corrupt)
        );
        assert_eq!(check_renewal(&tx, &renewal, &fact).unwrap(), Ok(()));
        assert_eq!(fact.asked.get(), 2);
    }
}
