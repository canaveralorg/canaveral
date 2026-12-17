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
        supervise(&store, &client, &checkpoint, work, false, async |_| {}).await;
    let generation = terminal.execution.execution_generation;
    let report = terminal.report;
    assert_eq!(report.exits, 1);
    // Exercise the local node command and its durable retirement. The
    // two-host test below sends the report over the placement connection.
    let authority = store.leader_command_authority().await.unwrap();
    let roster = roster_from_verified_checkpoint(&checkpoint).unwrap();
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
    options.gate = Arc::new(ControlRenewalGate::new(OrdinaryRenewal::FixedEpoch));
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
            directory.path(),
            boot,
            timing,
            Duration::from_secs(2),
        )
        .unwrap(),
    );
    let trust = HostRenewalTrust::from_verified_checkpoint(&checkpoint).unwrap();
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
    let trust = HostRenewalTrust::from_verified_checkpoint(&checkpoint).unwrap();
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
    before_expiry: impl AsyncFnOnce(Heartbeat),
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
            directory.path(),
            boot,
            timing,
            Duration::from_secs(2),
        )
        .unwrap(),
    );
    let trust = HostRenewalTrust::from_verified_checkpoint(checkpoint).unwrap();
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
    let placement::Reply::Authority { grant } = contact(claim).await.unwrap() else {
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
    let placement::Reply::Authority { grant: second } = contact(retry).await.unwrap() else {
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
    release.send((admission, verified)).unwrap();
    let progress = tokio::time::timeout(2 * DEADLINE, async {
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
        assert!(advance > 0 && advance < LEASE_DURATION_NS);
        driver.advance(Duration::from_nanos(advance));
        let next = transport.record_request(None).await.unwrap().unwrap();
        let reply = member::submit_heartbeat(
            state,
            key,
            next,
            Some(&clock),
            &mut member::HeartbeatWorker::default(),
        )
        .await
        .unwrap();
        let Message::Grant(renewal) = reply.message() else {
            panic!("renewal refused")
        };
        assert_eq!(renewal.heartbeat, next);
        transport.deliver(reply).await;
        // A FIFO barrier ensures that the binding consumed the signed grant.
        transport.record_request(None).await.unwrap().unwrap();
        driver.advance(Duration::from_nanos(LEASE_DURATION_NS - advance));
        // Only the owning binding can see Running and issue another request.
        let renewed = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(renewed.execution, heartbeat.execution);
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
        before_expiry(renewed).await;
        drop(transport);
        driver.advance(Duration::from_nanos(advance));
        (completion.await.unwrap(), next)
    })
    .await;
    if progress.is_err() {
        driver.advance(Duration::from_nanos(2 * LEASE_DURATION_NS));
    }
    let ((exit, run, stopped), next) =
        progress.expect("VM supervisor failed to reach renewal or expiry");
    runner.join().unwrap().unwrap();
    exit.attachment.unwrap();
    assert_eq!(exit.report.inventory.state(), VmState::Stopped);
    assert_eq!(run.generation, generation);
    assert!(
        exit.report.inventory.last_execution_by().is_some(),
        "missing generation-matched halt proof"
    );
    let expiry = exit.report.protected_lease_expired.unwrap();
    assert_eq!(expiry.execution, generation);
    assert_eq!(expiry.due.0, next.request.sent.0 + LEASE_DURATION_NS);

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
    let View::LeaseAdmission(value) = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: stop.execution.execution_generation,
            },
        })
        .await
        .unwrap()
        .unwrap()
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
        supervise(&store, &source, &checkpoint, work, true, async |_| {}).await;
    let authority = store.leader_command_authority().await.unwrap();
    let roster = roster_from_verified_checkpoint(&checkpoint).unwrap();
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
    let (second, renewed, current, _) = supervise(
        &store,
        &destination,
        &checkpoint,
        replacement,
        false,
        async |_| {},
    )
    .await;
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

#[tokio::test]
async fn four_voters_move_a_drained_vm_across_an_election_and_catch_up_the_old_leader() {
    use super::super::renewal_replication_tests::{
        connect_heartbeat, elected, four_vm_voters, CLUSTER,
    };
    let _cluster = CLUSTER.lock().await;
    let (mut voters, stores, network, operator) = four_vm_voters().await;
    let old = elected(&voters, &stores, None).await;
    let checkpoint = control_proof::current(&stores[old]).await.unwrap();
    let roster = roster_from_verified_checkpoint(&checkpoint).unwrap();
    let store = &stores[old];
    let mut changed =
        std::array::from_fn::<_, 6, _>(|_| roster_from_verified_checkpoint(&checkpoint).unwrap());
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
    let work = place_host_vm(store, operator, issued.subject, 0)
        .await
        .work();
    let (other_key, other) = peers.next().unwrap();
    let revision = ensure_vm_capacity(store, operator, other.subject).await;
    let mut listeners = Vec::new();
    let mut addresses = Vec::new();
    for (store, voter) in stores.iter().zip(&mut voters) {
        let lane = renewal::Lane::for_fixed_roster(store).await.unwrap();
        assert!(lane.permits_placement(&roster, LeaseBinding::Vm));
        for different in &changed {
            assert!(!lane.permits_placement(different, LeaseBinding::Vm));
        }
        assert!(!lane.permits_placement(
            &roster,
            LeaseBinding::Container {
                work,
                launch: Fingerprint::of(b"container"),
            },
        ));
        let listener = voter.listener.take().unwrap();
        addresses.push(listener.local_addr().unwrap());
        listeners.push(serve_renewal_listener(
            listener,
            store.clone(),
            voter.directory.path().to_owned(),
            Arc::new(lane),
        ));
    }
    let mut source = VmClient {
        key,
        subject: issued.subject,
        state: MemberState::vm_lab(addresses[old], issued.clone(), &checkpoint),
    };
    // Let every listener finish its identity setup before measuring any
    // changes to the applied log. All four must accept this host over TLS.
    for (address, voter) in addresses.iter().zip(&voters) {
        drop(connect_heartbeat(*address, &voter.ca.certificate, (&source.key, &issued)).await);
    }
    let authority = store.leader_command_authority().await.unwrap();
    let refuse_through_one_way_split = async |request: Heartbeat| {
        use super::super::renewal_replication_tests::send_heartbeat;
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
        let mut stream = connect_heartbeat(
            addresses[old],
            &voters[old].ca.certificate,
            (&source.key, &issued),
        )
        .await;
        let leader = voters[old].subject.node_id;
        let followers = voters
            .iter()
            .map(|voter| voter.subject.node_id)
            .filter(|&id| id != leader);
        for id in followers.clone() {
            network.cut(id, leader, true);
        }
        let attempt = renewal::Attempt::new(authority.term, false);
        send_heartbeat(&mut stream, request, Some(attempt)).await;
        let reply = read_frame::<Reply>(&mut stream, REPLY_LIMIT).await.unwrap();
        for id in followers {
            network.cut(id, leader, false);
        }
        assert!(matches!(
            reply,
            Reply::RenewalRefused {
                reason: renewal::Refused::Unavailable,
                ..
            } | Reply::Rejected {
                code: ErrorCode::Unavailable
            }
        ));
    };
    let (first, renewed, admitted, first_claim) = supervise(
        store,
        &source,
        &checkpoint,
        work,
        true,
        refuse_through_one_way_split,
    )
    .await;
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

    // A confirmed halt is local evidence only. Two voters cannot commit
    // the report. Keep both host connections outside the Raft partition.
    let pair = (old + 1) % stores.len();
    let split = |left: &[usize]| {
        for (i, a) in voters.iter().enumerate() {
            for (j, b) in voters.iter().enumerate() {
                if i != j {
                    network.cut(
                        a.subject.node_id,
                        b.subject.node_id,
                        left.contains(&i) != left.contains(&j),
                    );
                }
            }
        }
    };
    let before = store.leader_barrier().await.unwrap().through.index;
    for replica in &stores {
        assert_eq!(admission_for_run(replica, &first).await, Some(admitted));
        assert_eq!(replica.health().await.unwrap().last_applied, Some(before));
    }
    // A partition can prevent a new handshake as the listener refreshes
    // its TLS snapshot. Require a reply to the frame on an existing stream.
    let mut stream = connect_heartbeat(
        addresses[old],
        &voters[old].ca.certificate,
        (&source.key, &issued),
    )
    .await;
    eprintln!("four-voter split: original leader {old}, partner {pair}");
    split(&[old, pair]);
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
    for replica in &stores {
        assert_eq!(replica.health().await.unwrap().last_applied, Some(before));
    }

    // The other three can elect a successor and process the exact same
    // terminal report. The former leader remains disconnected.
    split(&[old]);
    let new = elected(&voters, &stores, Some(old)).await;
    eprintln!("four-voter successor {new} replaces {old}");
    assert_ne!(new, old);
    let successor = &stores[new];
    let elected = successor.leader_command_authority().await.unwrap();
    assert!(elected.term > authority.term);
    assert_eq!(elected.membership, authority.membership);
    assert!(store
        .sign_renewal(&receipt, |_, _| panic!("isolated leader reached signing"))
        .await
        .is_err());
    assert_eq!(admission_for_run(successor, &first).await, Some(admitted));
    assert_eq!(
        unassign(successor, voters[new].subject.actor(), source.subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    // A listener drops its TLS snapshot when a partition prevents a
    // linearizable read. Wait for its refresh before sending the retry.
    drop(
        connect_heartbeat(
            addresses[new],
            &voters[new].ca.certificate,
            (&source.key, &issued),
        )
        .await,
    );
    source.state = MemberState::vm_lab(addresses[new], issued, &checkpoint);
    source.report(&first).await.unwrap();
    assert_eq!(admission_for_run(successor, &first).await, None);
    let destination = VmClient {
        key: other_key,
        subject: other.subject,
        state: MemberState::vm_lab(addresses[new], other, &checkpoint),
    };
    let replacement = move_stopped(successor, &source, &destination, work, revision).await;
    let (second, next, current, _) = supervise(
        successor,
        &destination,
        &checkpoint,
        replacement,
        false,
        async |_| {},
    )
    .await;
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
    assert!(store.health().await.unwrap().last_applied.unwrap() < confirmed.applied.index);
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
    successor.sign_renewal(&confirmed, |_, _| ()).await.unwrap();

    split(&[]);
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
