//! Network's ports onto Identity and Cluster. This is the only Network file
//! that reads Identity's records, calls Identity's queries or calls Cluster's
//! node helpers; the rest of Network takes the decisions and facts made here
//! as inputs. CVRL-95's published node facts later replace the Cluster
//! adapters below. Container's ready replicas reach Network only through
//! the [`EndpointGrants`] port, which composition implements.

use super::*;
use crate::apply::identity;

/// A person allowed by policy to publish in `project`, with their project
/// membership. Whether they may publish a given route also depends on
/// Network's own ingress permission record; see [`may_publish`].
pub(in crate::apply::network) struct Publisher {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::apply::network) project: ProjectScope,
    pub(in crate::apply::network) member: Object,
    pub(in crate::apply::network) role: ProjectRole,
    pub(in crate::apply::network) rules: ProjectRules,
}

/// Identity's decision for a publish or withdraw: the policy check first,
/// then `Forbidden` for a caller that is not a person and `NotFound` for a
/// person without a membership of the project.
pub(in crate::apply::network) fn publisher(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
) -> Decision<Publisher> {
    check(
        reader,
        identity,
        Action::PublishIngress,
        Target::Project(project),
    )?;
    let (member, value) = identity::project_membership(reader, identity, project)?;
    Ok(Publisher {
        project,
        member,
        role: value.role,
        rules: identity.rules(),
    })
}

/// The publication rule (D46). Policy admits project owners only (CVRL-308):
/// an owner needs the ingress permission to publish and may always withdraw.
/// Any other role is refused, even with a permission kept from before. Under
/// the earlier rule the permission alone was enough.
pub(in crate::apply::network) fn may_publish(
    publisher: &Publisher,
    permitted: bool,
    withdrawing: bool,
) -> Decision<()> {
    let owner = publisher.role == ProjectRole::Owner;
    let allowed = match publisher.rules {
        ProjectRules::OwnersBuild => owner && (withdrawing || permitted),
        ProjectRules::MembersBuild => (owner && withdrawing) || permitted,
    };
    if allowed {
        Ok(())
    } else {
        Err(ErrorCode::Forbidden.into())
    }
}

/// Whether the organisation exists and is active.
pub(in crate::apply::network) fn organisation_active(
    reader: &impl Reader,
    organisation_id: Uuid,
) -> StorageResult<bool> {
    identity::organisation_active(reader, organisation_id)
}

/// The role of a project member: `NotFound` when the member is missing.
pub(in crate::apply::network) fn member_role(
    reader: &impl Reader,
    member: Object,
) -> Decision<ProjectRole> {
    identity::project_member_role(reader, member)
}

/// That the project exists: `NotFound` otherwise.
pub(in crate::apply::network) fn require_project(
    reader: &impl Reader,
    project: ProjectScope,
) -> Decision<()> {
    identity::require_project(reader, project)
}

/// What Network reads about a node that may host ingress: the facts only,
/// so no other Network file touches the Cluster record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::apply) struct IngressHost {
    /// The node and the incarnation these facts describe.
    pub(in crate::apply) actor: NodeActor,
    /// The node's identity revision, which grants and claims are bound to.
    pub(in crate::apply::network) identity_revision: Version,
    /// Linux, active, with the ingress host role, not fenced and not draining.
    pub(in crate::apply::network) live: bool,
    /// Which workloads the node accepts.
    pub(in crate::apply::network) tenancy: NodeTenancy,
    /// Whether the node holds the control role.
    pub(in crate::apply::network) control: bool,
    /// Whether the node is in the active state.
    pub(in crate::apply::network) active: bool,
}

impl IngressHost {
    /// The facts of a node record.
    pub(in crate::apply) fn from_node(node: &Node) -> Self {
        Self {
            actor: actor(node),
            identity_revision: node.cluster.identity.revision,
            live: node.inventory.platform == HostPlatform::Linux
                && node.cluster.state == NodeState::Active
                && node.cluster.roles.host.contains(&HostRole::Ingress)
                && !node.cluster.placement.fenced
                && !node.cluster.placement.draining,
            tenancy: node.cluster.tenancy,
            control: node.cluster.roles.control,
            active: node.cluster.state == NodeState::Active,
        }
    }

    /// Whether the node may serve `project`'s ingress: live, and its tenancy
    /// admits the project's organisation.
    pub(in crate::apply) fn eligible(&self, project: ProjectScope) -> bool {
        self.live
            && self
                .tenancy
                .permits(Some(project.organisation_id), WorkloadKind::General)
    }
}

/// The node and incarnation of a node record.
pub(in crate::apply::network) fn actor(node: &Node) -> NodeActor {
    NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    }
}

/// The ingress facts of node `node_id`: `NotFound` when it does not exist
/// and `Corrupt` when the object is not a node.
pub(in crate::apply::network) fn ingress_host(
    reader: &impl Reader,
    node_id: Uuid,
) -> Decision<IngressHost> {
    let Resource::Node(node) = required(reader, obj(Collection::Nodes, node_id))? else {
        return Err(StoreError::Corrupt.into());
    };
    Ok(IngressHost::from_node(&node))
}

/// The ingress facts of the node incarnation `node`: `StaleIncarnation` when
/// the node has moved on.
pub(in crate::apply::network) fn ingress_host_at(
    reader: &impl Reader,
    node: NodeActor,
) -> Decision<IngressHost> {
    Ok(IngressHost::from_node(&mutation::cluster_view::node_at(
        reader, node,
    )?))
}

/// The ingress facts of node `node_id`, or `None` when there is no such
/// node.
pub(in crate::apply::network) fn find_ingress_host(
    reader: &impl Reader,
    node_id: Uuid,
) -> StorageResult<Option<IngressHost>> {
    Ok(
        match object_resource(reader, obj(Collection::Nodes, node_id))? {
            Some(Resource::Node(node)) => Some(IngressHost::from_node(&node)),
            _ => None,
        },
    )
}

/// Network's endpoint input: what a service declares and which of its
/// replicas are ready to receive traffic. Composition implements it from
/// committed Container and Cluster facts (`apply::endpoint_projection`), so
/// Network never reads Container's records or judges readiness itself.
pub(in crate::apply) trait EndpointGrants {
    /// The port named `port_name` of the service `service_id` in `project`:
    /// `Some` exactly when the service exists, is desired and declares that
    /// port. A row that is not a service is `Corrupt`.
    fn declared_port(
        &self,
        project: ProjectScope,
        service_id: Uuid,
        port_name: &str,
    ) -> Decision<Option<u16>>;

    /// The ready replicas of the service `service_id` at the committed clock
    /// `clock` whose hosts may still serve `project`, in replica order.
    fn ready(
        &self,
        project: ProjectScope,
        service_id: Uuid,
        clock: Timestamp,
    ) -> Decision<Vec<crate::network::EndpointCandidate>>;
}

/// A fixed endpoint input for Network's own tests: one declared port and
/// the candidates of every service.
#[cfg(test)]
#[derive(Default)]
pub(in crate::apply) struct FakeEndpoints {
    pub(in crate::apply) port: Option<u16>,
    pub(in crate::apply) ready: Vec<crate::network::EndpointCandidate>,
}

#[cfg(test)]
impl EndpointGrants for FakeEndpoints {
    fn declared_port(&self, _: ProjectScope, _: Uuid, _: &str) -> Decision<Option<u16>> {
        Ok(self.port)
    }

    fn ready(
        &self,
        _: ProjectScope,
        service_id: Uuid,
        _: Timestamp,
    ) -> Decision<Vec<crate::network::EndpointCandidate>> {
        Ok(self
            .ready
            .iter()
            .filter(|candidate| candidate.service_id == service_id)
            .copied()
            .collect())
    }
}

/// Cluster's reservation fact for a retiring network member: the declarative
/// slot `assignment` holds, if any. Any other row under the key reads as no
/// reservation, as the member retirement always read it.
pub(in crate::apply) fn member_reservation(
    reader: &impl Reader,
    assignment: Uuid,
) -> StorageResult<Option<PermanentReservation>> {
    Ok(
        match reader.get(&RecordKey::PermanentReservation(assignment))? {
            Some(Record::PermanentReservation(reservation)) => Some(reservation),
            _ => None,
        },
    )
}

/// Cluster's fact for the revision at which `assignment` retired, if one is
/// recorded as an execution revision.
pub(in crate::apply) fn retirement_revision(
    reader: &impl Reader,
    assignment: Uuid,
) -> StorageResult<Option<Version>> {
    Ok(
        match reader.get(&RecordKey::AssignmentRevision(assignment))? {
            Some(Record::ExecutionRevision(revision)) => Some(revision),
            _ => None,
        },
    )
}

/// Bump the capacity ledger revision of `node` and rewrite its record, in
/// that order. Returns the plan and the new revision.
pub(in crate::apply::network) fn bump_node_ledger(
    reader: &impl Reader,
    node: NodeActor,
    at: Timestamp,
) -> Decision<(Plan, Version)> {
    mutation::bump_ledger(reader, node, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: ProjectScope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };

    fn publisher_with(role: ProjectRole) -> Publisher {
        Publisher {
            project: PROJECT,
            member: obj(
                Collection::ProjectMembers { project: PROJECT },
                Uuid::from_u128(3),
            ),
            role,
            rules: ProjectRules::OwnersBuild,
        }
    }

    fn outcome(result: Decision<()>) -> Result<(), ErrorCode> {
        result.map_err(|failure| match failure {
            Failure::Rejected(code) => code,
            Failure::Store(error) => panic!("store error {error:?}"),
        })
    }

    #[test]
    fn may_publish_admits_owners_only_and_follows_the_permission() {
        use ProjectRole::*;
        let cases = [
            (
                "owner withdraws without permission",
                Owner,
                false,
                true,
                Ok(()),
            ),
            (
                "owner publishes without permission",
                Owner,
                false,
                false,
                Err(ErrorCode::Forbidden),
            ),
            (
                "owner publishes with permission",
                Owner,
                true,
                false,
                Ok(()),
            ),
            (
                "member with an earlier permission publishes",
                Member,
                true,
                false,
                Err(ErrorCode::Forbidden),
            ),
            (
                "member with an earlier permission withdraws",
                Member,
                true,
                true,
                Err(ErrorCode::Forbidden),
            ),
            (
                "member without permission publishes",
                Member,
                false,
                false,
                Err(ErrorCode::Forbidden),
            ),
            (
                "member without permission withdraws",
                Member,
                false,
                true,
                Err(ErrorCode::Forbidden),
            ),
            (
                "viewer publishes",
                Viewer,
                false,
                false,
                Err(ErrorCode::Forbidden),
            ),
            (
                "viewer withdraws",
                Viewer,
                false,
                true,
                Err(ErrorCode::Forbidden),
            ),
        ];
        for (case, role, permitted, withdrawing, expected) in cases {
            let publisher = publisher_with(role);
            assert_eq!(publisher.project, PROJECT);
            assert_eq!(
                outcome(may_publish(&publisher, permitted, withdrawing)),
                expected,
                "{case}"
            );
        }
        // An entry from before schema 58: the permission alone was enough,
        // and an owner could withdraw without it.
        for role in [Owner, Member, Viewer] {
            for permitted in [false, true] {
                for withdrawing in [false, true] {
                    let publisher = Publisher {
                        rules: ProjectRules::MembersBuild,
                        ..publisher_with(role)
                    };
                    assert_eq!(
                        outcome(may_publish(&publisher, permitted, withdrawing)).is_ok(),
                        permitted || (withdrawing && role == Owner),
                        "{role:?} {permitted} {withdrawing}"
                    );
                }
            }
        }
    }

    fn node_fixture(
        platform: HostPlatform,
        state: NodeState,
        roles: &[HostRole],
        fenced: bool,
        draining: bool,
        tenancy: NodeTenancy,
    ) -> Node {
        let actor = NodeActor {
            node_id: Uuid::from_u128(40),
            incarnation: 3,
        };
        let mut node = crate::apply::cluster_tests::node(actor, false);
        node.inventory.platform = platform;
        node.cluster.state = state;
        node.cluster.roles.host = roles.iter().copied().collect();
        node.cluster.placement.fenced = fenced;
        node.cluster.placement.draining = draining;
        node.cluster.tenancy = tenancy;
        node.cluster.incarnation = 3;
        node
    }

    #[test]
    fn ingress_host_is_live_and_eligible_by_explicit_rule() {
        use HostPlatform::{Linux, Macos};
        let own = Uuid::from_u128(1);
        let other = Uuid::from_u128(9);
        let ingress = [HostRole::Ingress];
        let shared = NodeTenancy::Shared;
        let cases = [
            (
                "live shared",
                Linux,
                NodeState::Active,
                &ingress[..],
                false,
                false,
                shared,
                true,
                true,
            ),
            (
                "macOS",
                Macos,
                NodeState::Active,
                &ingress[..],
                false,
                false,
                shared,
                false,
                false,
            ),
            (
                "joining",
                Linux,
                NodeState::Joining,
                &ingress[..],
                false,
                false,
                shared,
                false,
                false,
            ),
            (
                "no ingress role",
                Linux,
                NodeState::Active,
                &[HostRole::Vm][..],
                false,
                false,
                shared,
                false,
                false,
            ),
            (
                "no roles",
                Linux,
                NodeState::Active,
                &[][..],
                false,
                false,
                shared,
                false,
                false,
            ),
            (
                "fenced",
                Linux,
                NodeState::Active,
                &ingress[..],
                true,
                false,
                shared,
                false,
                false,
            ),
            (
                "draining",
                Linux,
                NodeState::Active,
                &ingress[..],
                false,
                true,
                shared,
                false,
                false,
            ),
            (
                "dedicated to the project's organisation",
                Linux,
                NodeState::Active,
                &ingress[..],
                false,
                false,
                NodeTenancy::Dedicated {
                    organisation_id: own,
                },
                true,
                true,
            ),
            (
                "dedicated to another organisation",
                Linux,
                NodeState::Active,
                &ingress[..],
                false,
                false,
                NodeTenancy::Dedicated {
                    organisation_id: other,
                },
                true,
                false,
            ),
        ];
        let project = ProjectScope {
            organisation_id: own,
            project_id: Uuid::from_u128(2),
        };
        for (case, platform, state, roles, fenced, draining, tenancy, live, eligible) in cases {
            let node = node_fixture(platform, state, roles, fenced, draining, tenancy);
            let host = IngressHost::from_node(&node);
            assert_eq!(host.live, live, "{case}: live");
            assert_eq!(host.eligible(project), eligible, "{case}: eligible");
            assert_eq!(
                host.actor,
                NodeActor {
                    node_id: Uuid::from_u128(40),
                    incarnation: 3
                },
                "{case}: actor"
            );
            assert_eq!(host.identity_revision, 1, "{case}: revision");
            assert_eq!(host.active, state == NodeState::Active, "{case}: active");
            assert!(!host.control, "{case}: control");
        }
    }

    #[test]
    fn ingress_host_at_refuses_another_incarnation() {
        let node = node_fixture(
            HostPlatform::Linux,
            NodeState::Active,
            &[HostRole::Ingress],
            false,
            false,
            NodeTenancy::Shared,
        );
        let mut tx = MemoryTransaction::default();
        tx.put(
            RecordKey::Subject(Subject::Object(obj(Collection::Nodes, node.id))),
            Record::Resource(Resource::Node(node.clone())),
        )
        .unwrap();
        let current = actor(&node);
        assert!(ingress_host_at(&tx, current).is_ok_and(|host| host.live));
        let stale = NodeActor {
            incarnation: 2,
            ..current
        };
        assert!(matches!(
            ingress_host_at(&tx, stale),
            Err(Failure::Rejected(ErrorCode::StaleIncarnation))
        ));
        assert!(matches!(
            find_ingress_host(&tx, Uuid::from_u128(77)),
            Ok(None)
        ));
        assert!(matches!(
            ingress_host(&tx, Uuid::from_u128(77)),
            Err(Failure::Rejected(ErrorCode::NotFound))
        ));
    }

    #[test]
    fn bump_node_ledger_writes_the_node_then_the_ledger() {
        let node = node_fixture(
            HostPlatform::Linux,
            NodeState::Active,
            &[HostRole::Ingress],
            false,
            false,
            NodeTenancy::Shared,
        );
        let mut tx = MemoryTransaction::default();
        tx.put(
            RecordKey::Subject(Subject::Object(obj(Collection::Nodes, node.id))),
            Record::Resource(Resource::Node(node.clone())),
        )
        .unwrap();
        tx.put(
            RecordKey::CapacityLedger(node.id),
            Record::CapacityLedger(CapacityLedger {
                revision: 6,
                ..CapacityLedger::default()
            }),
        )
        .unwrap();
        let Ok((plan, revision)) = bump_node_ledger(&tx, actor(&node), 50) else {
            panic!("ledger bump failed")
        };
        assert_eq!(revision, 7);
        let keys: Vec<_> = plan.writes.iter().map(|(key, _)| key.clone()).collect();
        assert_eq!(
            keys,
            vec![
                RecordKey::Subject(Subject::Object(obj(Collection::Nodes, node.id))),
                RecordKey::CapacityLedger(node.id),
            ]
        );
        assert_eq!(
            plan.writes[1].1,
            Record::CapacityLedger(CapacityLedger {
                revision: 7,
                ..CapacityLedger::default()
            })
        );
        let Record::Resource(Resource::Node(written)) = &plan.writes[0].1 else {
            panic!("node write expected")
        };
        assert_eq!(written.cluster.ledger_revision, 7);
    }
}
