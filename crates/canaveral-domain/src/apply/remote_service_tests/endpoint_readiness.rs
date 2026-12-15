//! Characterisation of how committed service readiness reaches the three
//! places that publish a service: the project's DNS endpoint snapshot, the
//! ingress node's backend list and the route's status. Each case changes one
//! committed fact (a probe, the clock, a fence, a permit) and pins what all
//! three show afterwards, so moving the projection can prove it changes
//! nothing.

use super::*;

const ROUTE_PORT: u16 = 9000;
const SERVICE_PORT: u16 = 8080;

/// A two-replica service ready on HOST and SECOND, with a public route
/// published on HOST only. HOST's replica is the discovery consumer.
struct Published {
    tx: MemoryTransaction,
    service: Object,
    route: Object,
    owner: Actor,
    /// The executions, by replica.
    works: [PermanentWork; 2],
    /// The claim generation of the route's publication.
    generation: Version,
    seq: u64,
}

/// What each publisher shows for the service.
#[derive(Debug, Eq, PartialEq)]
struct Seen {
    /// The DNS endpoint snapshot HOST's replica reads: replica, permit and
    /// validity of every endpoint, or the refusal.
    dns: Result<Vec<(u16, Version, Timestamp)>, ErrorCode>,
    /// The route's backends in HOST's ingress projection: permit and
    /// validity.
    backends: Vec<(Version, Timestamp)>,
    /// Whether HOST's projection withdraws the route's listener.
    withdrawn: bool,
    /// The route status its owner reads.
    status: (IngressState, IngressReason),
}

fn at_committed_clock(tx: &mut MemoryTransaction, mut command: CommandV2) -> Applied {
    command.at = maintenance::clock(tx).unwrap().at;
    run(tx, command)
}

fn report(
    tx: &mut MemoryTransaction,
    work: PermanentWork,
    sequence: Version,
    result: RemoteResult,
) {
    let enrolment_key = fixture_node(tx, work.node())
        .cluster
        .identity
        .enrolment_public_key
        .unwrap();
    let applied = remote(
        tx,
        CONTROL,
        RemotePlacement::Report {
            enrolment_key,
            progress: RemoteProgress {
                work,
                sequence,
                result,
            },
        },
    );
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
}

fn probe(passed: bool, sequence: Version) -> RemoteResult {
    RemoteResult::Probe {
        sample: ServiceProbeReport {
            version: 1,
            container: 0,
            sequence,
            passed,
        },
    }
}

/// Reports a new execution accepted, started and passing its probe.
fn start(tx: &mut MemoryTransaction, work: PermanentWork) {
    report(tx, work, 1, RemoteResult::Accepted);
    report(tx, work, 2, RemoteResult::Started);
    report(tx, work, 3, probe(true, 1));
}

fn published() -> Published {
    let (mut tx, service, owner) = status_fixture(&[HOST, SECOND], 2);
    let project = service.collection.project().unwrap();
    // Container 0 serves one port and its readiness depends on a probe.
    let mut resource = permanent::row(&tx, service).ok().unwrap();
    let PermanentConfig::Service(spec) = &mut resource.spec.workload else {
        panic!("service fixture")
    };
    spec.containers[0].ports = vec![ServicePort {
        name: "http".into(),
        port: SERVICE_PORT,
    }];
    spec.containers[0].health_check = Some(HealthCheck {
        port: "http".into(),
        interval_seconds: 1,
        timeout_seconds: 1,
        success_threshold: 1,
        failure_threshold: 1,
    });
    for index in [
        service,
        obj(
            Collection::PermanentLive {
                project,
                resource_kind: PermanentKind::Service,
            },
            service.id,
        ),
    ] {
        put_resource(
            &mut tx,
            Subject::Object(index),
            Resource::Permanent(Box::new(resource.clone())),
        );
    }
    let mut works = Vec::new();
    for replica in 0..2 {
        let node = place_replica(&mut tx, service, replica);
        let work = dispatch(&tx, node, None).0.unwrap().work;
        start(&mut tx, work);
        let slice = committed_project_network(&tx, project)
            .unwrap()
            .unwrap()
            .slices()
            .find(|slice| slice.node == node)
            .unwrap();
        assert_eq!(
            remote(
                &mut tx,
                CONTROL,
                RemotePlacement::ActivateNetwork {
                    project,
                    node,
                    generation: slice.generation,
                    range_base: "10.161.0.0".parse().unwrap(),
                    range_prefix: 24,
                }
            ),
            Applied::Empty
        );
        works.push(work);
    }
    let works: [PermanentWork; 2] = works.try_into().unwrap();
    assert_eq!(works.map(|work| work.node()), [HOST, SECOND]);

    let mut ingress = fixture_node(&tx, HOST);
    ingress.cluster.roles.host.insert(HostRole::Ingress);
    put_node(&mut tx, ingress);
    let address = "192.0.2.11".parse().unwrap();
    tx.put(
        RecordKey::IngressAddresses(HOST),
        Record::IngressAddresses(vec![address]),
    )
    .unwrap();
    tx.put(
        RecordKey::IngressDelegation(project),
        Record::IngressDelegation(vec![IngressPortRange {
            first: ROUTE_PORT,
            last: ROUTE_PORT,
        }]),
    )
    .unwrap();
    let route = object(project, PermanentKind::Route, 10_700);
    resource_reply(at_committed_clock(
        &mut tx,
        command(
            owner,
            10_701,
            None,
            create(
                route,
                PermanentSpec {
                    schema_version: 1,
                    name: "public".into(),
                    workload: PermanentConfig::Route(RouteSpec {
                        listener: RouteListener::Tcp { port: ROUTE_PORT },
                        backend: RouteBackend::Service {
                            service_id: service.id,
                            port: "http".into(),
                        },
                        audience: RouteAudience::Public,
                    }),
                },
                PermanentManager::Direct,
            ),
        ),
    ));
    let members = Collection::ProjectMembers { project };
    let View::Page(page) = read_as(
        &tx,
        owner,
        QueryKind::List {
            collection: members,
            after: None,
            limit: 1,
        },
    )
    .unwrap() else {
        panic!("expected project membership");
    };
    let Resource::ProjectMember(member) = &page.items[0] else {
        panic!("expected project owner");
    };
    assert_eq!(
        at_committed_clock(
            &mut tx,
            command(
                owner,
                10_702,
                None,
                Mutation::SetIngressPermission {
                    member: obj(members, member.id),
                    allowed: true,
                }
            )
        ),
        Applied::Empty
    );
    let mut published = Published {
        tx,
        service,
        route,
        owner,
        works,
        generation: 0,
        seq: 10_710,
    };
    // The ingress node reports its platform with its first projection.
    assert!(published.projection().publications.is_empty());
    let applied = at_committed_clock(
        &mut published.tx,
        command(
            owner,
            10_703,
            None,
            Mutation::PublishIngress {
                route,
                route_generation: 1,
                binds: vec![IngressBind {
                    node_id: HOST.node_id,
                    addresses: vec![address],
                }],
            },
        ),
    );
    let Applied::IngressStatus(status) = applied else {
        panic!("route not published: {applied:?}");
    };
    published.generation = status.claim_generation.unwrap();
    published
}

impl Published {
    /// An independent copy of this state.
    fn fork(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            ..*self
        }
    }

    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn permits(&self) -> [Version; 2] {
        self.works.map(|work| work.permit.id)
    }

    fn now(&self) -> Timestamp {
        maintenance::clock(&self.tx).unwrap().at
    }

    /// Fences `node` at the committed clock.
    fn fence(&mut self, node: NodeActor) {
        let expected_revision =
            mutation::cluster_view::ledger(&OwnerView::reader(&self.tx), node.node_id)
                .unwrap()
                .revision;
        let seq = self.next();
        let applied = at_committed_clock(
            &mut self.tx,
            command(
                Actor::Node(CONTROL),
                seq,
                None,
                Mutation::SetPlacementHold {
                    node,
                    expected_revision,
                    hold: PlacementHold {
                        fenced: true,
                        draining: false,
                    },
                },
            ),
        );
        assert!(matches!(applied, Applied::Recorded { .. }), "{applied:?}");
    }

    /// Advances the committed clock by `seconds`, one tick at a time.
    fn tick(&mut self, seconds: u64) {
        for _ in 0..seconds {
            let expected_at = self.now();
            let outcome = apply(
                &mut self.tx,
                Command::V2(CommandV2 {
                    actor: Actor::Internal,
                    at: 0,
                    operation: None,
                    if_match: None,
                    mutation: Mutation::AdvanceClock {
                        expected_at,
                        elapsed_seconds: 1,
                    },
                }),
            )
            .unwrap();
            assert_eq!(outcome, Outcome::V1(Applied::Empty));
        }
    }

    fn projection(&mut self) -> IngressProjection {
        let identity_revision = fixture_node(&self.tx, HOST).cluster.identity.revision;
        let seq = self.next();
        let applied = at_committed_clock(
            &mut self.tx,
            command(
                Actor::Node(HOST),
                seq,
                None,
                Mutation::IssueIngressProjection {
                    node: HOST,
                    identity_revision,
                    observations: IngressObservations::default(),
                    challenge_ack: None,
                },
            ),
        );
        let Applied::IngressProjection(projection) = applied else {
            panic!("expected projection: {applied:?}");
        };
        *projection
    }

    fn seen(&mut self) -> Seen {
        let consumer = self.works[0];
        let dns = read_as(
            &self.tx,
            Actor::Node(HOST),
            QueryKind::ProjectEndpoints { consumer },
        )
        .map(|view| {
            let View::ProjectEndpoints(snapshot) = view else {
                panic!("expected project endpoints");
            };
            snapshot
                .endpoints
                .iter()
                .inspect(|row| assert_eq!(row.service_id, self.service.id))
                .map(|row| (row.replica, row.permit, row.valid_until))
                .collect()
        });
        let projection = self.projection();
        let backends = projection
            .publications
            .iter()
            .filter(|publication| publication.route == self.route)
            .flat_map(|publication| {
                assert_eq!(publication.generation, self.generation);
                publication
                    .backends
                    .iter()
                    .inspect(|backend| assert_eq!(backend.port, SERVICE_PORT))
                    .map(|backend| (backend.permit, backend.valid_until))
            })
            .collect();
        let withdrawn = projection
            .withdrawals
            .iter()
            .any(|row| row.route == self.route);
        let View::IngressStatus(status) = read_as(
            &self.tx,
            self.owner,
            QueryKind::Ingress(IngressQuery::Publication { route: self.route }),
        )
        .unwrap() else {
            panic!("expected route status");
        };
        Seen {
            dns,
            backends,
            withdrawn,
            status: (status.state, status.reason),
        }
    }
}

/// Every endpoint shows the same validity in DNS and ingress: the readiness
/// deadline of its latest committed observation.
fn deadline(published: &Published) -> Timestamp {
    deadline_of(&mut published.fork(), 0)
}

fn serving(permits: &[(u16, Version)], until: Timestamp) -> Seen {
    Seen {
        dns: Ok(permits
            .iter()
            .map(|&(replica, permit)| (replica, permit, until))
            .collect()),
        backends: permits.iter().map(|&(_, permit)| (permit, until)).collect(),
        withdrawn: false,
        status: (IngressState::Pending, IngressReason::ListenerPending),
    }
}

#[test]
fn ready_replicas_reach_dns_ingress_and_route_status() {
    let mut published = published();
    let [first, second] = published.permits();
    let until = deadline(&published);
    let seen = published.seen();
    assert_eq!(seen, serving(&[(0, first), (1, second)], until));
    // Replaying the same committed state projects the same backends.
    assert_eq!(published.seen(), seen);
    // Readiness lasts the observation lifetime, plus the issuer's clock
    // allowance, from its committed report.
    assert_eq!(
        Some(until),
        issuer_deadline(published.now(), SERVICE_OBSERVATION_STALE_SECONDS)
    );
}

#[test]
fn first_empty_report_keeps_listeners_pending() {
    let mut published = published();
    // The first snapshot of an ingress node carries an empty complete report.
    let first = published.seen();
    assert_eq!(
        first.status,
        (IngressState::Pending, IngressReason::ListenerPending)
    );
    assert!(published
        .tx
        .get(&RecordKey::IngressReportedStates(HOST))
        .unwrap()
        .is_some());
    assert!(published
        .tx
        .get(&RecordKey::IngressReportUntil(HOST))
        .unwrap()
        .is_some());
    // Repeating the empty report changes nothing a route can see.
    assert_eq!(published.seen().status, first.status);
}

#[test]
fn an_unready_replica_leaves_dns_and_ingress_together() {
    let mut published = published();
    let [first, _] = published.permits();
    let until = deadline(&published);
    let [_, work] = published.works;
    report(&mut published.tx, work, 4, probe(false, 2));
    assert_eq!(published.seen(), serving(&[(0, first)], until));

    let [work, _] = published.works;
    report(&mut published.tx, work, 4, probe(false, 2));
    let none = published.seen();
    assert_eq!(none.dns, Ok(Vec::new()));
    assert!(none.backends.is_empty());
    assert!(!none.withdrawn);
    assert_eq!(
        none.status,
        (IngressState::Pending, IngressReason::NoReadyReplica)
    );

    // A passing probe in the same committed second is refused; one a tick
    // later brings the replica back with a deadline from that tick.
    assert_eq!(
        remote(
            &mut published.tx,
            CONTROL,
            RemotePlacement::Report {
                enrolment_key: HOST_KEY.into(),
                progress: RemoteProgress {
                    work,
                    sequence: 5,
                    result: probe(true, 3),
                },
            },
        ),
        Applied::Rejected(ErrorCode::PermanentReportStale)
    );
    published.tick(1);
    report(&mut published.tx, work, 5, probe(true, 3));
    let until = issuer_deadline(published.now(), SERVICE_OBSERVATION_STALE_SECONDS).unwrap();
    let back = published.seen();
    assert_eq!(back.dns, Ok(vec![(0, first, until)]));
    assert_eq!(back.backends, [(first, until)]);
    assert_eq!(
        back.status,
        (IngressState::Pending, IngressReason::ListenerPending)
    );
}

#[test]
fn a_stale_observation_withdraws_readiness_at_its_deadline() {
    let mut published = published();
    let [first, second] = published.permits();
    let until = deadline(&published);
    let lifetime = until - published.now();
    published.tick(lifetime - 1);
    assert_eq!(published.seen(), serving(&[(0, first), (1, second)], until));
    published.tick(1);
    assert_eq!(published.now(), until);
    let stale = published.seen();
    assert_eq!(stale.dns, Ok(Vec::new()));
    assert!(stale.backends.is_empty());
    assert!(!stale.withdrawn);
    assert_eq!(
        stale.status,
        (IngressState::Pending, IngressReason::NoReadyReplica)
    );

    // A probe cannot revive a lapsed observation. A running sample and then
    // a passing probe from one replica restore only that replica.
    let [_, work] = published.works;
    assert_eq!(
        remote(
            &mut published.tx,
            CONTROL,
            RemotePlacement::Report {
                enrolment_key: HOST_KEY.into(),
                progress: RemoteProgress {
                    work,
                    sequence: 4,
                    result: probe(true, 2),
                },
            },
        ),
        Applied::Rejected(ErrorCode::PermanentReportStale)
    );
    report(&mut published.tx, work, 4, RemoteResult::Started);
    assert_eq!(published.seen(), stale);
    report(&mut published.tx, work, 5, probe(true, 2));
    let until = issuer_deadline(published.now(), SERVICE_OBSERVATION_STALE_SECONDS).unwrap();
    assert_eq!(published.seen(), serving(&[(1, second)], until));
}

/// The validity DNS shows for `replica`.
fn deadline_of(published: &mut Published, replica: u16) -> Timestamp {
    let Ok(rows) = published.seen().dns else {
        panic!("no endpoints");
    };
    rows.iter()
        .find(|row| row.0 == replica)
        .map(|row| row.2)
        .unwrap()
}

#[test]
fn a_fenced_node_leaves_dns_and_ingress() {
    let base = published();
    let [first, _] = base.permits();
    let until = deadline(&base);

    // The remote replica's node is fenced: its endpoint goes, the consumer
    // and the ingress node keep the local one.
    let mut remote_fenced = base.fork();
    remote_fenced.fence(SECOND);
    assert_eq!(remote_fenced.seen(), serving(&[(0, first)], until));

    // The consumer's and ingress node's own node is fenced: discovery
    // refuses it and its projection withdraws the route.
    let mut local_fenced = base.fork();
    local_fenced.fence(HOST);
    let seen = local_fenced.seen();
    assert_eq!(seen.dns, Err(ErrorCode::NotFound));
    assert!(seen.backends.is_empty());
    assert!(seen.withdrawn);
    assert_eq!(
        seen.status,
        (IngressState::Pending, IngressReason::NodeUnavailable)
    );
}

#[test]
fn a_replaced_permit_is_published_only_once_it_is_ready() {
    let mut published = published();
    let [first, second] = published.permits();
    let until = deadline(&published);
    let [_, old] = published.works;
    // The host loses track of the execution, then proves it absent.
    report(&mut published.tx, old, 4, RemoteResult::Unknown);
    assert_eq!(published.seen(), serving(&[(0, first)], until));
    report(&mut published.tx, old, 5, RemoteResult::Absent);
    let offer = RemotePlacement::Offer {
        object: published.service,
        replica: 1,
        generation: old.generation(),
        node: SECOND,
    };
    let _ = remote(&mut published.tx, CONTROL, offer.clone());
    assert!(matches!(
        remote(&mut published.tx, CONTROL, offer),
        Applied::PermanentPermit(_)
    ));
    let new = dispatch(&published.tx, SECOND, None).0.unwrap().work;
    assert_ne!(new.permit.id, second);
    assert_eq!(new.replica, 1);
    // Offered, then started: still absent until its probe passes.
    assert_eq!(published.seen(), serving(&[(0, first)], until));
    report(&mut published.tx, new, 1, RemoteResult::Accepted);
    report(&mut published.tx, new, 2, RemoteResult::Started);
    assert_eq!(published.seen(), serving(&[(0, first)], until));
    report(&mut published.tx, new, 3, probe(true, 1));
    let fresh = deadline_of(&mut published, 1);
    let seen = published.seen();
    assert_eq!(
        seen.dns,
        Ok(vec![(0, first, until), (1, new.permit.id, fresh)])
    );
    assert_eq!(seen.backends, [(first, until), (new.permit.id, fresh)]);
    // Discovery through the replaced permit is refused.
    assert_eq!(
        read_as(
            &published.tx,
            Actor::Node(SECOND),
            QueryKind::ProjectEndpoints { consumer: old }
        ),
        Err(ErrorCode::NotFound)
    );
}

/// Container's ready-replica projection of `service` at the committed clock.
fn ready_set(tx: &MemoryTransaction, service: Object) -> Vec<container::readiness::ReadyReplica> {
    let value = permanent::row(tx, service).ok().unwrap();
    let now = maintenance::clock(tx).unwrap().at;
    container::readiness::ready_set(tx, service, &value, now)
        .ok()
        .unwrap()
}

#[test]
fn failed_readiness_leaves_the_ready_set_without_a_restart() {
    let mut published = published();
    let [first, second] = published.works;
    let service = published.service;
    let restarts = |tx: &MemoryTransaction| {
        [0, 1].map(|replica| {
            tx.get(&RecordKey::PermanentRestart(service, replica))
                .unwrap()
        })
    };
    let before = ready_set(&published.tx, service);
    assert_eq!(
        before.iter().map(|ready| ready.work).collect::<Vec<_>>(),
        [first, second]
    );
    let restarts_before = restarts(&published.tx);
    let clock = published.now();
    let revision = published.tx.change_bounds().unwrap().1;

    // One failed probe crosses the fixture's failure threshold of one. The
    // replica leaves the set at the revision that records the failure, with
    // no clock tick in between, and is not restarted (D37).
    report(&mut published.tx, second, 4, probe(false, 2));
    assert_eq!(published.now(), clock);
    assert!(published.tx.change_bounds().unwrap().1 > revision);
    assert_eq!(ready_set(&published.tx, service), before[..1]);
    assert_eq!(restarts(&published.tx), restarts_before);
    assert_eq!(
        container::readiness::ready(&published.tx, service, 1, clock).ok(),
        Some(None)
    );
    assert_eq!(
        container::readiness::ready(&published.tx, service, 0, clock).ok(),
        Some(Some(before[0]))
    );
}

#[test]
fn the_ready_set_is_in_replica_order_and_marks_an_ineligible_host() {
    let published = published();
    let set = ready_set(&published.tx, published.service);
    assert_eq!(
        set.iter()
            .map(|ready| (ready.replica, ready.work.node(), ready.host_eligible))
            .collect::<Vec<_>>(),
        [(0, HOST, true), (1, SECOND, true)]
    );

    // A draining host can no longer run its replica, so the replica leaves
    // the set altogether.
    let mut draining = published.fork();
    let mut second = fixture_node(&draining.tx, SECOND);
    second.cluster.placement.draining = true;
    put_node(&mut draining.tx, second);
    assert_eq!(ready_set(&draining.tx, draining.service), set[..1]);

    // A host that still runs a ready replica but may no longer take the
    // project's work keeps the replica, marked ineligible.
    let mut unenrolled = published.fork();
    let mut second = fixture_node(&unenrolled.tx, SECOND);
    second.cluster.identity.enrolment_public_key = None;
    put_node(&mut unenrolled.tx, second);
    let marked = ready_set(&unenrolled.tx, unenrolled.service);
    assert_eq!(marked[0], set[0]);
    assert_eq!(
        marked[1],
        container::readiness::ReadyReplica {
            host_eligible: false,
            ..set[1]
        }
    );
}

#[test]
fn the_ready_set_is_bounded_by_the_service_replica_limit() {
    let (mut tx, service, _) = status_fixture(&[HOST, SECOND], MAX_SERVICE_REPLICAS);
    // Room for every replica on the two hosts.
    for host in [HOST, SECOND] {
        let mut node = fixture_node(&tx, host);
        node.cluster.budgets.permanent.cpu_millicores = 1_000;
        put_node(&mut tx, node);
    }
    let mut works = Vec::new();
    for replica in 0..MAX_SERVICE_REPLICAS {
        let node = place_replica(&mut tx, service, replica);
        let mut after = None;
        let work = loop {
            let (found, next) = dispatch(&tx, node, after);
            let work = found.expect("dispatched work").work;
            if work.object == service && work.replica == replica {
                break work;
            }
            after = next;
        };
        report(&mut tx, work, 1, RemoteResult::Accepted);
        report(&mut tx, work, 2, RemoteResult::Started);
        works.push(work);
    }
    let set = ready_set(&tx, service);
    assert_eq!(set.len(), usize::from(MAX_SERVICE_REPLICAS));
    assert!(set
        .iter()
        .map(|ready| ready.replica)
        .eq(0..MAX_SERVICE_REPLICAS));
    assert_eq!(
        set.iter().map(|ready| ready.work).collect::<Vec<_>>(),
        works
    );
}
