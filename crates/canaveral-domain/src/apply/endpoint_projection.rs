//! Composition of Network's endpoint inputs.
//!
//! This is the only place that combines Container readiness, Cluster node
//! facts and Network. Container supplies ready replicas; this module checks
//! the consumer, the reservation behind each assignment, the replica's node,
//! generation and host eligibility, and hands Network the
//! [`EndpointCandidate`] values it addresses. Everything is read through
//! the reader at the committed maintenance clock the caller passes: nothing
//! is written, no wall clock is read and no mirror record is kept. A missing
//! node or a stale incarnation skips a replica and never fails the read.

use super::container::readiness;
use super::network::EndpointGrants;
use super::*;
use crate::network::EndpointCandidate;

/// Network's endpoint input composed from committed Container and Cluster
/// facts, for the ingress projection and route status.
pub(super) struct ComposedEndpoints<'r, R: Reader> {
    pub(super) reader: &'r R,
}

fn service_object(project: ProjectScope, service_id: Uuid) -> Object {
    obj(
        Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        service_id,
    )
}

impl<R: Reader> EndpointGrants for ComposedEndpoints<'_, R> {
    fn declared_port(
        &self,
        project: ProjectScope,
        service_id: Uuid,
        port_name: &str,
    ) -> Decision<Option<u16>> {
        let object = service_object(project, service_id);
        let Some(Resource::Permanent(service)) = object_resource(self.reader, object)? else {
            return Ok(None);
        };
        let PermanentConfig::Service(spec) = &service.spec.workload else {
            return Err(StoreError::Corrupt.into());
        };
        if service.state != PermanentState::Desired {
            return Ok(None);
        }
        Ok(spec
            .containers
            .iter()
            .flat_map(|container| &container.ports)
            .find(|declared| declared.name == port_name)
            .map(|declared| declared.port))
    }

    fn ready(
        &self,
        project: ProjectScope,
        service_id: Uuid,
        clock: Timestamp,
    ) -> Decision<Vec<EndpointCandidate>> {
        let object = service_object(project, service_id);
        let Some(Resource::Permanent(value)) = object_resource(self.reader, object)? else {
            return Ok(Vec::new());
        };
        Ok(readiness::ready_set(self.reader, object, &value, clock)?
            .into_iter()
            .filter(|ready| ready.host_eligible)
            .map(|ready| EndpointCandidate {
                node: ready.work.node(),
                assignment: permanent_assignment(object, ready.replica),
                service_id,
                replica: ready.replica,
                permit: ready.work.permit.id,
                valid_until: ready.valid_until,
            })
            .collect())
    }
}

/// The project whose endpoints the execution `consumer` may read, with the
/// refusals in their order: a caller that is not a node is
/// `Unauthenticated`; a node reading through another host's execution is
/// `PermanentReportAuthority`; a consumer that is not a service, a host that
/// may no longer run the project's containers and an execution that is not
/// runnable under exactly the consumer's permit are `NotFound`.
pub(super) fn consumer_project(
    reader: &impl Reader,
    identity: Identity,
    consumer: PermanentWork,
) -> Decision<ProjectScope> {
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    // Binds a discovery read to its caller: control passes the authenticated
    // host, which reads only through one of its own executions.
    if actor != consumer.node() {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let Collection::Permanent {
        resource_kind: PermanentKind::Service,
        project,
    } = consumer.object.collection
    else {
        return Err(ErrorCode::NotFound.into());
    };
    if !canaveral_domain_container::eligible(
        &mutation::cluster_view::node_at(reader, actor)?,
        project,
    ) {
        return Err(ErrorCode::NotFound.into());
    }
    let execution = permanent::execution(reader, identity, consumer.object, consumer.replica)?;
    if execution.permit != Some(consumer.permit) || !execution.runnable {
        return Err(ErrorCode::NotFound.into());
    }
    Ok(project)
}

/// The ready service replicas behind `assignments` of `project`'s network,
/// in assignment order. Each assignment must be a reservation of exactly that
/// node and assignment in `collection`, or the read is `Corrupt`. A replica
/// that is not ready at `clock`, runs on another node or generation, or
/// whose host may no longer serve the project is skipped.
pub(super) fn project_candidates(
    reader: &impl Reader,
    collection: Collection,
    assignments: &[(NodeActor, Uuid)],
    clock: Timestamp,
) -> Decision<Vec<EndpointCandidate>> {
    let mut candidates = Vec::new();
    for &(node, assignment) in assignments {
        let Some(Record::PermanentReservation(held)) =
            reader.get(&RecordKey::PermanentReservation(assignment))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        if held.node != node
            || held.object.collection != collection
            || permanent_assignment(held.object, held.replica) != assignment
        {
            return Err(StoreError::Corrupt.into());
        }
        let Some(ready) = readiness::ready(reader, held.object, held.replica, clock)? else {
            continue;
        };
        if ready.work.node() != node
            || ready.work.generation() != held.generation
            || !ready.host_eligible
        {
            continue;
        }
        candidates.push(EndpointCandidate {
            node,
            assignment,
            service_id: held.object.id,
            replica: held.replica,
            permit: ready.work.permit.id,
            valid_until: ready.valid_until,
        });
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryTransaction;

    const HOST: NodeActor = NodeActor {
        node_id: Uuid::from_u128(0x10),
        incarnation: 2,
    };

    fn project() -> ProjectScope {
        ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        }
    }

    fn service() -> Object {
        service_object(project(), Uuid::from_u128(3))
    }

    fn consumer(object: Object, node: NodeActor) -> PermanentWork {
        PermanentWork {
            object,
            replica: 0,
            permit: ReportPermit {
                id: 4,
                reservation_revision: Some(1),
                protection: PermanentProtection::Local,
                node,
                generation: 1,
            },
        }
    }

    fn host(tenancy: NodeTenancy, incarnation: u64) -> Node {
        let mut cluster = NodeCluster {
            incarnation,
            tenancy,
            ..NodeCluster::default()
        };
        cluster.roles.host.insert(HostRole::Container);
        cluster.identity.enrolment_public_key = Some("fixture".into());
        Node {
            id: HOST.node_id,
            name: "Fixture host".into(),
            created_at: 1,
            version: 1,
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 1,
                memory_bytes: 1024,
                gpu_memory_bytes: None,
                reported_at: 1,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
            },
            cluster: Box::new(cluster),
        }
    }

    fn with_host(node: Node) -> MemoryTransaction {
        let mut tx = MemoryTransaction::default();
        tx.put(
            RecordKey::Subject(Subject::Object(obj(Collection::Nodes, node.id))),
            Record::Resource(Resource::Node(node)),
        )
        .unwrap();
        tx
    }

    fn refusal(tx: &MemoryTransaction, identity: Identity, work: PermanentWork) -> ErrorCode {
        match consumer_project(tx, identity, work) {
            Err(Failure::Rejected(code)) => code,
            Err(Failure::Store(error)) => panic!("expected a refusal, got {error:?}"),
            Ok(project) => panic!("expected a refusal, got {project:?}"),
        }
    }

    #[test]
    fn consumer_refusals_keep_their_codes_and_precedence() {
        let dedicated = NodeTenancy::Dedicated {
            organisation_id: project().organisation_id,
        };
        let tx = with_host(host(dedicated, HOST.incarnation));
        let foreign = NodeActor {
            node_id: Uuid::from_u128(0x11),
            incarnation: 1,
        };
        let vm = Object {
            collection: Collection::Permanent {
                project: project(),
                resource_kind: PermanentKind::Vm,
            },
            ..service()
        };
        // A caller that is not a node is refused before anything else.
        assert_eq!(
            refusal(&tx, Identity::Anonymous, consumer(vm, foreign)),
            ErrorCode::Unauthenticated
        );
        // A node reading through another host's execution, even a VM's.
        assert_eq!(
            refusal(&tx, Identity::Node(HOST), consumer(vm, foreign)),
            ErrorCode::PermanentReportAuthority
        );
        // A consumer that is not a service, before the host is read: a stale
        // incarnation would otherwise refuse with its own code.
        let stale = NodeActor {
            incarnation: HOST.incarnation + 1,
            ..HOST
        };
        assert_eq!(
            refusal(&tx, Identity::Node(stale), consumer(vm, stale)),
            ErrorCode::NotFound
        );
        // An ineligible host, before its execution is read.
        let shared = with_host(host(NodeTenancy::Shared, HOST.incarnation));
        assert_eq!(
            refusal(&shared, Identity::Node(HOST), consumer(service(), HOST)),
            ErrorCode::NotFound
        );
        // An eligible host without a runnable execution under the permit.
        assert_eq!(
            refusal(&tx, Identity::Node(HOST), consumer(service(), HOST)),
            ErrorCode::NotFound
        );
    }

    #[test]
    fn a_reservation_on_another_node_is_corrupt() {
        let mut tx = MemoryTransaction::default();
        let assignment = permanent_assignment(service(), 0);
        let other = NodeActor {
            node_id: Uuid::from_u128(0x11),
            incarnation: 1,
        };
        tx.put(
            RecordKey::PermanentReservation(assignment),
            Record::PermanentReservation(PermanentReservation {
                object: service(),
                replica: 0,
                generation: 1,
                node: other,
            }),
        )
        .unwrap();
        assert!(matches!(
            project_candidates(&tx, service().collection, &[(HOST, assignment)], 50),
            Err(Failure::Store(StoreError::Corrupt))
        ));
        // So is a reservation of another collection or replica.
        let vm = Collection::Permanent {
            project: project(),
            resource_kind: PermanentKind::Vm,
        };
        assert!(matches!(
            project_candidates(&tx, vm, &[(other, assignment)], 50),
            Err(Failure::Store(StoreError::Corrupt))
        ));
        // An assignment without any reservation is corrupt too.
        assert!(matches!(
            project_candidates(
                &tx,
                service().collection,
                &[(HOST, Uuid::from_u128(99))],
                50
            ),
            Err(Failure::Store(StoreError::Corrupt))
        ));
    }
}
