//! Cluster facts that decide whether a node may run one execution grant:
//! the node's standing, its drain and fence watermarks, the grant's own
//! execution fence and the slot's committed reservation. Compute and
//! Container read these typed facts inside their own apply transaction
//! instead of the Cluster records.
use crate::{
    permanent_assignment, HostRole, Node, NodeActor, NodeState, Object, PermanentReservation,
    PermanentWork, Reader, Record, RecordKey, ReportPermit, StorageResult, StoreError, Version,
};
use std::collections::BTreeSet;

/// Whether a node stands to run an execution grant, as committed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExecutionStanding {
    /// The node is an active cluster member.
    pub(crate) active: bool,
    /// The node is fenced from placement.
    pub(crate) fenced: bool,
    /// The node is draining.
    pub(crate) draining: bool,
    /// Grants up to this permit ID are drained from the node incarnation.
    pub(crate) drain_watermark: Version,
    /// Grants up to this permit ID are fenced on the node incarnation.
    pub(crate) fence_watermark: Version,
    /// The grant itself carries an execution fence.
    pub(crate) execution_fenced: bool,
    /// The host roles the node offers.
    pub(crate) host_roles: BTreeSet<HostRole>,
}

impl ExecutionStanding {
    /// Whether the node may still run `permit`: it is active, neither fenced
    /// nor draining, and no drain, fence or execution fence covers the
    /// permit.
    pub(crate) fn admits(&self, permit: ReportPermit) -> bool {
        self.active
            && !self.fenced
            && !self.draining
            && self.drain_watermark < permit.id
            && self.fence_watermark < permit.id
            && !self.execution_fenced
    }
}

fn watermark(reader: &impl Reader, key: RecordKey) -> StorageResult<Version> {
    match reader.get(&key)? {
        None => Ok(0),
        Some(Record::ExecutionRevision(revision)) => Ok(revision),
        _ => Err(StoreError::Corrupt),
    }
}

/// The standing of `node`, the current record of `actor`, for the grant
/// `permit_id`. It reads the drain watermark, the fence watermark and the
/// execution fence, in that order.
pub(crate) fn execution_standing(
    reader: &impl Reader,
    node: &Node,
    actor: NodeActor,
    permit_id: Version,
) -> StorageResult<ExecutionStanding> {
    let drain_watermark = watermark(reader, RecordKey::PermanentDrain(actor))?;
    let fence_watermark = watermark(reader, RecordKey::PermanentFence(actor))?;
    let execution_fenced = reader
        .get(&RecordKey::PermanentExecutionFence(permit_id))?
        .is_some();
    Ok(ExecutionStanding {
        active: node.cluster.state == NodeState::Active,
        fenced: node.cluster.placement.fenced,
        draining: node.cluster.placement.draining,
        drain_watermark,
        fence_watermark,
        execution_fenced,
        host_roles: node.cluster.roles.host.clone(),
    })
}

/// The committed capacity reservation of one replica slot and its
/// assignment revision, which a permit's `reservation_revision` must match.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SlotReservation {
    pub(crate) reservation: Option<PermanentReservation>,
    /// `None` until the slot is first assigned.
    pub(crate) revision: Option<Version>,
}

/// The reservation and the assignment revision of `object`'s `replica`.
pub(crate) fn slot_reservation(
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> StorageResult<SlotReservation> {
    let workload = permanent_assignment(object, replica);
    let reservation = match reader.get(&RecordKey::PermanentReservation(workload))? {
        Some(Record::PermanentReservation(reservation)) => Some(reservation),
        None => None,
        _ => return Err(StoreError::Corrupt),
    };
    let revision = match watermark(reader, RecordKey::AssignmentRevision(workload))? {
        0 => None,
        value => Some(value),
    };
    Ok(SlotReservation {
        reservation,
        revision,
    })
}

/// The retirement of a container execution's live protected admission: the
/// record to write in the same transaction, or `None` when there is no live
/// admission for exactly this work.
pub(crate) fn container_admission_retirement(
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<Option<(RecordKey, Record)>> {
    let Some(mut admission) =
        super::protected::container_admission(reader, work)?.filter(|entry| !entry.retired)
    else {
        return Ok(None);
    };
    admission.retired = true;
    Ok(Some((
        RecordKey::LeaseAdmission(admission.admission.execution.execution_generation),
        Record::LeaseLedger(Box::new(admission)),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryTransaction;
    use crate::{
        Collection, HostPlatform, NodeInventory, PermanentKind, PermanentProtection, ProjectScope,
    };
    use uuid::Uuid;

    const ACTOR: NodeActor = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 2,
    };

    fn node() -> Node {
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
        node.cluster.roles.host = [HostRole::Vm].into();
        node
    }

    fn permit(id: Version) -> ReportPermit {
        ReportPermit {
            id,
            reservation_revision: Some(3),
            protection: PermanentProtection::Local,
            node: ACTOR,
            generation: 1,
        }
    }

    fn object() -> Object {
        Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(10),
                    project_id: Uuid::from_u128(11),
                },
                resource_kind: PermanentKind::Vm,
            },
            id: Uuid::from_u128(12),
        }
    }

    #[test]
    fn execution_standing_reads_each_watermark_and_the_node_standing() {
        let empty = MemoryTransaction::default();
        let clear = execution_standing(&empty, &node(), ACTOR, 5).unwrap();
        assert_eq!(
            clear,
            ExecutionStanding {
                active: true,
                fenced: false,
                draining: false,
                drain_watermark: 0,
                fence_watermark: 0,
                execution_fenced: false,
                host_roles: [HostRole::Vm].into(),
            }
        );
        assert!(clear.admits(permit(5)));

        let marked = MemoryTransaction::from_rows([
            (
                RecordKey::PermanentDrain(ACTOR),
                Record::ExecutionRevision(4),
            ),
            (
                RecordKey::PermanentFence(ACTOR),
                Record::ExecutionRevision(6),
            ),
            (
                RecordKey::PermanentExecutionFence(7),
                Record::ExecutionRevision(7),
            ),
        ]);
        let standing = execution_standing(&marked, &node(), ACTOR, 7).unwrap();
        assert_eq!(standing.drain_watermark, 4);
        assert_eq!(standing.fence_watermark, 6);
        assert!(standing.execution_fenced);
        assert!(!standing.admits(permit(7)), "the grant is fenced");
        let other = execution_standing(&marked, &node(), ACTOR, 8).unwrap();
        assert!(!other.execution_fenced);
        assert!(other.admits(permit(8)));
        assert!(!other.admits(permit(6)), "the fence watermark covers it");
        assert!(!other.admits(permit(4)), "the drain watermark covers it");
        // Another incarnation has its own watermarks.
        let next = NodeActor {
            incarnation: 3,
            ..ACTOR
        };
        let fresh = execution_standing(&marked, &node(), next, 8).unwrap();
        assert_eq!((fresh.drain_watermark, fresh.fence_watermark), (0, 0));

        let mut draining = node();
        draining.cluster.placement.draining = true;
        assert!(!execution_standing(&empty, &draining, ACTOR, 5)
            .unwrap()
            .admits(permit(5)));
        let mut fenced = node();
        fenced.cluster.placement.fenced = true;
        assert!(!execution_standing(&empty, &fenced, ACTOR, 5)
            .unwrap()
            .admits(permit(5)));
        let mut inactive = node();
        inactive.cluster.state = NodeState::Joining;
        assert!(!execution_standing(&empty, &inactive, ACTOR, 5)
            .unwrap()
            .admits(permit(5)));

        let corrupt =
            MemoryTransaction::from_rows([(RecordKey::PermanentFence(ACTOR), Record::Pruned)]);
        assert_eq!(
            execution_standing(&corrupt, &node(), ACTOR, 5),
            Err(StoreError::Corrupt)
        );
    }

    #[test]
    fn slot_reservation_reads_the_reservation_and_its_revision() {
        let empty = MemoryTransaction::default();
        assert_eq!(
            slot_reservation(&empty, object(), 0).unwrap(),
            SlotReservation {
                reservation: None,
                revision: None,
            }
        );
        let reservation = PermanentReservation {
            object: object(),
            replica: 0,
            generation: 1,
            node: ACTOR,
        };
        let workload = permanent_assignment(object(), 0);
        let reserved = MemoryTransaction::from_rows([
            (
                RecordKey::PermanentReservation(workload),
                Record::PermanentReservation(reservation),
            ),
            (
                RecordKey::AssignmentRevision(workload),
                Record::ExecutionRevision(3),
            ),
        ]);
        assert_eq!(
            slot_reservation(&reserved, object(), 0).unwrap(),
            SlotReservation {
                reservation: Some(reservation),
                revision: Some(3),
            }
        );
        // Another replica of the same object has its own slot.
        assert_eq!(
            slot_reservation(&reserved, object(), 1).unwrap(),
            SlotReservation {
                reservation: None,
                revision: None,
            }
        );
        let corrupt = MemoryTransaction::from_rows([(
            RecordKey::PermanentReservation(workload),
            Record::ExecutionRevision(1),
        )]);
        assert_eq!(
            slot_reservation(&corrupt, object(), 0),
            Err(StoreError::Corrupt)
        );
    }

    #[test]
    fn container_admission_retirement_needs_a_live_admission() {
        let work = PermanentWork {
            object: object(),
            replica: 0,
            permit: permit(5),
        };
        assert_eq!(
            container_admission_retirement(&MemoryTransaction::default(), work).unwrap(),
            None
        );
    }
}
