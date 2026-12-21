use super::super::renewal_replication_tests::{
    connect_heartbeat, elected, four_vm_voters, four_vm_voters_with, renew_over_mtls,
    send_heartbeat, TestVoter, CLUSTER,
};
use super::*;
use crate::node_enrolment::{first_placement::VmClaim, member};
use canaveral_supervisor::{BootClock, Timing, TimingLimits};
use canaveral_vm::{
    testing::MemoryDriver, Architecture, Boot, BootDisk, Driver, Network, VmSpec, VmState,
};
use canaverald::{
    compute::protected::{ProtectedRefusal, ProtectedVmHost},
    control_renewal::{HostHeartbeats, HostRenewalTrust},
};

#[path = "vm_placement_tests/cooperative_move.rs"]
mod cooperative_move;
#[path = "vm_placement_tests/installed.rs"]
mod installed;
#[path = "vm_placement_tests/operator_drain.rs"]
mod operator_drain;

#[path = "vm_placement_tests/process_tests.rs"]
pub(in crate::node_enrolment) mod process;
#[path = "vm_placement_tests/running.rs"]
mod running;
#[path = "vm_placement_tests/turnover.rs"]
mod turnover;

#[tokio::test]
async fn control_commits_the_reserved_vm_run_before_launch_and_renews_it_over_mtls() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        subject,
        key,
        issued,
        checkpoint,
        transport: peers,
        ..
    } = RenewalFixture::start().await;
    let endpoint = listener.local_addr().unwrap();
    let lane = Arc::new(renewal::Lane::for_fixed_roster(&store).await.unwrap());
    let state = MemberState::placement_fixture(endpoint, authority.certificate, issued)
        .with_placement_checkpoint(checkpoint.clone());
    let object = host_vm(subject, 0);
    let View::PermanentExecution(view) = store
        .read(Query {
            actor: Actor::Node(subject.actor()),
            at: now(),
            kind: QueryKind::PermanentExecution { object, replica: 0 },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("no VM")
    };
    let work = PermanentWork {
        object,
        replica: 0,
        permit: view.permit.unwrap(),
    };
    let (stop, server) =
        serve_renewal_listener(listener, store.clone(), directory.path().to_owned(), lane);
    let client = VmClient {
        state,
        key,
        subject,
    };
    let (terminal, next, admission, retry) =
        supervise(&store, &client, &checkpoint, work, false).await;
    let generation = terminal.execution.execution_generation;
    assert!(matches!(
        client
            .exchange(placement::Request::AbandonVmStart {
                nonce: Uuid::new_v4(),
                work,
                heartbeat: Box::new(retry.heartbeat),
            })
            .await,
        Err(Failure::Api(ErrorCode::PermanentBusy))
    ));
    assert_eq!(
        admission_for_execution(&store, generation).await,
        Some(admission)
    );
    let report = terminal.report;
    assert_eq!(report.exits, 1);
    // Exercise the local node command and its durable retirement. The
    // two-host test below sends the report over the placement connection.
    let authority = store.leader_command_authority().await.unwrap();
    let roster = roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let command = renewal::prepare(next, &roster, admission, authority).unwrap();
    let receipt = store
        .lookup_renewal_confirmation(authority.term, &command)
        .await
        .unwrap();
    assert!(store
        .renewal_commit_evidence(receipt.applied)
        .await
        .unwrap()
        .is_some());
    let cutoff = store.renewal_cutoff().await.unwrap().unwrap();
    let submit = |report| {
        let id = Uuid::new_v4();
        Command::V2(CommandV2 {
            actor: Actor::Node(subject.actor()),
            at: now(),
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            if_match: None,
            mutation: Mutation::ReportPermanent { object, report },
        })
    };
    let mut stale = report.clone();
    stale.generation += 1;
    assert_eq!(
        settle(&store, submit(stale)).await,
        Applied::Rejected(ErrorCode::PermanentReportStale)
    );
    store.sign_renewal(&receipt, |_, _| ()).await.unwrap();
    let stop_command = submit(report.clone());
    let result = settle(&store, stop_command.clone()).await;
    assert!(matches!(result, Applied::Recorded { .. }), "{result:?}");
    assert_eq!(settle(&store, stop_command).await, result);
    assert_eq!(settle(&store, submit(report)).await, result);
    use canaveral_store::replication::RenewalError::ConfirmationUnavailable;
    assert_eq!(
        store
            .sign_renewal(&receipt, |_, _| panic!("retired VM reached signing"))
            .await,
        Err::<(), _>(ConfirmationUnavailable)
    );
    assert!(client.authorize(retry).await.is_err());
    let check_retired = async |db: &SqliteStore| {
        assert!(matches!(
            db.lookup_renewal_confirmation(authority.term, &command)
                .await,
            Err(ConfirmationUnavailable)
        ));
        assert_eq!(
            db.renewal_commit_evidence(receipt.applied).await.unwrap(),
            None
        );
        assert_eq!(db.renewal_cutoff().await.unwrap(), Some(cutoff));
        let view = db
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::LeaseAdmission {
                    execution_generation: generation,
                },
            })
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(view.value, View::LeaseAdmission(None)));
    };
    check_retired(&store).await;
    let marker = store.marker();
    stop.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();

    let mut options = ReplicationOptions::new(peers);
    options.gate = Arc::new(ControlRenewalGate::new(
        OrdinaryRenewal::FixedEpoch,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    ));
    options.membership_domain_effect = Some(Arc::new(ControlDomainEffect));
    let reopened =
        SqliteStore::open_replicated(directory.path().join("store.sqlite3"), marker, options)
            .await
            .unwrap();
    check_retired(&reopened).await;
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_lost_vm_start_grant_can_be_abandoned_after_supervisor_restart() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        subject,
        key,
        issued,
        checkpoint,
        ..
    } = RenewalFixture::start().await;
    let endpoint = listener.local_addr().unwrap();
    let lane = Arc::new(renewal::Lane::for_fixed_roster(&store).await.unwrap());
    let state = MemberState::placement_fixture(endpoint, authority.certificate, issued)
        .with_placement_checkpoint(checkpoint.clone());
    let object = host_vm(subject, 0);
    let View::PermanentExecution(view) = store
        .read(Query {
            actor: Actor::Node(subject.actor()),
            at: now(),
            kind: QueryKind::PermanentExecution { object, replica: 0 },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("no VM")
    };
    let work = PermanentWork {
        object,
        replica: 0,
        permit: view.permit.unwrap(),
    };
    let (stop, server) =
        serve_renewal_listener(listener, store.clone(), directory.path().to_owned(), lane);
    let client = VmClient {
        state,
        key,
        subject,
    };
    let clock = BootClock::open().unwrap();
    let (boot, initial) = clock.sample().unwrap();
    let timing = Timing::new(TimingLimits {
        fast_rate_ppm: 1_000_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 200_000_000,
        completion_host_ns: 1_000_000_000,
        lost_host_ns: 0,
        timer_quantum_ns: 1,
    })
    .unwrap();
    let host = Arc::new(
        ProtectedVmHost::new(
            subject.installation_id,
            subject.node_id,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
            directory.path(),
            boot,
            timing,
            Duration::from_secs(2),
        )
        .unwrap(),
    );
    let trust = HostRenewalTrust::from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let driver = Arc::new(MemoryDriver::new(subject.installation_id));
    driver.advance(Duration::from_nanos(initial.0));
    let spec = VmSpec {
        architecture: Architecture::Aarch64,
        vcpus: 1,
        memory_mib: 512,
        disk: BootDisk {
            base: "base.img".into(),
            sha256: [1; 32],
        },
        boot: Boot::Efi,
        network: Network::Isolated,
        serial_log: false,
        agent_channel: true,
        additional_devices: vec![],
    };
    host.prepare_for_renewal(&*driver, work, &spec, &trust)
        .unwrap();
    let (request, challenge) = tokio::sync::oneshot::channel();
    let (release, authorization) = std::sync::mpsc::sync_channel::<()>(1);
    let owner = host.clone();
    let runner = host
        .spawn(driver.clone(), work, move |mut binding| {
            let started = owner.launch_with_renewal(&mut binding, work, &trust, |heartbeat| {
                request.send(heartbeat).unwrap();
                assert!(authorization.recv_timeout(4 * DEADLINE).is_err());
                None
            });
            assert!(matches!(started, Err(ProtectedRefusal::Supervisor(None))));
        })
        .unwrap();
    let heartbeat = tokio::time::timeout(DEADLINE, challenge)
        .await
        .unwrap()
        .unwrap();
    let claim = VmClaim {
        launch: None,
        nonce: Uuid::new_v4(),
        work,
        heartbeat,
        retry: false,
    };
    let placement::Reply::Authority { grant } = client.authorize(claim).await.unwrap() else {
        panic!("no VM authority");
    };
    let (admission, _) = grant
        .verified_vm(claim, subject, subject.actor(), &checkpoint)
        .unwrap();
    let generation = heartbeat.execution.generation;
    let mut other = claim;
    other.heartbeat.execution.generation = Uuid::new_v4();
    assert!(client.authorize(other).await.is_err());
    drop(release);
    runner.join().unwrap().unwrap();
    let trust = HostRenewalTrust::from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    host.supervise(driver, work, |binding| {
        assert!(host
            .confirmed_stop(binding, work, &admission, None)
            .is_err());
        assert!(matches!(
            host.launch_with_renewal(binding, work, &trust, |_| panic!("new reservation")),
            Err(ProtectedRefusal::AlreadyPlaced)
        ));
    })
    .unwrap();
    let abandoned = host.abandoned_start(work).unwrap().unwrap();
    assert_eq!(abandoned, heartbeat);
    let abandon = async |heartbeat| {
        client
            .exchange(placement::Request::AbandonVmStart {
                nonce: Uuid::new_v4(),
                work,
                heartbeat: Box::new(heartbeat),
            })
            .await
    };
    assert!(matches!(
        abandon(other.heartbeat).await,
        Err(Failure::Api(ErrorCode::PermanentReportAuthority))
    ));
    for _ in 0..2 {
        assert!(matches!(
            abandon(abandoned).await.unwrap(),
            placement::Reply::VmStartAbandoned { .. }
        ));
    }
    let view = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: generation,
            },
        })
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(view.value, View::LeaseAdmission(None)));
    assert!(client.authorize(claim).await.is_err());

    let node = subject.actor();
    let revision = async || {
        let View::Resource(Resource::Node(host)) = store
            .read(Query {
                actor: Actor::Internal,
                at: now(),
                kind: QueryKind::LocalNode {
                    node_id: node.node_id,
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("no VM host");
        };
        host.cluster.ledger_revision
    };
    let command = |actor, mutation| {
        let id = Uuid::new_v4();
        Command::V2(CommandV2 {
            actor,
            at: now(),
            if_match: None,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            mutation,
        })
    };
    let result = settle(
        &store,
        command(
            Actor::Node(node),
            Mutation::Unassign {
                workload_id: permanent_assignment(object, work.replica),
                node,
                expected_revision: revision().await,
            },
        ),
    )
    .await;
    assert!(!matches!(result, Applied::Rejected(_)), "{result:?}");
    let controller = Actor::Node(store_controller(&store).await);
    assert!(matches!(
        settle(
            &store,
            command(
                controller,
                Mutation::AssignPermanent {
                    object,
                    replica: work.replica,
                    generation: work.generation(),
                    node,
                    expected_revision: revision().await,
                }
            )
        )
        .await,
        Applied::Resource(_)
    ));
    let Applied::PermanentPermit(permit) = settle(
        &store,
        command(
            controller,
            Mutation::PermitPermanentReport {
                object,
                replica: work.replica,
                generation: work.generation(),
                node,
            },
        ),
    )
    .await
    else {
        panic!("no replacement permit");
    };
    assert_ne!(permit.id, work.permit.id);
    other.work.permit = permit;
    other.heartbeat.request.origin.supervisor += 1;
    assert!(matches!(
        client.authorize(other).await.unwrap(),
        placement::Reply::Authority { .. }
    ));
    stop.send(()).unwrap();
    server.await.unwrap();
}

struct VmClient {
    state: MemberState,
    key: KeyPair,
    subject: SubjectId,
}

impl VmClient {
    async fn exchange(&self, request: placement::Request) -> Result<placement::Reply, Failure> {
        let (probe, _unused) = mesh::probe_channel();
        member::contact_placement(&self.state, &self.key, request, probe).await
    }
    async fn authorize(&self, claim: VmClaim) -> Result<placement::Reply, Failure> {
        self.exchange(placement::Request::AuthorizeVm {
            claim: Box::new(claim),
        })
        .await
    }

    async fn authorize_with_quorum(&self, store: &SqliteStore, claim: VmClaim) -> placement::Reply {
        tokio::time::timeout(2 * DEADLINE, async {
            loop {
                match self.authorize(claim).await {
                    Ok(reply) => return reply,
                    Err(Failure::Api(ErrorCode::Unavailable)) => {
                        wait_for_fixture_quorum(store).await
                    }
                    Err(error) => panic!("VM placement failed: {error:?}"),
                }
            }
        })
        .await
        .expect("a majority did not authorize the original VM claim within the fixture deadline")
    }

    async fn report(&self, stop: &placement::VmStop) -> Result<(), Failure> {
        let nonce = Uuid::new_v4();
        let reply = self
            .exchange(placement::Request::ReportVmStop {
                nonce,
                stop: Box::new(stop.clone()),
            })
            .await?;
        assert!(matches!(
            reply,
            placement::Reply::VmStopped { nonce: echo, recipient, stop: reported, .. }
                if echo == nonce && recipient == self.subject && *reported == *stop
        ));
        Ok(())
    }
}

#[tokio::test]
async fn vm_stop_acknowledgment_binds_the_host_request_and_controller() {
    let HeartbeatTls {
        listener,
        acceptor,
        checkpoint,
        key,
        issued,
        heartbeat,
        ..
    } = heartbeat_tls().await;
    let subject = issued.subject;
    let ca = checkpoint.authorities.values().next().unwrap().clone();
    let state = MemberState::placement_fixture(listener.local_addr().unwrap(), ca, issued)
        .with_placement_checkpoint(checkpoint);
    let client = VmClient {
        state,
        key,
        subject,
    };
    let stop = placement::VmStop {
        work: PermanentWork {
            object: host_vm(subject, 0),
            replica: 0,
            permit: ReportPermit {
                id: 1,
                node: subject.actor(),
                generation: VM_GENERATION,
                reservation_revision: Some(2),
                protection: PermanentProtection::Local,
            },
        },
        execution: renewal::execution(heartbeat),
        report: ReplicaReport {
            replica: 0,
            permit_id: 1,
            generation: VM_GENERATION,
            sequence: 1,
            state: ReplicaState::Stopped,
            exits: 0,
            restarts: 0,
            stop_evidence: Some(StopEvidence::ExitConfirmed),
        },
    };
    for case in [
        "exact",
        "nonce",
        "voter",
        "recipient",
        "run",
        "permit",
        "report",
        "kind",
    ] {
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let Request::PlacementV1 {
                request:
                    placement::Request::ReportVmStop {
                        mut nonce,
                        mut stop,
                    },
            } = read_frame(&mut stream, REQUEST_LIMIT).await.unwrap()
            else {
                panic!("expected a VM stop")
            };
            let mut controller = subject.actor();
            let mut recipient = subject;
            match case {
                "nonce" => nonce = Uuid::new_v4(),
                "voter" => controller.incarnation += 1,
                "recipient" => recipient.incarnation += 1,
                "run" => stop.execution.execution_generation = Uuid::new_v4(),
                "permit" => stop.work.permit.reservation_revision = Some(3),
                "report" => stop.report.sequence += 1,
                "exact" | "kind" => {}
                _ => unreachable!(),
            }
            let reply = if case == "kind" {
                placement::Reply::SharedContainerHost { nonce }
            } else {
                placement::Reply::VmStopped {
                    nonce,
                    controller,
                    recipient,
                    stop,
                    committed: None,
                }
            };
            write_frame(
                &mut stream,
                &Reply::PlacementV1 { reply },
                placement::REPLY_BYTES,
            )
            .await
            .unwrap();
        };
        let request = placement::Request::ReportVmStop {
            nonce: Uuid::new_v4(),
            stop: Box::new(stop.clone()),
        };
        let ((), result) = tokio::join!(server, client.exchange(request));
        assert_eq!(result.is_ok(), case == "exact", "{case}");
    }
}

async fn supervise(
    store: &SqliteStore,
    client: &VmClient,
    checkpoint: &Checkpoint,
    work: PermanentWork,
    drain: bool,
) -> (placement::VmStop, Heartbeat, LeaseAdmission, VmClaim) {
    supervise_during(
        store,
        client,
        checkpoint,
        work,
        drain,
        2 * DEADLINE,
        async |_, grant, _| grant,
    )
    .await
}

struct LiveRun<'a> {
    transport: &'a HostHeartbeats,
    driver: &'a MemoryDriver,
    clock: &'a BootClock,
}

impl LiveRun<'_> {
    // Every grant arrives one simulated second late. Synchronize with the
    // supervisor before advancing to the next heartbeat interval.
    async fn deliver(&self, reply: VerifiedEnvelope) {
        let delivery = Duration::from_secs(1);
        self.driver.advance(delivery);
        self.transport.deliver(reply).await;
        self.transport.record_request(None).await.unwrap().unwrap();
        self.driver
            .advance(canaveral_supervisor::renewal::HEARTBEAT_INTERVAL - delivery);
    }
}

async fn renew_with_quorum(
    store: &SqliteStore,
    state: &MemberState,
    key: &KeyPair,
    request: Heartbeat,
    clock: &BootClock,
) -> VerifiedEnvelope {
    let mut worker = member::HeartbeatWorker::default();
    tokio::time::timeout(DEADLINE, async {
        loop {
            if let Some(reply) =
                member::submit_heartbeat(state, key, request, Some(clock), &mut worker).await
            {
                return reply;
            }
            worker.check_transient_renewal_failure();
            // A healthy roster can briefly lose contact under load. Like the
            // host worker, retry the same challenge and keep its send stamp.
            // Drive a quorum read on the expected leader before resubmitting.
            wait_for_fixture_quorum(store).await;
        }
    })
    .await
    .expect("a majority did not renew the original heartbeat within the fixture deadline")
}

async fn wait_for_fixture_quorum(store: &SqliteStore) {
    let local = store.marker().node_id;
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    loop {
        tick.tick().await;
        if store
            .leader_barrier()
            .await
            .is_ok_and(|barrier| barrier.leader.node_id == local)
        {
            return;
        }
    }
}

async fn supervise_during(
    store: &SqliteStore,
    client: &VmClient,
    checkpoint: &Checkpoint,
    work: PermanentWork,
    drain: bool,
    wall_budget: Duration,
    during_lease: impl AsyncFnOnce(LiveRun<'_>, Heartbeat, LeaseAdmission) -> Heartbeat,
) -> (placement::VmStop, Heartbeat, LeaseAdmission, VmClaim) {
    let directory = tempfile::tempdir().unwrap();
    let subject = client.subject;
    let state = &client.state;
    let key = &client.key;
    let controller = store_controller(store).await;
    let clock = BootClock::open().unwrap();
    let (boot, initial) = clock.sample().unwrap();
    let timing = Timing::new(TimingLimits {
        fast_rate_ppm: 1_000_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 200_000_000,
        completion_host_ns: 1_000_000_000,
        lost_host_ns: 0,
        timer_quantum_ns: 1,
    })
    .unwrap();
    let host = Arc::new(
        ProtectedVmHost::new(
            subject.installation_id,
            subject.node_id,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
            directory.path(),
            boot,
            timing,
            Duration::from_secs(2),
        )
        .unwrap(),
    );
    let trust = HostRenewalTrust::from_verified_checkpoint(
        checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let driver = Arc::new(MemoryDriver::new(subject.installation_id));
    driver.advance(Duration::from_nanos(initial.0));
    let spec = VmSpec {
        architecture: Architecture::Aarch64,
        vcpus: 1,
        memory_mib: 512,
        disk: BootDisk {
            base: "base.img".into(),
            sha256: [1; 32],
        },
        boot: Boot::Efi,
        network: Network::Isolated,
        serial_log: false,
        agent_channel: true,
        additional_devices: vec![],
    };
    host.prepare_for_renewal(&*driver, work, &spec, &trust)
        .unwrap();
    let instance = driver.list().unwrap().pop().unwrap().instance;
    let (transport, inbox) = HostHeartbeats::channel();
    let (request, challenge) = tokio::sync::oneshot::channel();
    let (release, authorization) = std::sync::mpsc::sync_channel(1);
    let (done, completion) = tokio::sync::oneshot::channel();
    let owner = host.clone();
    let runner = host
        .spawn(driver.clone(), work, move |mut binding| {
            let (run, admitted) = owner
                .launch_with_renewal(&mut binding, work, &trust, |heartbeat| {
                    request.send(heartbeat).unwrap();
                    authorization.recv_timeout(4 * DEADLINE).ok()
                })
                .unwrap();
            let exit = owner.drive_renewals(&mut binding, work, &admitted, &trust, inbox);
            let stopped = owner
                .confirmed_stop(&binding, work, &admitted, None)
                .unwrap();
            let _ = done.send((exit, run, stopped));
        })
        .unwrap();
    let heartbeat = tokio::time::timeout(DEADLINE, challenge)
        .await
        .unwrap()
        .unwrap();
    let claim = VmClaim {
        launch: None,
        nonce: Uuid::new_v4(),
        work,
        heartbeat,
        retry: false,
    };
    let contact = async |claim: VmClaim| client.authorize(claim).await;
    let mut missing_boot = claim;
    missing_boot.heartbeat.request.origin.boot = Uuid::nil();
    let mut missing_supervisor = claim;
    missing_supervisor.heartbeat.request.origin.supervisor = 0;
    let mut invalid_replica = claim;
    invalid_replica.work.replica = 1;
    let mut stale = claim;
    stale.work.permit.reservation_revision = Some(work.permit.reservation_revision.unwrap() + 1);
    for (field, invalid) in [
        ("boot", missing_boot),
        ("supervisor", missing_supervisor),
        ("replica", invalid_replica),
        ("reservation", stale),
    ] {
        let error = contact(invalid).await.err();
        assert!(
            matches!(
                error,
                Some(Failure::Api(ErrorCode::PermanentReportAuthority))
            ),
            "invalid {field}, refusal {error:?}"
        );
    }
    let placement::Reply::Authority { grant } = client.authorize_with_quorum(store, claim).await
    else {
        panic!("no VM authority")
    };
    let (admission, verified) = grant
        .verified_vm(claim, subject, controller, checkpoint)
        .unwrap();
    let mut issuer = controller;
    issuer.node_id = Uuid::new_v4();
    assert!(grant
        .verified_vm(claim, subject, issuer, checkpoint)
        .is_err());
    let retry = VmClaim {
        nonce: Uuid::new_v4(),
        retry: true,
        ..claim
    };
    let placement::Reply::Authority { grant: second } =
        client.authorize_with_quorum(store, retry).await
    else {
        panic!("no retry authority")
    };
    assert_eq!(
        second
            .verified_vm(retry, subject, controller, checkpoint)
            .unwrap()
            .0,
        admission
    );
    assert!(second
        .verified_vm(claim, subject, controller, checkpoint)
        .is_err());
    let generation = heartbeat.execution.generation;
    let View::LeaseAdmission(recorded) = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: generation,
            },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing admission")
    };
    assert_eq!(recorded, Some(admission));
    assert_eq!(admission.binding, LeaseBinding::Vm);
    assert_eq!(admission.permit_id, work.permit.id);
    assert_eq!(admission.execution, renewal::execution(heartbeat));
    assert!(host.runs(work).unwrap().is_empty());
    assert_eq!(driver.observe(&instance).unwrap().state, VmState::Stopped);
    let mut other = claim;
    other.heartbeat.execution.generation = Uuid::new_v4();
    assert!(grant
        .verified_vm(other, subject, controller, checkpoint)
        .is_err());
    assert!(contact(other).await.is_err());
    // On an assertion failure or a cancelled fixture the independent
    // supervisor must not be stranded waiting for a frozen driver clock.
    struct FinishClock(Arc<MemoryDriver>);
    impl Drop for FinishClock {
        fn drop(&mut self) {
            self.0.advance(Duration::from_nanos(2 * LEASE_DURATION_NS));
        }
    }
    let finish = FinishClock(driver.clone());
    release.send((admission, verified)).unwrap();
    let progress = tokio::time::timeout(wall_budget, async {
        let first = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(first.execution, heartbeat.execution);
        assert!(first.request.challenge > heartbeat.request.challenge);
        let run = host.runs(work).unwrap().pop().unwrap();
        assert_eq!(run.instance, instance);
        assert_eq!(run.generation, generation);
        // The unscoped driver redacts the state of a supervised run.
        assert_eq!(
            driver.observe(&instance).unwrap().generation,
            Some(generation)
        );
        let (_, now) = clock.sample().unwrap();
        let advance = now.0 - initial.0;
        let interval = canaveral_supervisor::renewal::HEARTBEAT_INTERVAL;
        assert!(
            advance > 0
                && Duration::from_nanos(advance) + interval
                    < Duration::from_nanos(LEASE_DURATION_NS)
        );
        driver.advance(Duration::from_nanos(advance));
        let next = transport.record_request(None).await.unwrap().unwrap();
        let reply = renew_with_quorum(store, state, key, next, &clock).await;
        let Message::Grant(renewal) = reply.message() else {
            panic!("renewal refused")
        };
        assert_eq!(renewal.heartbeat, next);
        let live = LiveRun {
            transport: &transport,
            driver: &driver,
            clock: &clock,
        };
        live.deliver(reply).await;
        let latest = during_lease(live, next, admission).await;
        driver.advance(Duration::from_nanos(LEASE_DURATION_NS - advance) - interval);
        // Only the owning binding can see Running and issue another request.
        let renewed = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(renewed.execution, heartbeat.execution);
        assert_eq!(
            renewed.request.sent.0 + advance,
            latest.request.sent.0 + LEASE_DURATION_NS
        );
        if drain {
            let held = control_command(
                store,
                controller,
                Mutation::SetPlacementHold {
                    node: subject.actor(),
                    expected_revision: vm_host_revision(store, subject).await,
                    hold: PlacementHold {
                        draining: true,
                        fenced: false,
                    },
                },
            )
            .await;
            assert!(matches!(held, Applied::Resource(_)), "{held:?}");
            assert_eq!(
                unassign(store, controller, subject, work).await,
                Applied::Rejected(ErrorCode::PermanentBusy)
            );
            assert!(contact(retry).await.is_err());
            // The owner continues to hold this execution until expiry.
            transport.record_request(None).await.unwrap().unwrap();
        }
        // Check the final tick, not just eventual expiry. The FIFO reply
        // requires a running, armed owner at this exact driver time.
        driver.advance(Duration::from_nanos(advance - 1));
        let last = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(last.execution, heartbeat.execution);
        assert_eq!(
            last.request.sent.0 + 1,
            latest.request.sent.0 + LEASE_DURATION_NS
        );
        if latest != next {
            assert!(last.request.sent.0 > next.request.sent.0 + LEASE_DURATION_NS);
        }
        driver.advance(Duration::from_nanos(1));
        let stopped = completion.await.unwrap();
        drop(transport);
        (stopped, latest)
    })
    .await;
    let ((exit, run, stopped), next) =
        progress.expect("VM supervisor failed to reach renewal or expiry");
    runner.join().unwrap().unwrap();
    drop(finish);
    exit.attachment.unwrap();
    assert_eq!(exit.report.inventory.state(), VmState::Stopped);
    assert_eq!(run.generation, generation);
    let expiry = exit.report.protected_lease_expired.unwrap();
    assert_eq!(expiry.execution, generation);
    assert_eq!(expiry.due.0, next.request.sent.0 + LEASE_DURATION_NS);
    assert_eq!(
        exit.report.inventory.last_execution_by(),
        Some(expiry.due),
        "missing or late generation-matched halt proof"
    );
    eprintln!(
        "run {generation} simulated ns since granted heartbeat: halt {}",
        expiry.due.0 - next.request.sent.0
    );

    let report = stopped.expect("the supervisor must confirm this generation's halt");
    (
        placement::VmStop {
            work,
            execution: admission.execution,
            report,
        },
        next,
        admission,
        retry,
    )
}

async fn control_command(
    store: &SqliteStore,
    controller: NodeActor,
    mutation: Mutation,
) -> Applied {
    let id = Uuid::new_v4();
    settle(
        store,
        Command::V2(CommandV2 {
            actor: Actor::Node(controller),
            at: now(),
            if_match: None,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            mutation,
        }),
    )
    .await
}

async fn unassign(
    store: &SqliteStore,
    controller: NodeActor,
    host: SubjectId,
    work: PermanentWork,
) -> Applied {
    control_command(
        store,
        controller,
        Mutation::Unassign {
            node: host.actor(),
            expected_revision: vm_host_revision(store, host).await,
            workload_id: permanent_assignment(work.object, work.replica),
        },
    )
    .await
}

async fn admission_for_run(
    store: &SqliteStore,
    stop: &placement::VmStop,
) -> Option<LeaseAdmission> {
    admission_for_execution(store, stop.execution.execution_generation).await
}

async fn admission_for_execution(
    store: &SqliteStore,
    execution_generation: Uuid,
) -> Option<LeaseAdmission> {
    let View::LeaseAdmission(value) = read_settled(store, || Query {
        actor: Actor::Internal,
        at: 0,
        kind: QueryKind::LeaseAdmission {
            execution_generation,
        },
    })
    .await
    .value
    else {
        panic!("missing admission view")
    };
    value
}

#[tokio::test]
async fn drained_vm_moves_between_enrolled_hosts_only_after_the_exact_remote_stop() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        operator,
        checkpoint,
        subject: control,
        ..
    } = RenewalFixture::start_with(CompactionOptions::default(), None, false).await;
    let endpoint = listener.local_addr().unwrap();
    let controller = control.actor();
    let hosts = enrol_vm_hosts(&store, operator, &authority, directory.path(), 2).await;
    let mut clients = hosts.into_iter().map(|(key, issued)| VmClient {
        key,
        subject: issued.subject,
        state: MemberState::placement_fixture(endpoint, authority.certificate.clone(), issued)
            .with_placement_checkpoint(checkpoint.clone()),
    });
    let source = clients.next().unwrap();
    let destination = clients.next().unwrap();
    assert_ne!(source.subject, destination.subject);
    for peer in [&source, &destination] {
        assert_ne!(peer.subject, control);
        let node = fixture_node(&store, peer.subject.node_id).await;
        assert!(!node.cluster.roles.control && node.cluster.roles.host.contains(&HostRole::Vm));
    }
    let work = place_host_vm(&store, operator, source.subject, 0)
        .await
        .work();
    let destination_revision = ensure_vm_capacity(&store, operator, destination.subject).await;
    let lane = Arc::new(renewal::Lane::for_fixed_roster(&store).await.unwrap());
    let (stop, server) =
        serve_renewal_listener(listener, store.clone(), directory.path().to_owned(), lane);
    let (first, renewed, admitted, first_claim) =
        supervise(&store, &source, &checkpoint, work, true).await;
    let authority = store.leader_command_authority().await.unwrap();
    let roster = roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let command = renewal::prepare(renewed, &roster, admitted, authority).unwrap();
    let receipt = store
        .lookup_renewal_confirmation(authority.term, &command)
        .await
        .unwrap();
    assert!(store
        .renewal_commit_evidence(receipt.applied)
        .await
        .unwrap()
        .is_some());
    let cutoff = store.renewal_cutoff().await.unwrap().unwrap();
    let assign = || Mutation::AssignPermanent {
        object: work.object,
        replica: work.replica,
        generation: work.generation(),
        node: destination.subject.actor(),
        expected_revision: destination_revision,
    };
    // Even physical stop at the owner is insufficient until Control
    // receives the matching evidence.
    assert_eq!(
        unassign(&store, controller, source.subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    assert_eq!(
        control_command(&store, controller, assign()).await,
        Applied::Rejected(ErrorCode::AssignmentAlreadyReserved)
    );
    // Both the client and the committed admission check must reject a
    // different owner, even when it supplies its own identity in both fields.
    assert!(matches!(
        destination.report(&first).await,
        Err(Failure::Api(ErrorCode::PermanentReportAuthority))
    ));
    let mut wrong_host = first.clone();
    wrong_host.work.permit.node = destination.subject.actor();
    wrong_host.execution.node = destination.subject.actor();
    assert!(matches!(
        destination.report(&wrong_host).await,
        Err(Failure::Api(ErrorCode::PermanentReportAuthority))
    ));
    let mut wrong_run = first.clone();
    wrong_run.execution.execution_generation = Uuid::new_v4();
    let mut wrong_origin = first.clone();
    wrong_origin.execution.supervisor_origin += 1;
    let mut wrong_revision = first.clone();
    wrong_revision.work.permit.reservation_revision =
        Some(work.permit.reservation_revision.unwrap() + 1);
    let mut uncertain = first.clone();
    uncertain.report.state = ReplicaState::Uncertain;
    let mut absent = first.clone();
    absent.report.stop_evidence = Some(StopEvidence::AbsenceConfirmed);
    for invalid in [wrong_run, wrong_origin, wrong_revision, uncertain, absent] {
        assert!(matches!(
            source.report(&invalid).await,
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
    }
    assert_eq!(admission_for_run(&store, &first).await, Some(admitted));
    // Concurrent retransmission, then a later retry after reassignment.
    let (a, b) = tokio::join!(source.report(&first), source.report(&first));
    a.unwrap();
    b.unwrap();
    assert_eq!(admission_for_run(&store, &first).await, None);
    use canaveral_store::replication::RenewalError::ConfirmationUnavailable;
    assert_eq!(
        store
            .sign_renewal(&receipt, |_, _| panic!("retired source reached signing"))
            .await,
        Err::<(), _>(ConfirmationUnavailable)
    );
    assert!(matches!(
        store
            .lookup_renewal_confirmation(authority.term, &command)
            .await,
        Err(canaveral_store::replication::RenewalError::ConfirmationUnavailable)
    ));
    assert_eq!(
        store
            .renewal_commit_evidence(receipt.applied)
            .await
            .unwrap(),
        None
    );
    assert_eq!(store.renewal_cutoff().await.unwrap(), Some(cutoff));
    assert!(source.authorize(first_claim).await.is_err());
    let replacement = move_stopped(&store, &source, &destination, work, destination_revision).await;
    let (second, renewed, current, _) =
        supervise(&store, &destination, &checkpoint, replacement, false).await;
    let authority = store.leader_command_authority().await.unwrap();
    let command = renewal::prepare(renewed, &roster, current, authority).unwrap();
    let destination_receipt = store
        .lookup_renewal_confirmation(authority.term, &command)
        .await
        .unwrap();
    assert_eq!(first.execution.workload_id, second.execution.workload_id);
    assert_ne!(
        first.execution.execution_generation,
        second.execution.execution_generation
    );
    let applied = store.health().await.unwrap().last_applied;
    source.report(&first).await.unwrap();
    assert_eq!(store.health().await.unwrap().last_applied, applied);
    let mut changed = first.clone();
    changed.report.sequence += 1;
    assert!(source.report(&changed).await.is_err());
    assert_eq!(admission_for_run(&store, &second).await, Some(current));
    store
        .sign_renewal(&destination_receipt, |_, _| ())
        .await
        .unwrap();
    destination.report(&second).await.unwrap();
    assert_eq!(admission_for_run(&store, &second).await, None);
    stop.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

async fn move_stopped(
    store: &SqliteStore,
    source: &VmClient,
    destination: &VmClient,
    work: PermanentWork,
    expected_revision: Version,
) -> PermanentWork {
    let controller = store_controller(store).await;
    let released = unassign(store, controller, source.subject, work).await;
    assert!(matches!(released, Applied::Recorded { .. }), "{released:?}");
    let node = destination.subject.actor();
    let assigned = control_command(
        store,
        controller,
        Mutation::AssignPermanent {
            object: work.object,
            replica: work.replica,
            generation: work.generation(),
            node,
            expected_revision,
        },
    )
    .await;
    assert!(matches!(assigned, Applied::Resource(_)), "{assigned:?}");
    let result = control_command(
        store,
        controller,
        Mutation::PermitPermanentReport {
            object: work.object,
            replica: work.replica,
            generation: work.generation(),
            node,
        },
    )
    .await;
    let Applied::PermanentPermit(permit) = result else {
        panic!("no replacement permit: {result:?}")
    };
    assert_ne!(work.permit.id, permit.id);
    assert_eq!(permit.node, node);
    // Both independent host ledgers assigned the same local revision.
    assert_eq!(
        work.permit.reservation_revision,
        permit.reservation_revision
    );
    PermanentWork { permit, ..work }
}

#[tokio::test(flavor = "current_thread")]
async fn four_voters_accept_abandonment_after_the_initial_grant() {
    use tracing_subscriber::{filter::filter_fn, prelude::*};

    let _cluster = CLUSTER.lock().await;
    let (mut voters, stores, _network, operator) = four_vm_voters().await;
    let leader = elected(&voters, &stores, None).await;
    let store = &stores[leader];
    let checkpoint = control_proof::current(store).await.unwrap();
    let (key, issued) = enrol_vm_hosts(
        store,
        operator,
        &voters[0].ca,
        voters[leader].directory.path(),
        1,
    )
    .await
    .pop()
    .unwrap();
    let subject = issued.subject;
    let work = place_host_vm(store, operator, subject, 0).await.work();
    let voter = &mut voters[leader];
    let listener = voter.listener.take().unwrap();
    let endpoint = listener.local_addr().unwrap();
    let trace = tracing_subscriber::fmt::layer()
        .without_time()
        .with_ansi(false)
        .with_test_writer()
        .with_filter(filter_fn(|metadata| {
            let target = metadata.target();
            target == "canaveral_store::replication::renewal"
                || target.ends_with("::node_enrolment::first_placement")
                || target.ends_with("::node_enrolment::renewal")
        }));
    // The listener's connection tasks run on this test thread too.
    let subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(trace));
    let lane = Arc::new(renewal::Lane::for_fixed_roster(store).await.unwrap());
    let (stop, server) = serve_renewal_listener(
        listener,
        store.clone(),
        voter.directory.path().to_owned(),
        lane.clone(),
    );
    let client = VmClient {
        key,
        subject,
        state: MemberState::vm_lab(endpoint, issued, &checkpoint),
    };
    let heartbeat = heartbeat_for(subject, &checkpoint);
    let claim = VmClaim {
        launch: None,
        nonce: Uuid::new_v4(),
        work,
        heartbeat,
        retry: false,
    };
    let reply = match client.authorize(claim).await {
        Ok(reply) => reply,
        Err(error) => {
            let leader = store
                .renewal_leader_hint()
                .await
                .ok()
                .map(|peer| peer.node_id);
            let term = match stores
                .iter()
                .find(|peer| Some(peer.marker().node_id) == leader)
            {
                Some(peer) => peer
                    .leader_command_authority()
                    .await
                    .ok()
                    .map(|authority| authority.term),
                None => None,
            };
            panic!(
                "initial VM authorization failed: {error:?}; observed leader={leader:?}, term={term:?}"
            );
        }
    };
    drop(subscriber);
    assert!(matches!(reply, placement::Reply::Authority { .. }));
    {
        let last = lane.last_heartbeat_receipt.lock().unwrap();
        let receipt = last.as_ref().unwrap();
        assert_eq!(receipt["stage"], "initial_authority");
        assert_eq!(receipt["outcome"], "granted");
    }
    let execution_generation = heartbeat.execution.generation;
    assert!(admission_for_execution(store, execution_generation)
        .await
        .is_some());

    let nonce = Uuid::new_v4();
    let reply = client
        .exchange(placement::Request::AbandonVmStart {
            nonce,
            work,
            heartbeat: Box::new(heartbeat),
        })
        .await
        .unwrap();
    assert!(matches!(
        reply,
        placement::Reply::VmStartAbandoned { nonce: echo, recipient }
            if echo == nonce && recipient == subject
    ));
    assert_eq!(
        admission_for_execution(store, execution_generation).await,
        None
    );
    assert!(client.authorize(claim).await.is_err());

    stop.send(()).unwrap();
    server.await.unwrap();
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn four_voters_move_a_drained_vm_across_an_election_and_catch_up_the_old_leader() {
    four_voter_move(Cut::AfterDrain).await;
}

#[tokio::test]
async fn deposed_leader_refuses_a_live_vm_heartbeat_and_the_host_stops_at_the_last_grant() {
    four_voter_move(Cut::WhileRunning).await;
}

#[tokio::test]
async fn one_way_raft_cut_deposes_the_old_leader_before_the_live_vm_moves() {
    four_voter_move(Cut::OneWay).await;
}

#[tokio::test]
async fn live_vm_renews_between_two_elections_and_moves_only_after_the_second_deadline() {
    four_voter_move(Cut::Successive).await;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    WhileRunning,
    OneWay,
    Successive,
    AfterDrain,
}

fn assert_unavailable(reply: Reply) {
    assert!(matches!(
        reply,
        Reply::RenewalRefused {
            reason: renewal::Refused::Unavailable,
            leader: None,
            not_submitted: false,
        }
    ));
}

struct Partition<'a> {
    old: usize,
    voters: &'a [TestVoter],
    stores: &'a [Arc<SqliteStore>],
    network: &'a canaveral_store::replication::MemoryNetwork,
    endpoint: SocketAddr,
    source: (&'a KeyPair, &'a Issued),
    lane: &'a Arc<renewal::Lane>,
    checkpoint: &'a Checkpoint,
    authority: canaveral_store::replication::LeaderCommandAuthority,
    roster: &'a canaveral_supervisor::renewal::Roster,
}

impl Partition<'_> {
    fn split(&self, left: &[usize]) {
        for (i, a) in self.voters.iter().enumerate() {
            for (j, b) in self.voters.iter().enumerate() {
                if i != j {
                    self.network.cut(
                        a.subject.node_id,
                        b.subject.node_id,
                        left.contains(&i) != left.contains(&j),
                    );
                }
            }
        }
    }

    async fn connect(&self) -> tokio_rustls::client::TlsStream<TcpStream> {
        connect_heartbeat(
            self.endpoint,
            &self.voters[self.old].ca.certificate,
            self.source,
        )
        .await
    }

    async fn refuse_heartbeat(
        &self,
        cut: Cut,
        transport: &HostHeartbeats,
        last_granted: Heartbeat,
        admission: LeaseAdmission,
        work: PermanentWork,
    ) -> (usize, Heartbeat) {
        // Only a live, armed guest can originate this new challenge.
        let (new, fresh) = self
            .refuse_with(cut, last_granted, admission, work, async || {
                transport.record_request(None).await.unwrap().unwrap()
            })
            .await;
        assert_eq!(
            transport
                .record_request(Some(fresh.request.challenge))
                .await,
            Some(Ok(fresh))
        );
        (new, fresh)
    }

    /// Cut the old leader off, wait for its successor, then have the old leader
    /// refuse the host's next heartbeat. `fresh` yields that heartbeat once the
    /// successor is elected: a live supervisor's own challenge.
    async fn refuse_with(
        &self,
        cut: Cut,
        last_granted: Heartbeat,
        admission: LeaseAdmission,
        work: PermanentWork,
        fresh: impl AsyncFnOnce() -> Heartbeat,
    ) -> (usize, Heartbeat) {
        let (old, voters, stores, authority) = (self.old, self.voters, self.stores, self.authority);
        let store = &stores[old];
        let calls = &self.lane.signing_calls;
        let signed = calls.load(Ordering::SeqCst);
        assert!(signed > 0);
        let cutoff = store.renewal_cutoff().await.unwrap().unwrap();
        if cut == Cut::OneWay {
            for (index, voter) in voters.iter().enumerate() {
                if index != old {
                    self.network
                        .cut(voters[old].subject.node_id, voter.subject.node_id, true);
                }
            }
        } else {
            self.split(&[old]);
        }
        let (new, leader) = tokio::time::timeout(Duration::from_secs(4), async {
            let new = elected(voters, stores, Some(old)).await;
            let leader = stores[new].leader_command_authority().await.unwrap();
            assert!(leader.term > authority.term);
            assert_eq!(leader.membership, authority.membership);

            // A two-way cut leaves the former leader unaware of its successor.
            // With only outgoing frames cut, higher-term traffic can still arrive.
            if cut == Cut::OneWay {
                let mut tick = tokio::time::interval(Duration::from_millis(20));
                while store.leader_command_authority().await.is_ok() {
                    tick.tick().await;
                }

                assert!(store.health().await.unwrap().raft_running);
            } else {
                assert_eq!(store.leader_command_authority().await.unwrap(), authority);
            }

            self.lane.check_membership(store).await.unwrap();
            (new, leader)
        })
        .await
        .expect("no successor and matching local role before the heartbeat window");
        let fresh = fresh().await;
        // A native guest can spend seconds booting before its next request.
        // Open the connection only when the heartbeat is ready to send.
        let mut stream = self.connect().await;
        assert_eq!(fresh.execution, last_granted.execution);
        assert_eq!(fresh.request.origin, last_granted.request.origin);
        assert_eq!(fresh.policy, last_granted.policy);
        assert!(fresh.request.challenge > last_granted.request.challenge);
        assert!(fresh.request.sent > last_granted.request.sent);
        assert_eq!(fresh.term_floor, authority.term);
        let command = renewal::prepare(fresh, self.roster, admission, authority).unwrap();
        eprintln!(
            "{cut:?}: voter {old} term {} lost quorum to voter {new} term {}, run {} simulated ns since granted heartbeat: fresh request {}",
            authority.term, leader.term, fresh.execution.generation, fresh.request.sent.0 - last_granted.request.sent.0
        );
        let attempt = Some(renewal::Attempt::with_budget(
            authority.term,
            false,
            Duration::from_secs(1),
        ));
        send_heartbeat(&mut stream, fresh, None).await;
        let reply = tokio::time::timeout(DEADLINE, read_frame::<Reply>(&mut stream, REPLY_LIMIT))
            .await
            .expect("deposed leader did not answer")
            .unwrap();
        assert_unavailable(reply);
        let receipt = self
            .lane
            .last_heartbeat_receipt
            .lock()
            .unwrap()
            .clone()
            .unwrap();
        assert_eq!(receipt["outcome"], "refused");
        assert_eq!(receipt["stage"], "renewal");
        assert_eq!(receipt["cause"], "trust_unavailable");
        assert_eq!(
            receipt["executionId"],
            fresh.execution.generation.to_string()
        );
        assert_eq!(receipt["challenge"], fresh.request.challenge.to_string());
        assert_eq!(
            receipt["sender"]["nodeId"],
            self.source.1.subject.node_id.to_string()
        );
        assert_eq!(
            receipt["sender"]["incarnation"],
            self.source.1.subject.incarnation
        );
        assert!(receipt["grantDeadlineHostBootNs"].is_null());
        assert!(receipt["received"]["boot_id"].is_string());
        assert!(receipt["decided"]["boot_ns"].is_string());
        if cut == Cut::OneWay {
            assert_ne!(receipt["raftRoleSampledAfterDecision"], "leader");
            assert!(receipt["raftTermSampledAfterDecision"].as_u64().unwrap() >= leader.term);
        } else {
            assert_eq!(receipt["raftRoleSampledAfterDecision"], "leader");
            assert_eq!(receipt["raftTermSampledAfterDecision"], authority.term);
        }
        // Exercise renewal authority independently of the connection trust check.
        // Even a follower needs an outbound barrier RPC to return a hint.
        let ca = &voters[old].ca;
        let envelope = STANDARD.encode(Message::Request(fresh).encode().unwrap());
        let ((decision, cause), barrier) = tokio::join!(
            renewal::answer_with_cause(
                store,
                (OrdinaryRenewal::FixedEpoch, self.lane),
                Some(self.checkpoint),
                self.source.1.subject,
                (&ca.certificate, &ca.private_key),
                &envelope,
                attempt,
            ),
            store.leader_barrier(),
        );
        assert_unavailable(decision);
        assert_eq!(cause, Some("quorum_unavailable"));
        assert!(matches!(
            barrier,
            Err(canaveral_store::replication::LeaderBarrierError::QuorumUnavailable)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), signed);
        assert_eq!(store.renewal_cutoff().await.unwrap(), Some(cutoff));
        assert!(matches!(
            store
                .lookup_renewal_confirmation(authority.term, &command)
                .await,
            Err(canaveral_store::replication::RenewalError::ConfirmationUnavailable)
        ));
        assert_eq!(
            unassign(
                &stores[new],
                voters[new].subject.actor(),
                self.source.1.subject,
                work
            )
            .await,
            Applied::Rejected(ErrorCode::PermanentBusy)
        );
        assert_eq!(calls.load(Ordering::SeqCst), signed);
        (new, fresh)
    }

    async fn reject_stop(&self, first: &placement::VmStop, admitted: LeaseAdmission) -> usize {
        let (old, voters, stores) = (self.old, self.voters, self.stores);
        let store = &stores[old];
        // A confirmed halt is local evidence only. Two voters cannot commit
        // the report. Keep both host connections outside the Raft partition.
        let pair = (old + 1) % stores.len();
        let before = store.leader_barrier().await.unwrap().through.index;
        for replica in stores {
            assert_eq!(admission_for_run(replica, first).await, Some(admitted));
            assert_eq!(replica.health().await.unwrap().last_applied, Some(before));
        }
        eprintln!("four-voter split: original leader {old}, partner {pair}");
        self.split(&[old, pair]);
        let mut stream = self.connect().await;
        let send_stop = async {
            write_frame(
                &mut stream,
                &Request::PlacementV1 {
                    request: placement::Request::ReportVmStop {
                        nonce: Uuid::new_v4(),
                        stop: Box::new(first.clone()),
                    },
                },
                REQUEST_LIMIT,
            )
            .await
            .unwrap();
            read_frame::<Reply>(&mut stream, REPLY_LIMIT).await.unwrap()
        };
        let (report, barrier) = tokio::join!(
            tokio::time::timeout(DEADLINE, send_stop),
            store.leader_barrier()
        );
        let report = report.expect("no reply to the stop during the split");
        assert!(matches!(
            barrier,
            Err(canaveral_store::replication::LeaderBarrierError::QuorumUnavailable)
        ));
        assert!(
            matches!(
                report,
                Reply::Rejected {
                    code: ErrorCode::Unavailable
                }
            ),
            "expected the isolated pair to refuse the stop as unavailable"
        );
        // Linearizable admission queries cannot complete without a majority.
        // No replica has applied anything since it confirmed the admission.
        for replica in stores {
            assert_eq!(replica.health().await.unwrap().last_applied, Some(before));
        }

        self.split(&[old]);
        elected(voters, stores, Some(old)).await
    }
}

type VmListener = (tokio::sync::watch::Sender<()>, tokio::task::JoinHandle<()>);

struct FourVoterLab {
    voters: Vec<TestVoter>,
    stores: Vec<Arc<SqliteStore>>,
    network: canaveral_store::replication::MemoryNetwork,
    old: usize,
    checkpoint: Checkpoint,
    source: VmClient,
    issued: Issued,
    other_key: KeyPair,
    other: Issued,
    work: PermanentWork,
    revision: Version,
    listeners: Vec<VmListener>,
    lanes: Vec<Arc<renewal::Lane>>,
    addresses: Vec<SocketAddr>,
    operator: Actor,
}

// The caller holds CLUSTER through listener and store shutdown.
async fn start_four_voter_lab() -> FourVoterLab {
    start_four_voter_lab_with(false).await
}

/// With `protected`, the installation enables host failover and the source
/// VM is a failover-protected cluster VM, as the CLI creates in the lab.
async fn start_four_voter_lab_with(protected: bool) -> FourVoterLab {
    let (mut voters, stores, network, operator) = four_vm_voters_with(protected).await;
    let old = elected(&voters, &stores, None).await;
    let checkpoint = control_proof::current(&stores[old]).await.unwrap();
    let roster = roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let store = &stores[old];
    assert!(store.promise_roster().await.unwrap().is_none());
    let mut changed = std::array::from_fn::<_, 6, _>(|_| {
        roster_from_verified_checkpoint(
            &checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap()
    });
    changed[0].keys.values_mut().next().unwrap()[1] ^= 1;
    changed[1].id.index += 1;
    changed[2].id.term += 1;
    changed[3].id.leader = Uuid::new_v4();
    changed[4].installation = Uuid::new_v4();
    changed[5].epoch += 1;
    let ordinary = renewal::Lane::for_integration_test(OrdinaryRenewal::FixedEpoch);
    assert!(!ordinary.permits_placement(&roster, LeaseBinding::Vm));
    // The listener's first TLS snapshot must already include both hosts.
    let mut peers = enrol_vm_hosts(
        store,
        operator,
        // The bootstrap authority is already published before listener startup.
        &voters[0].ca,
        voters[old].directory.path(),
        2,
    )
    .await
    .into_iter();
    let (key, issued) = peers.next().unwrap();
    let work = if protected {
        let enabled = store.enable_vm_dispatch().await;
        assert!(matches!(enabled, Ok(true)), "{enabled:?}");
        place_cluster_vm(store, operator, issued.subject, true).await
    } else {
        place_host_vm(store, operator, issued.subject, 0)
            .await
            .work()
    };
    let (other_key, other) = peers.next().unwrap();
    let revision = ensure_vm_capacity(store, operator, other.subject).await;
    let mut listeners = Vec::new();
    let mut lanes = Vec::new();
    let mut addresses = Vec::new();
    for (store, voter) in stores.iter().zip(&mut voters) {
        let lane = Arc::new(renewal::Lane::for_fixed_roster(store).await.unwrap());
        assert!(lane.permits_placement(&roster, LeaseBinding::Vm));
        for different in &changed {
            assert!(!lane.permits_placement(different, LeaseBinding::Vm));
        }
        assert!(!lane.permits_placement(
            &roster,
            LeaseBinding::Container {
                work,
                launch: Fingerprint::of(b"container"),
            }
        ));
        let listener = voter.listener.take().unwrap();
        addresses.push(listener.local_addr().unwrap());
        listeners.push(serve_renewal_listener(
            listener,
            store.clone(),
            voter.directory.path().to_owned(),
            lane.clone(),
        ));
        lanes.push(lane);
    }
    let source = VmClient {
        key,
        subject: issued.subject,
        state: MemberState::vm_lab(addresses[old], issued.clone(), &checkpoint),
    };
    // Let every listener finish its identity setup before measuring any
    // changes to the applied log. All four must accept this host over TLS.
    for (address, voter) in addresses.iter().zip(&voters) {
        drop(connect_heartbeat(*address, &voter.ca.certificate, (&source.key, &issued)).await);
    }
    FourVoterLab {
        voters,
        stores,
        network,
        old,
        checkpoint,
        source,
        issued,
        other_key,
        other,
        work,
        revision,
        listeners,
        lanes,
        addresses,
        operator,
    }
}

/// Creates the fixture VM as a protected cluster VM and places replica 0
/// on `subject` through the controller's assignment and permit. Only the
/// first placement on a store creates the shared fixture project.
pub(super) async fn place_cluster_vm(
    store: &SqliteStore,
    operator: Actor,
    subject: SubjectId,
    create_project: bool,
) -> PermanentWork {
    let host = fixture_node(store, subject.node_id).await;
    let plan = canaveral_domain::testing::compute::VmExecutionPlan {
        object: host_vm(subject, 0),
        owner: operator,
        controller: store_controller(store).await,
        node: subject.actor(),
        architecture: host.inventory.architecture.clone(),
        at: now(),
    };
    if create_project {
        for command in plan.tenant() {
            let applied = settle(store, command).await;
            assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
        }
    }
    ensure_vm_capacity(store, operator, subject).await;
    let Command::V2(mut create) = plan.create();
    create.mutation = Mutation::CreateClusterVm {
        object: plan.object,
        spec: Box::new(canaveral_domain::testing::compute::vm_spec(
            &plan.architecture,
        )),
        manager: PermanentManager::Direct,
    };
    let applied = settle(store, Command::V2(create)).await;
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    let revision = vm_host_revision(store, subject).await;
    let applied = settle(store, plan.assign(revision)).await;
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    let Applied::PermanentPermit(permit) = settle(store, plan.permit()).await else {
        panic!("no protected VM permit");
    };
    assert_eq!(permit.protection, PermanentProtection::FailoverProtected);
    PermanentWork {
        object: plan.object,
        replica: 0,
        permit,
    }
}

async fn four_voter_move(cut: Cut) {
    let _cluster = CLUSTER.lock().await;
    let FourVoterLab {
        voters,
        stores,
        network,
        old,
        checkpoint,
        mut source,
        issued,
        other_key,
        other,
        work,
        revision,
        listeners,
        lanes,
        addresses,
        operator: _,
    } = start_four_voter_lab().await;
    let store = &stores[old];
    let roster = roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let authority = store.leader_command_authority().await.unwrap();
    let mut partition = Partition {
        old,
        voters: &voters,
        stores: &stores,
        network: &network,
        endpoint: addresses[old],
        source: (&source.key, &issued),
        lane: &lanes[old],
        checkpoint: &checkpoint,
        authority,
        roster: &roster,
    };
    let mut live_successor = None;
    let (first, renewed, admitted, first_claim) = supervise_during(
        store,
        &source,
        &checkpoint,
        work,
        cut == Cut::AfterDrain,
        // Two elections each include a listener refusal and a separate
        // quorum read. Bound wall time independently of the VM's lease clock.
        if cut == Cut::Successive {
            5 * DEADLINE
        } else {
            2 * DEADLINE
        },
        async |live, mut last_granted, admission| {
            if cut == Cut::AfterDrain {
                return last_granted;
            }
            if cut == Cut::OneWay {
                use canaveral_store::replication::{
                    ControlEndpoints, MembershipChange, MembershipError, MembershipIntent,
                };
                assert_eq!(
                    store
                        .prepare_membership(MembershipIntent {
                            operation_id: Uuid::new_v4(),
                            expected_revision: authority.membership,
                            change: MembershipChange::UpdateEndpoints {
                                identity: voters[old].subject.replication_identity(),
                                endpoints: ControlEndpoints::default(),
                                leaf_spki: None,
                            },
                        })
                        .await,
                    Err(MembershipError::PolicyRefused)
                );
            }
            let (mut new, refused) = partition
                .refuse_heartbeat(cut, live.transport, last_granted, admission, work)
                .await;
            if cut == Cut::Successive {
                partition.split(&[]);
                partition.old = new;
                partition.endpoint = addresses[new];
                partition.lane = &lanes[new];
                partition.authority = stores[new].leader_command_authority().await.unwrap();
                assert!(partition.authority.term > authority.term);
                assert_eq!(partition.authority.membership, authority.membership);
                let grant = partition
                    .renew_after_election(live.clock, refused, admission)
                    .await;
                live.deliver(grant).await;
                last_granted = refused;
                (new, _) = partition
                    .refuse_heartbeat(cut, live.transport, last_granted, admission, work)
                    .await;
            }
            live_successor = Some(new);
            last_granted
        },
    )
    .await;
    // For successive cuts the intermediate voter issued the final grant.
    // The original voter is eligible to lead again.
    let old = partition.old;
    let store = &stores[old];
    let authority = partition.authority;
    let command = renewal::prepare(renewed, &roster, admitted, authority).unwrap();
    let receipt = store
        .lookup_renewal_confirmation(authority.term, &command)
        .await
        .unwrap();
    let evidence = store
        .renewal_commit_evidence(receipt.applied)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.membership, authority.membership);
    assert_eq!(evidence.issuer, voters[old].subject.replication_identity());

    let new = match cut {
        Cut::WhileRunning | Cut::OneWay | Cut::Successive => {
            live_successor.expect("election during the active lease")
        }
        Cut::AfterDrain => partition.reject_stop(&first, admitted).await,
    };
    eprintln!("four-voter successor {new} replaces {old}");
    assert_ne!(new, old);
    let successor = &stores[new];
    let elected = successor.leader_command_authority().await.unwrap();
    assert!(elected.term > authority.term);
    assert_eq!(elected.membership, authority.membership);
    let refused = store
        .sign_renewal(&receipt, |_, _| panic!("isolated leader reached signing"))
        .await
        .unwrap_err();
    use canaveral_store::replication::RenewalError;
    // A follower fails the local term check. A voter that still believes
    // it leads reaches the quorum read, which cannot complete.
    assert_eq!(
        refused,
        match cut {
            Cut::OneWay => RenewalError::ConfirmationUnavailable,
            Cut::WhileRunning | Cut::Successive | Cut::AfterDrain => RenewalError::Unavailable,
        }
    );
    assert_eq!(admission_for_run(successor, &first).await, Some(admitted));
    assert_eq!(
        unassign(successor, voters[new].subject.actor(), source.subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    drop(
        connect_heartbeat(
            addresses[new],
            &voters[new].ca.certificate,
            (&source.key, &issued),
        )
        .await,
    );
    source.state = MemberState::vm_lab(addresses[new], issued.clone(), &checkpoint);
    source.report(&first).await.unwrap();
    assert_eq!(admission_for_run(successor, &first).await, None);
    let destination = VmClient {
        key: other_key,
        subject: other.subject,
        state: MemberState::vm_lab(addresses[new], other, &checkpoint),
    };
    let replacement = move_stopped(successor, &source, &destination, work, revision).await;
    let (second, next, current, _) =
        supervise(successor, &destination, &checkpoint, replacement, false).await;
    assert_eq!(first.execution.workload_id, second.execution.workload_id);
    assert_ne!(
        first.execution.execution_generation,
        second.execution.execution_generation
    );
    let command = renewal::prepare(next, &roster, current, elected).unwrap();
    let confirmed = successor
        .lookup_renewal_confirmation(elected.term, &command)
        .await
        .unwrap();
    let evidence = successor
        .renewal_commit_evidence(confirmed.applied)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.membership, authority.membership);
    assert_eq!(evidence.issuer, voters[new].subject.replication_identity());
    assert!(confirmed.applied.index > receipt.applied.index);
    if cut != Cut::OneWay {
        assert!(store.health().await.unwrap().last_applied.unwrap() < confirmed.applied.index);
    }
    source.report(&first).await.unwrap();
    assert!(source.authorize(first_claim).await.is_err());
    assert_eq!(admission_for_run(successor, &first).await, None);
    assert_eq!(admission_for_run(successor, &second).await, Some(current));
    assert_eq!(
        successor
            .renewal_commit_evidence(confirmed.applied)
            .await
            .unwrap(),
        Some(evidence)
    );

    tokio::time::timeout(DEADLINE, async {
        loop {
            match successor.sign_renewal(&confirmed, |_, _| ()).await {
                Ok(()) => return,
                Err(RenewalError::MajorityContactStale) => wait_for_fixture_quorum(successor).await,
                Err(error) => panic!("successor could not sign the confirmed heartbeat: {error:?}"),
            }
        }
    })
    .await
    .expect("successor did not sign the confirmed heartbeat within the fixture deadline");

    partition.split(&[]);
    tokio::time::timeout(2 * DEADLINE, async {
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        while store.health().await.unwrap().last_applied.unwrap() < confirmed.applied.index {
            tick.tick().await;
        }
    })
    .await
    .expect("former leader did not apply the replacement renewal");
    for replica in &stores {
        assert_eq!(admission_for_run(replica, &first).await, None);
        assert_eq!(admission_for_run(replica, &second).await, Some(current));
        assert_eq!(control_proof::current(replica).await.unwrap(), checkpoint);
    }
    assert_eq!(
        store
            .renewal_commit_evidence(receipt.applied)
            .await
            .unwrap(),
        None
    );
    destination.report(&second).await.unwrap();
    for replica in &stores {
        assert_eq!(admission_for_run(replica, &second).await, None);
    }
    stop_four_voter_lab(listeners, stores).await;
}

async fn stop_four_voter_lab(listeners: Vec<VmListener>, stores: Vec<Arc<SqliteStore>>) {
    for (stop, server) in listeners {
        stop.send(()).unwrap();
        server.await.unwrap();
    }
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
