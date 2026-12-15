//! Mesh placement admission inside Network: the grant by which a control node
//! attests, for a few seconds, that a host's mesh endpoint is reachable.
//! Container's placement asks [`mesh_admitted`] before it dispatches work.

use super::*;

pub(in crate::apply) const ADMISSION_SECONDS: u64 = 5;
const ADMISSION_NANOS: u64 = ADMISSION_SECONDS * 1_000_000_000;

/// How a host's mesh admission is checked. The controller also requires its
/// own grant, observed recently on its boot clock. A status read has only
/// committed state: any unexpired grant.
#[derive(Clone, Copy)]
pub(in crate::apply) enum Gate {
    Controller {
        controller: NodeActor,
        time: PlacementTime,
    },
    Committed,
}

/// Whether `node` holds a mesh admission that is current for its incarnation
/// and identity revision, unexpired at `clock`, and acceptable to `gate`.
pub(in crate::apply) fn mesh_admitted(
    reader: &impl Reader,
    node: &Node,
    clock: u64,
    gate: Gate,
) -> StorageResult<bool> {
    Ok(matches!(
        reader.get(&RecordKey::MeshPlacementAdmission(node.id))?,
        Some(Record::MeshPlacementAdmission(grant))
            if grant.node.incarnation == node.cluster.incarnation
                && grant.identity_revision == node.cluster.identity.revision
                && clock < grant.expires_at
                && match gate {
                    Gate::Controller { controller, time } => grant.controller == controller
                        && time
                            .elapsed_since(grant.observed)
                            .is_some_and(|age| age < ADMISSION_NANOS),
                    Gate::Committed => true,
                }
    ))
}

/// The grant a control node reports for `target`, after the caller has
/// checked the node's standing. Refused as `InvalidRequest` unless the node
/// has a mesh endpoint, the identity revision is current, the observation is
/// younger than five seconds on the controller's clock and the expiry lies
/// within five seconds of `clock`.
#[allow(clippy::too_many_arguments)]
pub(in crate::apply) fn attest(
    plan: &mut Plan,
    controller: NodeActor,
    time: PlacementTime,
    clock: u64,
    target: &Node,
    node: NodeActor,
    identity_revision: Version,
    expires_at: u64,
    observed: PlacementTime,
) -> Decision<()> {
    if target.cluster.identity.mesh_endpoint().is_none()
        || target.cluster.identity.revision != identity_revision
        || time
            .elapsed_since(observed)
            .is_none_or(|age| age >= ADMISSION_NANOS)
        || expires_at <= clock
        || expires_at > clock.saturating_add(ADMISSION_SECONDS)
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    plan.put(
        RecordKey::MeshPlacementAdmission(node.node_id),
        Record::MeshPlacementAdmission(MeshPlacementAdmission {
            node,
            identity_revision,
            expires_at,
            controller,
            observed,
        }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::cluster_tests::node as node_fixture;

    const CONTROLLER: NodeActor = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 1,
    };
    const HOST: NodeActor = NodeActor {
        node_id: Uuid::from_u128(2),
        incarnation: 4,
    };

    fn time(nanos: u64) -> PlacementTime {
        PlacementTime {
            boot: Uuid::from_u128(9),
            elapsed_nanos: nanos,
        }
    }

    fn host() -> Node {
        let mut host = node_fixture(HOST, false);
        host.cluster.incarnation = HOST.incarnation;
        host.cluster.identity.mesh_public_key =
            "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=".into();
        host.cluster.identity.endpoints = vec!["wg://192.0.2.2:51820".into()];
        host
    }

    fn rejected(result: Decision<()>) -> Option<ErrorCode> {
        match result {
            Err(Failure::Rejected(code)) => Some(code),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn attest_with(
        target: &Node,
        identity_revision: Version,
        observed: PlacementTime,
        now: PlacementTime,
        clock: u64,
        expires_at: u64,
    ) -> (Decision<()>, Plan) {
        let mut plan = Plan::new(Applied::Empty);
        let result = attest(
            &mut plan,
            CONTROLLER,
            now,
            clock,
            target,
            HOST,
            identity_revision,
            expires_at,
            observed,
        );
        (result, plan)
    }

    #[test]
    fn attest_writes_the_grant_and_each_check_refuses_with_invalid_request() {
        let target = host();
        let revision = target.cluster.identity.revision;
        let (ok, plan) = attest_with(&target, revision, time(1_000), time(2_000), 100, 105);
        assert!(ok.is_ok());
        assert_eq!(
            plan.writes,
            vec![(
                RecordKey::MeshPlacementAdmission(HOST.node_id),
                Record::MeshPlacementAdmission(MeshPlacementAdmission {
                    node: HOST,
                    controller: CONTROLLER,
                    observed: time(1_000),
                    identity_revision: revision,
                    expires_at: 105,
                })
            )]
        );
        let five = 5_000_000_000;
        let refused = [
            (
                "stale identity revision",
                attest_with(&target, revision + 1, time(1_000), time(2_000), 100, 105).0,
            ),
            (
                "observed age of five seconds",
                attest_with(&target, revision, time(0), time(five), 100, 105).0,
            ),
            (
                "observation from another boot",
                attest_with(
                    &target,
                    revision,
                    PlacementTime {
                        boot: Uuid::from_u128(8),
                        elapsed_nanos: 1_000,
                    },
                    time(2_000),
                    100,
                    105,
                )
                .0,
            ),
            (
                "expiry beyond clock plus five",
                attest_with(&target, revision, time(1_000), time(2_000), 100, 106).0,
            ),
            (
                "expiry at the clock",
                attest_with(&target, revision, time(1_000), time(2_000), 100, 100).0,
            ),
        ];
        for (case, result) in refused {
            assert_eq!(rejected(result), Some(ErrorCode::InvalidRequest), "{case}");
        }
        let mut no_endpoint = host();
        no_endpoint.cluster.identity.endpoints.clear();
        assert_eq!(
            rejected(attest_with(&no_endpoint, revision, time(1_000), time(2_000), 100, 105).0),
            Some(ErrorCode::InvalidRequest),
            "no mesh endpoint"
        );
        let just_inside = attest_with(&target, revision, time(0), time(five - 1), 100, 105).0;
        assert!(just_inside.is_ok(), "an age under five seconds is accepted");
    }

    #[test]
    fn an_expired_admission_no_longer_admits_placement() {
        let target = host();
        let mut tx = MemoryTransaction::default();
        let (_, plan) = attest_with(
            &target,
            target.cluster.identity.revision,
            time(1_000),
            time(2_000),
            100,
            105,
        );
        for (key, row) in plan.writes {
            tx.put(key, row).unwrap();
        }
        let gate = Gate::Controller {
            controller: CONTROLLER,
            time: time(3_000),
        };
        let admitted = |clock, gate| mesh_admitted(&tx, &target, clock, gate).unwrap();
        assert!(admitted(104, gate));
        assert!(admitted(104, Gate::Committed));
        assert!(!admitted(105, gate), "expired at the expiry");
        assert!(!admitted(105, Gate::Committed));
        let other_controller = Gate::Controller {
            controller: HOST,
            time: time(3_000),
        };
        assert!(!admitted(104, other_controller));
        let mut moved = target.clone();
        moved.cluster.incarnation += 1;
        assert!(!mesh_admitted(&tx, &moved, 104, Gate::Committed).unwrap());
    }
}
