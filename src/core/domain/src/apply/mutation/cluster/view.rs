//! Cluster's typed view of its own records: nodes, capacity ledgers,
//! reservations, protected executions and fences.
//!
//! Cluster's handlers and the apply coordinator read these records here, and
//! the owner ports in [`crate::apply::ports`] are implemented on top of it.
//! The keys below are sealed: each is built in this module only, so no other
//! owner can name one of these records through a typed key.

// The reads without a caller yet gain theirs as peers switch to the view.
#![cfg_attr(not(test), allow(dead_code))]

use super::*;
use crate::apply::ports::{
    CapacityReservations, ClusterFacts, ClusterPermits, ClusterReservations, ExecutionPermits,
    LedgerFact, NodeFact, NodeFacts, ReservationId,
};
use crate::apply::scope::{OwnedKey, Owner, OwnerView};
use crate::cluster_records::protected::{self, AdmitRefusal, RenewRefusal};

/// Declares a sealed Cluster key over one [`RecordKey`] variant.
macro_rules! cluster_key {
    ($(#[$doc:meta])* $name:ident($inner:ty) => $variant:ident, $value:ty, $record:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(in crate::apply) struct $name($inner);

        impl OwnedKey for $name {
            const OWNER: Owner = Owner::Cluster;
            type Value = $value;

            fn record_key(&self) -> RecordKey {
                RecordKey::$variant(self.0)
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                match record {
                    Record::$record(value) => Ok(value),
                    _ => Err(StoreError::Corrupt),
                }
            }

            fn encode(value: Self::Value) -> Record {
                Record::$record(value)
            }
        }
    };
}

cluster_key!(
    /// A node's capacity ledger.
    LedgerKey(Uuid) => CapacityLedger, CapacityLedger, CapacityLedger
);
cluster_key!(
    /// The node a workload's reservation is held on.
    AssignmentKey(Uuid) => AssignmentNode, Uuid, AssignmentNode
);
cluster_key!(
    /// The ledger revision a workload's reservation was taken at.
    AssignmentRevisionKey(Uuid) => AssignmentRevision, Version, ExecutionRevision
);
cluster_key!(
    /// The declarative slot a workload's reservation is bound to.
    ReservationKey(Uuid) => PermanentReservation, PermanentReservation, PermanentReservation
);
cluster_key!(
    /// The permit floor below which a fenced node's executions are fenced.
    FenceKey(NodeActor) => PermanentFence, Version, ExecutionRevision
);
cluster_key!(
    /// The permit floor below which a draining node's executions are fenced.
    DrainKey(NodeActor) => PermanentDrain, Version, ExecutionRevision
);
cluster_key!(
    /// A single fenced execution, by permit ID.
    ExecutionFenceKey(Version) => PermanentExecutionFence, Version, ExecutionRevision
);

/// A workload's reservation on a node's ledger.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct ReservationGrant {
    pub workload_id: Uuid,
    /// The node the reservation is held on. The assignment index stores the
    /// node ID only; its incarnation is the node's, read separately.
    pub node_id: Uuid,
    pub ledger_revision: Version,
    /// The declarative slot, for a permanent replica.
    pub slot: Option<PermanentReservation>,
}

/// The permit floors that fence a node's executions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::apply) struct FenceFloor {
    /// Executions with a permit at or below this are fenced by a node fence.
    pub fence: Version,
    /// Executions with a permit at or below this are fenced by a drain.
    pub drain: Version,
}

/// The node `node` names, refused when its incarnation is stale.
pub(in crate::apply) fn node_at(reader: &impl Reader, node: NodeActor) -> Decision<Node> {
    let value = read_node(reader, node.node_id)?;
    if value.cluster.incarnation != node.incarnation {
        return Err(ErrorCode::StaleIncarnation.into());
    }
    Ok(value)
}

/// A node's capacity ledger, empty when none is stored.
pub(in crate::apply) fn ledger(view: &OwnerView<'_>, id: Uuid) -> StorageResult<CapacityLedger> {
    Ok(view.get(&LedgerKey(id))?.unwrap_or_default())
}

/// The reservation `workload_id` holds, if any.
pub(in crate::apply) fn reservation(
    view: &OwnerView<'_>,
    workload_id: Uuid,
) -> StorageResult<Option<ReservationGrant>> {
    let Some(node_id) = view.get(&AssignmentKey(workload_id))? else {
        return Ok(None);
    };
    let ledger_revision = view
        .get(&AssignmentRevisionKey(workload_id))?
        .ok_or(StoreError::Corrupt)?;
    Ok(Some(ReservationGrant {
        workload_id,
        node_id,
        ledger_revision,
        slot: view.get(&ReservationKey(workload_id))?,
    }))
}

/// A protected execution's lease ledger, retired or not.
pub(in crate::apply) fn protected_execution(
    view: &OwnerView<'_>,
    execution_generation: Uuid,
) -> StorageResult<Option<LeaseLedger>> {
    protected::ledger(view, execution_generation)
}

/// The fence and drain floors recorded for `node`, zero when none is.
pub(in crate::apply) fn fence_floor(
    view: &OwnerView<'_>,
    node: NodeActor,
) -> StorageResult<FenceFloor> {
    Ok(FenceFloor {
        fence: view.get(&FenceKey(node))?.unwrap_or(0),
        drain: view.get(&DrainKey(node))?.unwrap_or(0),
    })
}

/// Whether the execution holding `permit_id` was fenced on its own.
pub(in crate::apply) fn execution_fenced(
    view: &OwnerView<'_>,
    permit_id: Version,
) -> StorageResult<bool> {
    view.contains(&ExecutionFenceKey(permit_id))
}

/// Charges a volume copy's bytes to a node's ledger, within its budgets.
pub(in crate::apply) fn charge_volume(
    ledger: &mut CapacityLedger,
    node: &Node,
    copy_id: Uuid,
    bytes: u64,
) -> Decision<()> {
    if !ledger.volume_copies.contains_key(&copy_id)
        && ledger.volume_copies.len() >= MAX_NODE_VOLUME_COPIES
    {
        return Err(ErrorCode::VolumeContribution.into());
    }
    ledger.volume_copies.insert(copy_id, bytes);
    let (permanent, ephemeral, borrowed) = ledger.usage();
    ledger.check_totals(
        node.cluster.budgets,
        node.inventory.capacity(),
        permanent,
        ephemeral,
        borrowed,
    )?;
    ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    Ok(())
}

/// Appends the writes and events of `staged` to `plan`, in order.
fn absorb(plan: &mut Plan, staged: Plan) {
    plan.writes.extend(staged.writes);
    plan.events.extend(staged.events);
    #[cfg(any(test, feature = "testing"))]
    plan.ported.extend(staged.ported);
}

impl NodeFact {
    fn of(node: &Node) -> Self {
        Self {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
            state: node.cluster.state,
            control: node.cluster.roles.control,
            fenced: node.cluster.placement.fenced,
            ledger_revision: node.cluster.ledger_revision,
        }
    }
}

impl NodeFacts for ClusterFacts<'_> {
    fn current(&self, node: NodeActor) -> Decision<NodeFact> {
        Ok(NodeFact::of(&node_at(&self.reader, node)?))
    }
}

impl CapacityReservations for ClusterReservations<'_> {
    fn ledger(&self, node_id: Uuid) -> StorageResult<LedgerFact> {
        Ok(LedgerFact {
            node_id,
            ledger: ledger(&OwnerView::reader(self.reader), node_id)?,
        })
    }

    fn reserve(
        &self,
        plan: &mut Plan,
        node: &Node,
        request: ReservationRequest,
    ) -> Decision<ReservationId> {
        let view = OwnerView::reader(self.reader);
        let mut value = ledger(&view, node.id)?;
        if view.contains(&AssignmentKey(request.workload_id))? {
            return Err(ErrorCode::AssignmentAlreadyReserved.into());
        }
        let actor = NodeActor {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
        };
        if crate::protected_host_suspect(self.reader, actor)? {
            return Err(ErrorCode::NodeNotActive.into());
        }
        // An active fenced node refuses like placement; any other state is
        // refused by the ledger.
        if node.cluster.state == NodeState::Active && node.cluster.placement.fenced {
            return Err(ErrorCode::NodeFenced.into());
        }
        let workload_id = request.workload_id;
        value.reserve(node, value.revision, request)?;
        let revision = value.revision;
        // The same writes, in the same order, as a committed `Assign`.
        absorb(plan, write_ledger(node.clone(), value, self.at)?);
        plan.put(
            RecordKey::AssignmentRevision(workload_id),
            Record::ExecutionRevision(revision),
        );
        plan.put(
            RecordKey::AssignmentNode(workload_id),
            Record::AssignmentNode(node.id),
        );
        Ok(ReservationId {
            workload_id,
            node_id: node.id,
            revision,
        })
    }

    fn charge_volume(
        &self,
        plan: &mut Plan,
        node: &Node,
        volume_id: Uuid,
        bytes: u64,
    ) -> Decision<()> {
        let mut value = ledger(&OwnerView::reader(self.reader), node.id)?;
        charge_volume(&mut value, node, volume_id, bytes)?;
        absorb(plan, write_ledger(node.clone(), value, self.at)?);
        Ok(())
    }

    fn probe_volume(&self, node: &Node, bytes: u64) -> StorageResult<Option<Version>> {
        let mut value = ledger(&OwnerView::reader(self.reader), node.id)?;
        let revision = value.revision;
        Ok(charge_volume(&mut value, node, Uuid::nil(), bytes)
            .is_ok()
            .then_some(revision))
    }

    fn release_volume(
        &self,
        plan: &mut Plan,
        node: &Node,
        copy_id: Uuid,
        bytes: u64,
    ) -> Decision<()> {
        let mut value = ledger(&OwnerView::reader(self.reader), node.id)?;
        if value.volume_copies.remove(&copy_id) != Some(bytes) {
            return Err(StoreError::Corrupt.into());
        }
        value.revision = value.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
        absorb(plan, write_ledger(node.clone(), value, self.at)?);
        Ok(())
    }

    fn release(&self, plan: &mut Plan, node: NodeActor, workload_id: Uuid) -> Decision<()> {
        absorb(
            plan,
            ephemeral_unassign(&self.reader, node, workload_id, self.at)?,
        );
        Ok(())
    }
}

impl ExecutionPermits for ClusterPermits {
    fn ledger(
        &self,
        reader: &dyn Reader,
        execution_generation: Uuid,
    ) -> StorageResult<Option<LeaseLedger>> {
        protected_execution(&OwnerView::reader(reader), execution_generation)
    }

    fn admit(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        admission: &LeaseAdmission,
    ) -> Decision<()> {
        let staged = protected::admit(
            &plan.view(reader),
            admission,
            &crate::apply::execution::Bindings,
        )?
        .map_err(|refusal| match refusal {
            AdmitRefusal::Lease(LeaseRefusal::SharedContainerHost) => ErrorCode::NoEligibleNode,
            AdmitRefusal::Lease(_) => ErrorCode::InvalidRequest,
            AdmitRefusal::Taken => ErrorCode::AlreadyExists,
        })?;
        staged.into_iter().for_each(|write| plan.stage(write));
        Ok(())
    }

    fn renew(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        renewal: &LeaseRenewal,
        committing_term: u64,
    ) -> Decision<()> {
        let staged = protected::renew(
            &plan.view(reader),
            renewal,
            committing_term,
            &crate::apply::execution::Bindings,
        )?
        .map_err(|refusal| match refusal {
            RenewRefusal::Lease(_) => ErrorCode::InvalidRequest,
            RenewRefusal::Code(code) => code,
        })?;
        staged.into_iter().for_each(|write| plan.stage(write));
        Ok(())
    }

    fn retire(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        execution_generation: Uuid,
    ) -> Decision<()> {
        if let Some(current) = self
            .ledger(reader, execution_generation)?
            .filter(|entry| !entry.retired())
        {
            let execution = current.admission().execution;
            if super::reservation_needs_exact_release(
                &reader,
                execution.node,
                execution.workload_id,
            )? {
                return Err(ErrorCode::PermanentBusy.into());
            }
        }
        let staged = protected::retire(&plan.view(reader), execution_generation)?
            .ok_or(ErrorCode::NotFound)?;
        staged.into_iter().for_each(|write| plan.stage(write));
        Ok(())
    }

    fn retire_for_work(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        work: PermanentWork,
    ) -> StorageResult<bool> {
        let staged = protected::retire_for_work(&plan.view(reader), work)?;
        let retired = staged.is_some();
        if let Some(write) = staged {
            plan.stage(write);
        }
        Ok(retired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::cluster_tests::{
        admitted_protected_execution, fixture, fixture_node, put_node, HOST,
    };
    use crate::store::MemoryTransaction;

    fn code<T>(decision: Decision<T>) -> Option<ErrorCode> {
        match decision {
            Err(Failure::Rejected(code)) => Some(code),
            _ => None,
        }
    }

    fn view(tx: &MemoryTransaction) -> OwnerView<'_> {
        OwnerView::reader(tx)
    }

    #[test]
    fn node_at_refuses_a_missing_node_and_a_stale_incarnation() {
        let (tx, _) = fixture();
        assert_eq!(
            node_at(&tx, HOST).ok().map(|node| node.id),
            Some(HOST.node_id)
        );
        let missing = NodeActor {
            node_id: Uuid::from_u128(77),
            ..HOST
        };
        assert_eq!(code(node_at(&tx, missing)), Some(ErrorCode::NotFound));
        let stale = NodeActor {
            incarnation: HOST.incarnation + 1,
            ..HOST
        };
        assert_eq!(code(node_at(&tx, stale)), Some(ErrorCode::StaleIncarnation));
    }

    #[test]
    fn node_at_reports_a_fenced_node_with_its_fence() {
        let (mut tx, _) = fixture();
        let mut fenced = fixture_node(&tx, HOST);
        fenced.cluster.placement.fenced = true;
        put_node(&mut tx, fenced);
        let fact = ClusterFacts::new(&tx).current(HOST).ok().unwrap();
        assert!(fact.fenced);
        assert_eq!(
            fence_floor(&view(&tx), HOST).unwrap(),
            FenceFloor::default()
        );
        tx.put(
            RecordKey::PermanentFence(HOST),
            Record::ExecutionRevision(4),
        )
        .unwrap();
        tx.put(
            RecordKey::PermanentDrain(HOST),
            Record::ExecutionRevision(2),
        )
        .unwrap();
        assert_eq!(
            fence_floor(&view(&tx), HOST).unwrap(),
            FenceFloor { fence: 4, drain: 2 }
        );
        assert!(!execution_fenced(&view(&tx), 9).unwrap());
        tx.put(
            RecordKey::PermanentExecutionFence(9),
            Record::ExecutionRevision(9),
        )
        .unwrap();
        assert!(execution_fenced(&view(&tx), 9).unwrap());
        tx.put(RecordKey::PermanentFence(HOST), Record::Tombstone)
            .unwrap();
        assert_eq!(fence_floor(&view(&tx), HOST), Err(StoreError::Corrupt));
    }

    #[test]
    fn ledger_and_reservation_read_empty_and_held_state() {
        let (mut tx, _) = fixture();
        let workload = Uuid::from_u128(500);
        assert_eq!(
            ledger(&view(&tx), Uuid::from_u128(77)).unwrap(),
            CapacityLedger::default()
        );
        assert_eq!(reservation(&view(&tx), workload).unwrap(), None);
        tx.put(
            RecordKey::AssignmentNode(workload),
            Record::AssignmentNode(HOST.node_id),
        )
        .unwrap();
        // An assignment without its revision is corrupt.
        assert_eq!(reservation(&view(&tx), workload), Err(StoreError::Corrupt));
        tx.put(
            RecordKey::AssignmentRevision(workload),
            Record::ExecutionRevision(3),
        )
        .unwrap();
        assert_eq!(
            reservation(&view(&tx), workload).unwrap(),
            Some(ReservationGrant {
                workload_id: workload,
                node_id: HOST.node_id,
                ledger_revision: 3,
                slot: None,
            })
        );
        tx.put(RecordKey::CapacityLedger(HOST.node_id), Record::Tombstone)
            .unwrap();
        assert_eq!(ledger(&view(&tx), HOST.node_id), Err(StoreError::Corrupt));
    }

    #[test]
    fn protected_execution_reads_the_admitted_ledger() {
        let (mut tx, _) = fixture();
        assert_eq!(
            protected_execution(&view(&tx), Uuid::from_u128(92)).unwrap(),
            None
        );
        let renewal = admitted_protected_execution(&mut tx);
        let ledger = protected_execution(&view(&tx), renewal.execution.execution_generation)
            .unwrap()
            .unwrap();
        assert_eq!(ledger.admission().execution, renewal.execution);
        assert!(!ledger.retired());
    }
}
