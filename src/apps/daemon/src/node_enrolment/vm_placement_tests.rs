use super::*;
use crate::node_enrolment::{first_placement::VmClaim, member};
use canaveral_supervisor::{BootClock, Timing, TimingLimits};
use canaveral_vm::{
    testing::MemoryDriver, Architecture, Boot, BootDisk, Driver, Network, VmSpec, VmState,
};
use canaverald::{
    compute::protected::ProtectedVmHost,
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
            let (run, admitted) = owner
                .launch_with_renewal(&mut binding, work, &trust, |heartbeat| {
                    request.send(heartbeat).unwrap();
                    authorization.recv_timeout(4 * DEADLINE).ok()
                })
                .unwrap();
            let exit = owner.drive_renewals(&mut binding, work, &admitted, &trust, inbox);
            let _ = done.send((exit, run));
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
    let ((exit, run), next) = progress.expect("VM supervisor failed to reach renewal or expiry");
    runner.join().unwrap().unwrap();
    exit.attachment.unwrap();
    assert_eq!(exit.report.inventory.state(), VmState::Stopped);
    assert_eq!(run.generation, generation);
    let expiry = exit.report.protected_lease_expired.unwrap();
    assert_eq!(expiry.execution, generation);
    assert_eq!(expiry.due.0, next.request.sent.0 + LEASE_DURATION_NS);
    stop.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}
