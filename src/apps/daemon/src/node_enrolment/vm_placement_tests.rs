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
    reserved_vm_over_mtls(false).await;
}

#[tokio::test]
async fn a_lost_vm_start_grant_can_be_abandoned_after_supervisor_restart() {
    reserved_vm_over_mtls(true).await;
}

async fn reserved_vm_over_mtls(lose_grant: bool) {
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
    let lane = Arc::new(renewal::Lane::for_single_voter(&store).await.unwrap());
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
    let instance = driver.list().unwrap().pop().unwrap().instance;
    let (transport, inbox) = HostHeartbeats::channel();
    let (request, challenge) = tokio::sync::oneshot::channel();
    let (release, authorization) = std::sync::mpsc::sync_channel(1);
    let (done, completion) = tokio::sync::oneshot::channel();
    let owner = host.clone();
    let runner = host
        .spawn(driver.clone(), work, move |mut binding| {
            let started = owner.launch_with_renewal(&mut binding, work, &trust, |heartbeat| {
                request.send(heartbeat).unwrap();
                authorization.recv_timeout(4 * DEADLINE).ok()
            });
            if lose_grant {
                assert!(matches!(started, Err(ProtectedRefusal::Supervisor(None))));
                return;
            }
            let (run, admitted) = started.unwrap();
            let exit = owner.drive_renewals(&mut binding, work, &admitted, &trust, inbox);
            let stopped = owner
                .confirmed_stop(&binding, work, &admitted, None)
                .unwrap();
            let report = stopped.as_ref().expect("confirmed VM stop");
            assert_eq!(report.exits, 1);
            assert_eq!(
                owner
                    .confirmed_stop(&binding, work, &admitted, Some(report))
                    .unwrap()
                    .unwrap()
                    .exits,
                report.exits
            );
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
    let contact = async |claim: VmClaim| {
        let (probe, _unused) = mesh::probe_channel();
        member::contact_placement(
            &state,
            &key,
            placement::Request::AuthorizeVm {
                claim: Box::new(claim),
            },
            probe,
        )
        .await
    };
    let mut missing_boot = claim;
    missing_boot.heartbeat.request.origin.boot = Uuid::nil();
    let mut missing_supervisor = claim;
    missing_supervisor.heartbeat.request.origin.supervisor = 0;
    let mut invalid_replica = claim;
    invalid_replica.work.replica = 1;
    let mut stale = claim;
    stale.work.permit.reservation_revision = Some(work.permit.reservation_revision.unwrap() + 1);
    for invalid in [missing_boot, missing_supervisor, invalid_replica, stale] {
        assert!(matches!(
            contact(invalid).await,
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
    }
    let placement::Reply::Authority { grant } = contact(claim).await.unwrap() else {
        panic!("no VM authority")
    };
    let (admission, verified) = grant
        .verified_vm(claim, subject, subject.actor(), &checkpoint)
        .unwrap();
    let mut issuer = subject.actor();
    issuer.node_id = Uuid::new_v4();
    assert!(grant
        .verified_vm(claim, subject, issuer, &checkpoint)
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
            .verified_vm(retry, subject, subject.actor(), &checkpoint)
            .unwrap()
            .0,
        admission
    );
    assert!(second
        .verified_vm(claim, subject, subject.actor(), &checkpoint)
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
        .verified_vm(other, subject, subject.actor(), &checkpoint)
        .is_err());
    assert!(contact(other).await.is_err());
    if lose_grant {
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
            let (probe, _) = mesh::probe_channel();
            member::contact_placement(
                &state,
                &key,
                placement::Request::AbandonVmStart {
                    nonce: Uuid::new_v4(),
                    work,
                    heartbeat: Box::new(heartbeat),
                },
                probe,
            )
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
        assert!(contact(claim).await.is_err());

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
            contact(other).await.unwrap(),
            placement::Reply::Authority { .. }
        ));
        stop.send(()).unwrap();
        server.await.unwrap();
        return;
    }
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
            &state,
            &key,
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

    // Exercise the existing authenticated node command locally. Transport
    // of VM reports from a remote host is a separate integration.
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
    let report = stopped.expect("the supervisor must confirm this generation's halt");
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
    assert!(contact(retry).await.is_err());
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
