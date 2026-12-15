use super::*;
use std::collections::BTreeMap;

pub(super) fn issue(
    reader: &impl Reader,
    identity: Identity,
    node: NodeActor,
    identity_revision: Version,
    observations: &IngressObservations,
    challenge_ack: Option<Version>,
    grants: &impl EndpointGrants,
) -> Decision<Plan> {
    if !matches!(identity, Identity::Node(caller) if caller == node) {
        return Err(ErrorCode::Unauthenticated.into());
    }
    let host = ports::ingress_host_at(reader, node)?;
    if host.identity_revision != identity_revision {
        return Err(ErrorCode::IngressNodeUnavailable.into());
    }
    let limits = limits(reader)?;
    let allowed = addresses(reader, node)?;
    let clock = maintenance::clock(reader)?.at;
    let grant_deadline =
        issuer_deadline(clock, INGRESS_GRANT_SECONDS).ok_or(StoreError::Corrupt)?;
    let fence = revision(reader, &RecordKey::IngressFence(node))?;
    let key = RecordKey::IngressProjectionRevision(node);
    let revision = revision(reader, &key)?
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    let mut plan = Plan::new(Applied::Empty);
    if host.live {
        plan.put(
            RecordKey::IngressPlatform(node),
            Record::ExecutionRevision(clock.saturating_add(5)),
        );
    }
    let mut reported = match observations {
        IngressObservations::Legacy(observations) => {
            if observations.len() > MAX_INGRESS_OBSERVATIONS {
                return Err(ErrorCode::InvalidRequest.into());
            }
            report_observations(&mut plan, reader, node, clock, observations)?;
            None
        }
        IngressObservations::Complete(groups) => Some(complete_states(groups)?),
    };
    let report_until = clock.saturating_add(INGRESS_OBSERVATION_SECONDS);
    let mut accepted = BTreeMap::new();
    let mut publications = Vec::new();
    let mut preparations = Vec::new();
    let mut candidates = Vec::new();
    let mut withdrawals = Vec::new();
    for route in routes(
        reader,
        &RecordKey::IngressNode(node),
        MAX_INGRESS_LISTENERS_PER_NODE,
    )? {
        let project = route_project(route)?;
        let mut claim = claim(reader, route)?.ok_or(StoreError::Corrupt)?;
        let attachment = claim
            .attachments
            .iter_mut()
            .find(|candidate| candidate.node == node && !candidate.withdrawn)
            .ok_or(StoreError::Corrupt)?;
        if claim.withdrawal_reason.is_some()
            || claim.generation <= fence
            || attachment.withdrawal_requested
        {
            withdrawals.push(IngressRetirement {
                route,
                generation: claim.generation,
            });
            continue;
        }
        if !host.eligible(project) {
            attachment.withdrawal_requested = true;
            withdrawals.push(IngressRetirement {
                route,
                generation: claim.generation,
            });
            save_claim(&mut plan, claim);
            plan.put(RecordKey::IngressObservation(route, node), Record::Pruned);
            continue;
        }
        if !ports::organisation_active(reader, project.organisation_id)?
            || !delegated(reader, project, claim.port)?
            || !attachment.addresses.iter().all(|ip| allowed.contains(ip))
        {
            continue;
        }
        let value = permanent::row(reader, route)?;
        let PermanentConfig::Route(spec) = value.spec.workload else {
            return Err(StoreError::Corrupt.into());
        };
        if value.generation != claim.route_generation
            || value.state != PermanentState::Desired
            || spec.audience != RouteAudience::Public
            || spec.listener != (RouteListener::Tcp { port: claim.port })
        {
            continue;
        }
        let Some(network) = committed_project_network(reader, project)? else {
            continue;
        };
        let Some(slice) = network
            .slices()
            .find(|slice| slice.node == node && slice.generation == attachment.slice_generation)
        else {
            continue;
        };
        if network.address(node, attachment.assignment_id) != Some(attachment.address) {
            continue;
        }
        if !slice.routed {
            preparations.push(IngressPreparation {
                listener: IngressRetirement {
                    route,
                    generation: claim.generation,
                },
                assignment_id: attachment.assignment_id,
                source: attachment.address,
                source_slice_generation: attachment.slice_generation,
            });
            if attachment
                .grant_deadline
                .is_none_or(|old| old < grant_deadline)
            {
                attachment.grant_deadline = Some(grant_deadline);
                save_claim(&mut plan, claim);
            }
            continue;
        }
        let backends = backends(grants, project, &spec.backend, &network, clock)?;
        let key = RecordKey::IngressObservation(route, node);
        if backends.is_empty() {
            plan.put(
                key,
                Record::IngressObservation {
                    observation: IngressObservation {
                        listener: IngressRetirement {
                            route,
                            generation: claim.generation,
                        },
                        state: IngressRuntimeState::NoReadyReplica,
                    },
                    until: clock.saturating_add(INGRESS_OBSERVATION_SECONDS),
                },
            );
        } else if matches!(reader.get(&key)?, Some(Record::IngressObservation { observation, .. })
            if observation.state == IngressRuntimeState::NoReadyReplica)
            && !plan.writes.iter().any(|(written, _)| *written == key)
        {
            plan.put(key, Record::Pruned);
        }
        let publication = IngressPublication {
            route,
            generation: claim.generation,
            port: claim.port,
            addresses: attachment.addresses.clone(),
            assignment_id: attachment.assignment_id,
            source: attachment.address,
            source_slice_generation: attachment.slice_generation,
            project_connections: 0,
            backends,
        };
        candidates.push((project, claim, publication));
    }
    candidates.sort_unstable_by_key(|(_, claim, _)| claim.generation);
    let mut listeners_remaining = usize::from(limits.node_listeners);
    candidates.retain(|(_, _, publication)| {
        if publication.addresses.len() > listeners_remaining {
            return false;
        }
        listeners_remaining -= publication.addresses.len();
        true
    });
    let hostname_challenges = hostname::challenge::project(
        reader,
        &mut plan,
        &host,
        clock,
        grant_deadline,
        revision,
        challenge_ack,
    )?;
    let hostname_http = hostname::http::project(
        reader,
        &mut plan,
        &host,
        clock,
        grant_deadline,
        &mut withdrawals,
    )?;
    let https = hostname::https::project(reader, &mut plan, &host, clock)?;
    let shares = budget::shares(
        reader,
        node,
        candidates
            .iter()
            .map(|(project, _, _)| *project)
            .chain(https.iter().map(|(project, _)| *project)),
        limits.project_connections,
        clock,
        grant_deadline,
        &mut plan,
    )?;
    let mut hostname_https = Vec::new();
    for (project, mut grant) in https {
        let Some(&share) = shares.get(&project).filter(|share| **share > 0) else {
            continue;
        };
        hostname::https::authorize(
            reader,
            &mut plan,
            grant.listener.route,
            node,
            clock,
            grant_deadline,
        )?;
        grant.project_connections = share;
        hostname_https.push(grant);
    }
    for (project, mut claim, mut publication) in candidates {
        let Some(&share) = shares.get(&project) else {
            continue;
        };
        publication.project_connections = share;
        let attachment = claim
            .attachments
            .iter_mut()
            .find(|row| row.node == node && !row.withdrawn)
            .ok_or(StoreError::Corrupt)?;
        if !publication.backends.is_empty()
            && attachment
                .grant_deadline
                .is_some_and(|deadline| deadline >= report_until)
        {
            if let Some(state) = reported
                .as_mut()
                .and_then(|states| states.remove(&claim.generation))
            {
                accepted.insert(claim.generation, state);
            }
        }
        publications.push(publication);
        if attachment
            .grant_deadline
            .is_none_or(|old_deadline| old_deadline < grant_deadline)
        {
            attachment.grant_deadline = Some(grant_deadline);
            save_claim(&mut plan, claim);
        }
    }
    if reported.is_some() {
        save_complete_report(&mut plan, reader, node, report_until, accepted)?;
    }
    publications.sort_unstable_by_key(|publication| publication.route);
    withdrawals.sort_unstable_by_key(|retirement| retirement.route);
    plan.put(key, Record::ExecutionRevision(revision));
    plan.outcome = Applied::IngressProjection(Box::new(IngressProjection {
        version: INGRESS_PROJECTION_VERSION,
        node,
        revision,
        clock,
        grant_deadline,
        limits,
        publications,
        preparations,
        withdrawals,
        hostname_challenges,
        hostname_http,
        hostname_https,
    }));
    Ok(plan)
}

pub(super) fn revision(reader: &impl Reader, key: &RecordKey) -> StorageResult<Version> {
    match reader.get(key)? {
        Some(Record::ExecutionRevision(value)) => Ok(value),
        None => Ok(0),
        _ => Err(StoreError::Corrupt),
    }
}

/// The exact ready backends of a route: every ready replica of the route's
/// service, as composition supplies it, that holds an address in `network`
/// and runs on a host with a routed slice. A service that does not declare
/// the route's port has none.
fn backends(
    grants: &impl EndpointGrants,
    project: ProjectScope,
    backend: &RouteBackend,
    network: &ProjectNetwork,
    clock: Timestamp,
) -> Decision<Vec<IngressBackend>> {
    let RouteBackend::Service { service_id, port } = backend else {
        return Ok(Vec::new());
    };
    let Some(port) = grants.declared_port(project, *service_id, port)? else {
        return Ok(Vec::new());
    };
    let mut backends = Vec::new();
    for candidate in grants.ready(project, *service_id, clock)? {
        let node = candidate.node;
        let Some(address) = network.address(node, candidate.assignment) else {
            continue;
        };
        let Some(slice) = network
            .slices()
            .find(|slice| slice.node == node && slice.routed)
        else {
            continue;
        };
        backends.push(IngressBackend {
            permit: candidate.permit,
            node,
            slice_generation: slice.generation,
            slice_base: slice.base,
            address,
            port,
            valid_until: candidate.valid_until,
        });
    }
    Ok(backends)
}

fn complete_states(
    groups: &BTreeMap<IngressRuntimeState, Vec<Version>>,
) -> Decision<BTreeMap<Version, IngressRuntimeState>> {
    let mut states = BTreeMap::new();
    for (&state, generations) in groups {
        if state == IngressRuntimeState::NoReadyReplica {
            return Err(ErrorCode::InvalidRequest.into());
        }
        for &generation in generations {
            if states.insert(generation, state).is_some()
                || states.len() > usize::from(MAX_INGRESS_LISTENERS_PER_NODE)
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
        }
    }
    Ok(states)
}

fn save_complete_report(
    plan: &mut Plan,
    reader: &impl Reader,
    node: NodeActor,
    until: Timestamp,
    states: BTreeMap<Version, IngressRuntimeState>,
) -> StorageResult<()> {
    let states: Vec<_> = states.into_iter().collect();
    let key = RecordKey::IngressReportedStates(node);
    if !matches!(reader.get(&key)?, Some(Record::IngressReportedStates(old)) if old == states) {
        plan.put(key, Record::IngressReportedStates(states));
    }
    let key = RecordKey::IngressReportUntil(node);
    if revision(reader, &key)? < until {
        plan.put(key, Record::ExecutionRevision(until));
    }
    Ok(())
}

fn report_observations(
    plan: &mut Plan,
    reader: &impl Reader,
    node: NodeActor,
    clock: Timestamp,
    observations: &[IngressObservation],
) -> Decision<()> {
    for &observation in observations {
        if observation.state == IngressRuntimeState::NoReadyReplica {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let IngressRetirement { route, generation } = observation.listener;
        let Some(claim) = claim(reader, route)? else {
            continue;
        };
        if claim.generation != generation || claim.withdrawal_reason.is_some() {
            continue;
        }
        let Some(deadline) = claim
            .attachments
            .iter()
            .find(|row| row.node == node && !row.withdrawn)
            .and_then(|row| row.grant_deadline)
        else {
            continue;
        };
        let until = deadline.min(clock.saturating_add(INGRESS_OBSERVATION_SECONDS));
        if until > clock {
            plan.put(
                RecordKey::IngressObservation(route, node),
                Record::IngressObservation { observation, until },
            );
        }
    }
    Ok(())
}

pub(super) fn observed_reason(
    reader: &impl Reader,
    claim: &IngressClaim,
) -> Decision<Option<IngressReason>> {
    let now = maintenance::clock(reader)?.at;
    let mut available = false;
    let mut no_ready = false;
    for attachment in claim
        .attachments
        .iter()
        .filter(|row| !row.withdrawn && !row.withdrawal_requested)
    {
        if matches!(reader.get(&RecordKey::IngressFence(attachment.node))?,
            Some(Record::ExecutionRevision(through)) if through >= claim.generation)
        {
            continue;
        }
        let legacy =
            match reader.get(&RecordKey::IngressObservation(claim.route, attachment.node))? {
                Some(Record::IngressObservation { observation, until })
                    if until > now && observation.listener.generation == claim.generation =>
                {
                    Some(observation.state)
                }
                _ => None,
            };
        let state = if legacy == Some(IngressRuntimeState::NoReadyReplica) {
            legacy
        } else if revision(reader, &RecordKey::IngressReportUntil(attachment.node))? > now {
            match reader.get(&RecordKey::IngressReportedStates(attachment.node))? {
                Some(Record::IngressReportedStates(states)) => states
                    .binary_search_by_key(&claim.generation, |&(generation, _)| generation)
                    .ok()
                    .map(|index| states[index].1),
                _ => return Err(StoreError::Corrupt.into()),
            }
        } else {
            legacy
        };
        let Some(state) = state else {
            continue;
        };
        match state {
            IngressRuntimeState::Listening => available = true,
            IngressRuntimeState::NoReadyReplica => no_ready = true,
            IngressRuntimeState::ListenerAddressInUse => {
                return Ok(Some(IngressReason::ListenerAddressInUse))
            }
            IngressRuntimeState::DescriptorLimitInsufficient => {
                return Ok(Some(IngressReason::DescriptorLimitInsufficient))
            }
            IngressRuntimeState::ProjectConnectionShareExhausted => {
                return Ok(Some(IngressReason::ProjectConnectionShareExhausted))
            }
            IngressRuntimeState::NodeConnectionLimitExhausted => {
                return Ok(Some(IngressReason::NodeConnectionLimitExhausted))
            }
        }
    }
    Ok(available
        .then_some(IngressReason::Serving)
        .or_else(|| no_ready.then_some(IngressReason::NoReadyReplica)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryTransaction;

    #[test]
    fn complete_ingress_status_stays_serving_at_the_maximum_node_limit() {
        let limits = IngressLimits {
            node_listeners: MAX_INGRESS_LISTENERS_PER_NODE,
            node_refreshes_per_five_seconds: MIN_INGRESS_REFRESHES_PER_FIVE_SECONDS,
            ..IngressLimits::default()
        };
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        let claims: Vec<_> = (1..=limits.node_listeners)
            .map(|index| {
                let project = ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(
                        u128::from(index.div_ceil(MAX_INGRESS_ROUTES_PER_PROJECT)) + 2,
                    ),
                };
                IngressClaim {
                    route: obj(
                        Collection::Permanent {
                            project,
                            resource_kind: PermanentKind::Route,
                        },
                        Uuid::from_u128(u128::from(index)),
                    ),
                    route_generation: 1,
                    generation: u64::from(index),
                    port: 9000 + index,
                    withdrawal_reason: None,
                    attachments: vec![IngressAttachment {
                        node,
                        addresses: vec!["192.0.2.1".parse().unwrap()],
                        assignment_id: Uuid::from_u128(u128::from(index)),
                        address: "10.128.0.2".parse().unwrap(),
                        slice_generation: 1,
                        grant_deadline: Some(50),
                        withdrawal_requested: false,
                        withdrawn: false,
                    }],
                }
            })
            .collect();
        let states = complete_states(&BTreeMap::from([(
            IngressRuntimeState::Listening,
            claims.iter().map(|claim| claim.generation).collect(),
        )]))
        .unwrap_or_else(|_| panic!("full report should fit"));
        assert!(matches!(
            complete_states(&BTreeMap::from([(
                IngressRuntimeState::Listening,
                (1..=u64::from(limits.node_listeners) + 1).collect(),
            )])),
            Err(Failure::Rejected(ErrorCode::InvalidRequest))
        ));
        let mut tx = MemoryTransaction::default();
        let tick = |tx: &mut MemoryTransaction, at| {
            tx.put(
                RecordKey::Maintenance,
                Record::Maintenance(Maintenance {
                    at,
                    ..Maintenance::default()
                }),
            )
            .unwrap();
        };
        let assert_serving = |tx: &MemoryTransaction| {
            for claim in &claims {
                let reason = observed_reason(tx, claim)
                    .unwrap_or_else(|_| panic!("expected readable status"))
                    .unwrap_or(IngressReason::ListenerPending);
                assert_eq!(status_with(claim, reason).state, IngressState::Serving);
            }
        };
        // Include acknowledgement and preparation time at the slowest allowed
        // rate. Check every intervening committed clock tick before the next write.
        let interval = limits.refresh_interval_millis() + INGRESS_ACK_BUDGET_MILLIS + 500;
        let mut next_tick = 0;
        for cycle in 0..=20 {
            let at = (cycle * interval).div_ceil(1_000);
            while next_tick <= at {
                tick(&mut tx, next_tick);
                if cycle > 0 {
                    assert_serving(&tx);
                }
                next_tick += 1;
            }
            let mut plan = Plan::new(Applied::Empty);
            save_complete_report(
                &mut plan,
                &tx,
                node,
                at + INGRESS_OBSERVATION_SECONDS,
                states.clone(),
            )
            .unwrap();
            assert_eq!(plan.writes.len(), if cycle == 0 { 2 } else { 1 });
            if cycle == 0 {
                let record = &plan.writes[0].1;
                let round_trip: Record =
                    serde_json::from_slice(&serde_json::to_vec(record).unwrap()).unwrap();
                assert_eq!(&round_trip, record);
            }
            for (key, value) in plan.writes {
                tx.put(key, value).unwrap();
            }
            assert_serving(&tx);
        }
        let last = (20 * interval).div_ceil(1_000);
        tick(&mut tx, last + INGRESS_OBSERVATION_SECONDS);
        assert!(observed_reason(&tx, &claims[0])
            .unwrap_or_else(|_| panic!("expected readable status"))
            .is_none());
    }

    mod endpoint_grants {
        use super::*;
        use crate::apply::network::ports::FakeEndpoints;
        use crate::network::testing::{candidate, NetworkBuilder};
        use crate::network::EndpointCandidate;

        const FIRST: NodeActor = NodeActor {
            node_id: Uuid::from_u128(0x10),
            incarnation: 1,
        };
        const SECOND: NodeActor = NodeActor {
            node_id: Uuid::from_u128(0x11),
            incarnation: 1,
        };
        const UNROUTED: NodeActor = NodeActor {
            node_id: Uuid::from_u128(0x12),
            incarnation: 1,
        };
        const SERVICE: Uuid = Uuid::from_u128(0x30);

        fn project() -> ProjectScope {
            ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from_u128(2),
            }
        }

        fn assignment(replica: u16) -> Uuid {
            Uuid::from_u128(0x100 + u128::from(replica))
        }

        fn network() -> ProjectNetwork {
            NetworkBuilder::new(0)
                .slice(0, FIRST, 1)
                .member(FIRST, assignment(0), 2)
                .member(FIRST, assignment(2), 3)
                .slice(1, SECOND, 2)
                .member(SECOND, assignment(1), 2)
                .slice(2, UNROUTED, 3)
                .member(UNROUTED, assignment(3), 2)
                .unrouted(UNROUTED)
                .build()
        }

        fn ready(node: NodeActor, replica: u16) -> EndpointCandidate {
            candidate(node, assignment(replica), SERVICE, replica)
        }

        fn project_backends(fake: &FakeEndpoints) -> Vec<(u16, Version)> {
            let route = RouteBackend::Service {
                service_id: SERVICE,
                port: "http".into(),
            };
            let Ok(backends) = backends(fake, project(), &route, &network(), 50) else {
                panic!("expected backends");
            };
            backends
                .iter()
                .map(|backend| (backend.port, backend.permit))
                .collect()
        }

        #[test]
        fn only_ready_replicas_on_routed_slices_become_backends() {
            let fake = FakeEndpoints {
                port: Some(8080),
                // Replica 2 is not ready; replica 3 runs on an unrouted slice.
                ready: vec![ready(FIRST, 0), ready(SECOND, 1), ready(UNROUTED, 3)],
            };
            let route = RouteBackend::Service {
                service_id: SERVICE,
                port: "http".into(),
            };
            let Ok(found) = backends(&fake, project(), &route, &network(), 50) else {
                panic!("expected backends");
            };
            let network = network();
            assert_eq!(
                found,
                [
                    IngressBackend {
                        permit: 10,
                        node: FIRST,
                        slice_generation: 1,
                        slice_base: network.slices().next().unwrap().base,
                        address: network.address(FIRST, assignment(0)).unwrap(),
                        port: 8080,
                        valid_until: 100,
                    },
                    IngressBackend {
                        permit: 11,
                        node: SECOND,
                        slice_generation: 2,
                        slice_base: network.slices().nth(1).unwrap().base,
                        address: network.address(SECOND, assignment(1)).unwrap(),
                        port: 8080,
                        valid_until: 101,
                    },
                ]
            );
            // A service without the route's port has no backends at all.
            let undeclared = FakeEndpoints { port: None, ..fake };
            assert!(project_backends(&undeclared).is_empty());
        }

        #[test]
        fn a_withdrawn_replica_disappears_from_the_next_projection() {
            let mut fake = FakeEndpoints {
                port: Some(8080),
                ready: vec![ready(FIRST, 0), ready(SECOND, 1)],
            };
            assert_eq!(project_backends(&fake), [(8080, 10), (8080, 11)]);
            fake.ready.retain(|candidate| candidate.replica != 1);
            assert_eq!(project_backends(&fake), [(8080, 10)]);
        }

        #[test]
        fn a_replaced_permit_appears_only_once_ready() {
            let old = ready(FIRST, 0);
            let mut fake = FakeEndpoints {
                port: Some(8080),
                ready: vec![old],
            };
            assert_eq!(project_backends(&fake), [(8080, 10)]);
            // The replacement permit is issued but not yet ready: the old one
            // stays until Container withdraws it, the new one is absent.
            let replaced = EndpointCandidate { permit: 20, ..old };
            assert_eq!(project_backends(&fake), [(8080, 10)]);
            fake.ready = Vec::new();
            assert!(project_backends(&fake).is_empty());
            fake.ready = vec![replaced];
            assert_eq!(project_backends(&fake), [(8080, 20)]);
        }
    }
}
