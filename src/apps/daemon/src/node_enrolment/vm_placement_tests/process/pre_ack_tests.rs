//! A maintenance offer whose last acknowledgement never arrives (D118, phase
//! 1 item 10), on the renewal harness's separate supervisor process.
//!
//! Three processes take part. Control holds the replicated store and the
//! renewal listener. The supervisor owns the driver, the durable record and
//! the watchdog. A relay process carries every frame between them, standing
//! in for the host daemon's channel to the controller. The supervisor renews
//! once, then durably prepares the deadline of a real committed offer that
//! also names a second enrolled host. Control counts this host's
//! acknowledgement. With the second one missing the client declines to
//! propose activation. Control kills the relay with `SIGKILL`. The offer
//! never activates. The supervisor must keep the ordinary deadline in its
//! durable record and its watchdog arm, the driver's own watchdog must halt
//! the run at that deadline, and the supervisor must confirm the expiry and
//! an empty scope before Control can release the reservation.
//!
//! Stand-ins: the maintenance clock bound is a test value, not a qualified
//! host value. The supervisor calls its binding's maintenance operations
//! directly, as the session run loop does, without the session worker, its
//! socket or its gate. The relay copies bytes, so it neither authenticates
//! nor rebuilds the offer as the host daemon's client would. No supervisor
//! runs for the second host: its challenge is a fresh UUID. The confirmed
//! stop report reaches Control through a private file after the supervisor
//! exits, because the relay that would carry it is gone.
//!
//! The [`extension`](super::extension) tests reuse these three processes and
//! every step up to the preparation with [`Scenario::Activated`]: the offer
//! names only this host, so the same acknowledgement completes it and the
//! store commits the activation before the relay dies.

use super::*;
use crate::node_enrolment::supervisor::sessions::maintenance::{log_id, Activation, Offer};
use canaveral_store::replication::{
    AuthenticatedMaintenanceAcknowledgement, MaintenanceAcknowledgement,
    MaintenanceAcknowledgements, MaintenanceHostRequests, MaintenanceProposal,
};
use canaveral_supervisor::{
    MaintenanceClockBound, MaintenanceConfirmation, MaintenanceRequest, PreparedMaintenance,
    SolicitationId, Store as _, VerifiedMaintenanceActivation, VerifiedMaintenanceOffer,
};
use std::os::unix::process::ExitStatusExt;
use tokio::net::UnixListener;
use tokio::time::timeout;

const ROLE: &str = "CNV_TEST_PRE_ACK_ROLE";
const CONTROL: &str = "CNV_TEST_PRE_ACK_CONTROL";
const REPORTS: &str = "CNV_TEST_PRE_ACK_REPORTS";
const STOP: &str = "stop.json";
const SECOND: u64 = 1_000_000_000;
/// A test-only maintenance bound. It is not a qualified host value.
const BOUND: MaintenanceClockBound =
    MaintenanceClockBound::qualified(SECOND, canaveral_domain::MAX_MAINTENANCE_DURATION_NS);
/// Far beyond the ordinary lease, so the prepared deadline would extend it.
const DURATION: u64 = 600 * SECOND;
/// A test-only extension: 30 seconds past the 90-second ordinary lease,
/// measured from the maintenance request. Less the bound's one second, its
/// deadline still falls well past the renewed lease's completion bound, and
/// a native run waits it out in real time.
const EXTENSION: u64 = 120 * SECOND;

/// What follows the supervisor's durable preparation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Scenario {
    /// The offer also names a second host, which never acknowledges. The
    /// relay dies before any activation.
    Unacknowledged,
    /// The offer names only this host. Its acknowledgement completes the
    /// offer, the store commits the activation, the supervisor installs it on
    /// a solicitation, and only then does the relay die.
    Activated,
    /// As [`Activated`](Self::Activated), but the relay survives. After the
    /// installed confirmation Control's lone voter and renewal listener go
    /// down, and stay down past the ordinary completion bound while the same
    /// execution keeps running. The same database reopens in a new term, a
    /// new listener takes a fresh ordinary renewal over mTLS, and the renewed
    /// deadline lies beyond the maintenance one.
    Restarted,
}

/// Control's word to the supervisor on the surviving channel of
/// [`Scenario::Restarted`].
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Phase {
    /// The voter and the listener are down.
    Down,
    /// The supervisor kept the execution running through the outage.
    Alive,
}

impl Scenario {
    fn duration_ns(self) -> u64 {
        match self {
            Self::Unacknowledged => DURATION,
            Self::Activated | Self::Restarted => EXTENSION,
        }
    }

    /// How long Control waits for the supervisor's exit after the relay dies:
    /// the deadline the watchdog carries then, before the completion window.
    fn hold(self) -> Duration {
        match self {
            Self::Unacknowledged => LEASE,
            Self::Activated => Duration::from_nanos(EXTENSION),
            // The ordinary window, then the renewed lease, run out in turn.
            Self::Restarted => LEASE * 2 + Duration::from_secs(10),
        }
    }
}

#[test]
fn separate_supervisor_keeps_its_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement(
) {
    exercise::<Portable>(
        module_path!(),
        "separate_supervisor_keeps_its_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement",
        false,
        Scenario::Unacknowledged,
    );
}

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Linux KVM host and pinned stateless guest"]
fn real_kvm_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement() {
    exercise::<super::kvm::Kvm>(
        module_path!(),
        "real_kvm_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement",
        true,
        Scenario::Unacknowledged,
    );
}

/// Run `case`, a test in `module` that calls this with the same arguments,
/// as Control, then again in each child process in its role.
pub(super) fn exercise<G: Guest>(module: &str, case: &str, native: bool, scenario: Scenario) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    match std::env::var(ROLE).as_deref() {
        Ok("supervisor") => return supervisor::<G>(&rt, scenario),
        Ok("relay") => return relay(&rt),
        Ok(role) => panic!("unknown role {role}"),
        Err(_) => {}
    }
    rt.block_on(async {
        use std::os::unix::fs::PermissionsExt;
        let private = tempfile::Builder::new()
            .prefix("cvl-ack-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let path = private.path().join("control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let module = module.split_once("::").unwrap().1;
        let spawn = |role: &str, stdin: UnixStream| {
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command.args([
                "--exact",
                &format!("{module}::{case}"),
                "--nocapture",
                "--test-threads=1",
            ]);
            if native {
                command.arg("--ignored");
            }
            command
                .env(ROLE, role)
                .env(CONTROL, &path)
                .env(REPORTS, private.path())
                .stdin(Stdio::from(OwnedFd::from(stdin.into_std().unwrap())))
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        // Each child inherits only its end of this pair. Control holds
        // neither, so the relay's exit is the end of the supervisor's channel.
        let (toward_relay, toward_supervisor) = UnixStream::pair().unwrap();
        let mut supervisor = spawn("supervisor", toward_supervisor);
        let mut relay = spawn("relay", toward_relay);
        let (mut channel, _) = timeout(SETUP, listener.accept())
            .await
            .expect("the relay did not connect")
            .unwrap();
        drop(listener);
        assert_eq!(
            channel.peer_cred().unwrap().pid().map(|pid| pid as u32),
            relay.id(),
            "the control socket's peer is not the relay"
        );
        use futures_util::FutureExt;
        let budget = SETUP + LEASE + scenario.hold() + CLEANUP + DEADLINE * 4;
        let result = std::panic::AssertUnwindSafe(timeout(
            budget,
            Box::pin(control(
                &mut channel,
                &mut relay,
                &mut supervisor,
                private.path(),
                scenario,
            )),
        ))
        .catch_unwind()
        .await;
        drop(channel);
        // Keep the supervisor alive for scoped cleanup if Control failed.
        let _ = relay.start_kill();
        let _ = relay.wait().await;
        let status = timeout(scenario.hold() + CLEANUP, supervisor.wait())
            .await
            .expect("supervisor did not exit")
            .unwrap();
        result
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            .unwrap_or_else(|_| panic!("{scenario:?} maintenance process test timed out"));
        assert!(status.success(), "supervisor process failed: {status}");
    });
}

/// Carry frames both ways until Control kills this process.
fn relay(rt: &Runtime) {
    let mut supervisor = inherited(rt);
    let path = std::env::var_os(CONTROL).expect("missing control socket");
    rt.block_on(async {
        let mut control = timeout(SETUP, UnixStream::connect(path))
            .await
            .expect("Control did not accept the relay")
            .unwrap();
        let _ = tokio::io::copy_bidirectional(&mut supervisor, &mut control).await;
    });
}

fn supervisor<G: Guest>(rt: &Runtime, scenario: Scenario) {
    let mut channel = inherited(rt);
    let setup: Setup = rt.block_on(async {
        timeout(SETUP, read_frame(&mut channel, REPLY_LIMIT))
            .await
            .expect("Control setup timed out")
            .unwrap()
    });
    let trust = HostRenewalTrust::from_verified_checkpoint(
        &setup.checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let stop = run::<G>(rt, &mut channel, setup, trust, scenario);
    // The relay is gone. Leave the confirmed report for Control, which reads
    // it only after this process exits.
    use std::io::Write;
    let reports = std::path::PathBuf::from(std::env::var_os(REPORTS).unwrap());
    let mut file = tempfile::NamedTempFile::new_in(&reports).unwrap();
    serde_json::to_writer(&mut file, &stop).unwrap();
    file.flush().unwrap();
    file.as_file().sync_all().unwrap();
    file.persist_noclobber(reports.join(STOP)).unwrap();
    std::fs::File::open(&reports).unwrap().sync_all().unwrap();
}

/// The socket this process inherited as standard input, kept out of every
/// process it starts.
fn inherited(rt: &Runtime) -> UnixStream {
    let stdin = std::io::stdin();
    rustix::io::fcntl_setfd(stdin.as_fd(), rustix::io::FdFlags::CLOEXEC).unwrap();
    let fd = rustix::io::fcntl_dupfd_cloexec(stdin.as_fd(), 3).unwrap();
    let _entered = rt.enter();
    UnixStream::from_std(Socket::from(fd)).unwrap()
}

async fn control(
    channel: &mut UnixStream,
    relay: &mut tokio::process::Child,
    supervisor: &mut tokio::process::Child,
    reports: &Path,
    scenario: Scenario,
) {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        operator,
        checkpoint,
        subject: control,
        transport,
        ..
    } = RenewalFixture::start_with_policy(
        CompactionOptions::default(),
        None,
        false,
        canaverald::LossBootstrap {
            lab_timing: false,
            failover: true,
        },
    )
    .await;
    // An offer needs this epoch's committed VM dispatch capability.
    assert!(store.enable_vm_dispatch().await.unwrap());
    let endpoint = listener.local_addr().unwrap();
    let hosts = match scenario {
        Scenario::Unacknowledged => 2,
        Scenario::Activated | Scenario::Restarted => 1,
    };
    let mut enrolled = enrol_vm_hosts(&store, operator, &authority, directory.path(), hosts)
        .await
        .into_iter();
    let (key, issued) = enrolled.next().unwrap();
    // A second host is enrolled and active but runs no supervisor here.
    let absent = enrolled.next().map(|(_, absent)| absent.subject.actor());
    assert_eq!(absent.is_some(), scenario == Scenario::Unacknowledged);
    let subject = issued.subject;
    assert_ne!(subject, control);
    let work = place_host_vm(&store, operator, subject, 0).await.work();
    let client = VmClient {
        key,
        subject,
        state: MemberState::placement_fixture(
            endpoint,
            authority.certificate.clone(),
            issued.clone(),
        )
        .with_placement_checkpoint(checkpoint.clone()),
    };
    let lane = Arc::new(renewal::Lane::for_fixed_roster(&store).await.unwrap());
    let (mut stop, mut server) =
        serve_renewal_listener(listener, store.clone(), directory.path().to_owned(), lane);
    let mut store = store;
    let controller = control.actor();

    // Admit and renew the execution as the renewal harness does.
    send(
        channel,
        &Setup {
            work,
            subject,
            controller,
            checkpoint: checkpoint.clone(),
        },
    )
    .await;
    let claim: VmClaim = read_frame(channel, REQUEST_LIMIT).await.unwrap();
    assert_eq!(claim.work, work);
    let reply = client.authorize_with_quorum(&store, claim).await;
    send(channel, &reply).await;
    let next: Heartbeat = read_frame(channel, REQUEST_LIMIT).await.unwrap();
    assert_eq!(next.execution, claim.heartbeat.execution);
    assert!(next.request.sent > claim.heartbeat.request.sent);
    let grant = renew_over_mtls(
        endpoint,
        &authority.certificate,
        (&client.key, &issued),
        next,
        None,
    )
    .await;
    send(channel, &grant).await;

    // The store commits one offer naming this host's request and, before
    // the last acknowledgement, a second host's challenge.
    let request: MaintenanceRequest = read_frame(channel, REQUEST_LIMIT).await.unwrap();
    assert_eq!(request.execution, next.execution);
    assert_eq!(request.origin, next.request.origin);
    let host = subject.actor();
    let leader = store.leader_command_authority().await.unwrap();
    let mut hosts = vec![MaintenanceHostRequests {
        host,
        challenges: vec![request.id],
    }];
    hosts.extend(absent.map(|other| MaintenanceHostRequests {
        host: other,
        challenges: vec![Uuid::new_v4()],
    }));
    let committed = store
        .commit_maintenance_offer(
            leader,
            MaintenanceProposal {
                hosts,
                duration_ns: scenario.duration_ns(),
            },
        )
        .await
        .unwrap()
        .expect("the store refused the offer");
    let offer = Offer::from_committed(&committed, host, request).unwrap();
    assert_eq!(offer.challenges, [request.id]);
    send(channel, &offer).await;

    // This host's acknowledgement is counted.
    let prepared: PreparedMaintenance = read_frame(channel, REQUEST_LIMIT).await.unwrap();
    assert_eq!(prepared.position, log_id(committed.position));
    assert_eq!(prepared.request, request);
    let mut acknowledgements = MaintenanceAcknowledgements::new(committed.clone());
    assert_eq!(
        acknowledgements.record(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
            host,
            MaintenanceAcknowledgement {
                host,
                offer: committed.position,
                challenges: vec![prepared.request.id],
            },
        )),
        Ok(true)
    );
    let activation = match absent {
        // It is not the last one, so nothing is proposed.
        Some(other) => {
            assert_eq!(acknowledgements.missing(), [other]);
            assert!(store
                .commit_maintenance_activation(leader, &acknowledgements)
                .await
                .unwrap()
                .is_none());
            None
        }
        // It is the only one: the store commits the activation, and the
        // supervisor installs it as the reply to one solicitation.
        None => {
            assert!(acknowledgements.complete());
            let activation = store
                .commit_maintenance_activation(leader, &acknowledgements)
                .await
                .unwrap()
                .expect("the store refused the activation");
            assert_eq!(activation.offer, committed.position);
            assert_eq!(
                store.applied_maintenance_activations().await.unwrap(),
                std::slice::from_ref(&activation)
            );
            let relayed = Activation::from_committed(&activation, offer.clone()).unwrap();
            let solicitation = SolicitationId::new(Uuid::new_v4()).unwrap();
            send(channel, &(relayed, solicitation)).await;
            let confirmation: MaintenanceConfirmation =
                read_frame(channel, REQUEST_LIMIT).await.unwrap();
            assert_eq!(confirmation.solicitation, solicitation);
            assert_eq!(confirmation.execution, request.execution);
            assert_eq!(confirmation.origin, request.origin);
            let installed = confirmation.installed;
            assert_eq!(installed.offer, log_id(committed.position));
            assert_eq!(installed.activation, log_id(activation.position));
            assert_eq!(installed.request, request.id);
            assert_eq!(installed.challenges, prepared.challenges);
            assert_eq!(installed.deadline, prepared.deadline);
            Some(activation)
        }
    };
    let activations: Vec<_> = activation.into_iter().collect();
    let generation = renewal::execution(next).execution_generation;
    let mut admitted = None;

    if scenario == Scenario::Restarted {
        // The one admission of this execution, and the term that signed.
        admitted = Some(
            admission_for_execution(&store, generation)
                .await
                .expect("the execution has no committed admission"),
        );
        let old = leader.term;
        // Test fault: stop the listener, then close the lone voter's store
        // cleanly. No shutdown clearance is asked for, and no gate changes.
        stop.send(()).unwrap();
        server.await.unwrap();
        let marker = stop_voter(store).await;
        send(channel, &Phase::Down).await;
        // The supervisor stays up past the ordinary completion bound with
        // Control down, and says so.
        let phase: Phase = read_frame(channel, REQUEST_LIMIT).await.unwrap();
        assert_eq!(phase, Phase::Alive);
        // The same database, identity and keys, with a new leader term.
        store = reopen_voter(directory.path(), marker, transport).await;
        wait_for_fixture_quorum(&store).await;
        let reopened = store.leader_command_authority().await.unwrap();
        assert!(reopened.term > old, "the reopened voter kept its old term");
        assert_eq!(
            admission_for_execution(&store, generation).await,
            admitted,
            "the restart changed the admission"
        );
        assert_eq!(
            store.applied_maintenance_activations().await.unwrap(),
            activations
        );
        let lane = Arc::new(renewal::Lane::for_fixed_roster(&store).await.unwrap());
        (stop, server) = serve_renewal_listener(
            TcpListener::bind(endpoint).await.unwrap(),
            store.clone(),
            directory.path().to_owned(),
            lane,
        );
        // The supervisor's fresh request: the same execution, after the
        // ordinary window, over the real mTLS path.
        let again: Heartbeat = read_frame(channel, REQUEST_LIMIT).await.unwrap();
        assert_eq!(again.execution, next.execution);
        assert_eq!(again.request.origin, next.request.origin);
        assert!(again.request.sent > next.request.sent);
        let grant = renew_over_mtls(
            endpoint,
            &authority.certificate,
            (&client.key, &issued),
            again,
            Some(old),
        )
        .await;
        let Reply::Renewal {
            envelope,
            signature,
        } = &grant
        else {
            panic!("no renewal after the restart")
        };
        let roster = roster_from_verified_checkpoint(
            &checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let verified = VerifiedEnvelope::verify(
            &STANDARD.decode(envelope).unwrap(),
            &STANDARD.decode(signature).unwrap(),
            &roster,
        )
        .unwrap();
        let Message::Grant(signed) = verified.message() else {
            panic!("the renewal is not a grant")
        };
        assert_eq!(signed.heartbeat, again);
        assert_eq!(signed.issuer, control.node_id);
        assert!(signed.renewal.term > old);
        send(channel, &grant).await;
    } else {
        // The relay dies, before the last acknowledgement or after the
        // installation: nothing more crosses, and Control sends nothing more.
        assert!(
            relay.try_wait().unwrap().is_none(),
            "the relay exited before the crash"
        );
        relay.start_kill().unwrap();
        let killed = timeout(DEADLINE, relay.wait()).await.unwrap().unwrap();
        assert_eq!(
            killed.signal(),
            Some(libc::SIGKILL),
            "relay status {killed}"
        );
        let eof = timeout(DEADLINE, channel.read(&mut [0]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(eof, 0, "the control channel outlived the relay");
    }

    // No other activation exists, and the reservation stays held, until the
    // supervisor confirms the halt.
    assert_eq!(
        store.applied_maintenance_activations().await.unwrap(),
        activations
    );
    assert_eq!(
        unassign(&store, controller, subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    let status = timeout(scenario.hold() + CLEANUP, supervisor.wait())
        .await
        .expect("missing supervisor exit after the armed deadline and cleanup window")
        .unwrap();
    assert!(status.success(), "supervisor process failed: {status}");
    let report: placement::VmStop =
        serde_json::from_slice(&std::fs::read(reports.join(STOP)).unwrap()).unwrap();
    assert_eq!(report.work, work);
    assert_eq!(report.execution, renewal::execution(next));
    assert_eq!(
        report.report.stop_evidence,
        Some(StopEvidence::ExitConfirmed)
    );
    assert!(admission_for_run(&store, &report).await.is_some());
    if scenario == Scenario::Restarted {
        // Still the one admission, with no second one for this host.
        assert_eq!(admission_for_run(&store, &report).await, admitted);
    }
    assert_eq!(
        unassign(&store, controller, subject, work).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    client.report(&report).await.unwrap();
    assert_eq!(admission_for_run(&store, &report).await, None);
    assert!(matches!(
        unassign(&store, controller, subject, work).await,
        Applied::Recorded { .. }
    ));
    // The offer is still the applied one, with no other activation.
    assert_eq!(
        store.applied_maintenance_offer().await.unwrap(),
        Some(committed)
    );
    assert_eq!(
        store.applied_maintenance_activations().await.unwrap(),
        activations
    );
    stop.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

/// The renewal harness's supervisor, with a durable maintenance preparation
/// after the renewal and the loss of its channel before any activation, or,
/// for [`Scenario::Activated`], right after it installed one.
fn run<G: Guest>(
    rt: &Runtime,
    channel: &mut UnixStream,
    setup: Setup,
    trust: HostRenewalTrust,
    scenario: Scenario,
) -> placement::VmStop {
    use std::os::unix::fs::PermissionsExt;
    let Setup {
        work,
        subject,
        controller,
        checkpoint,
    } = setup;
    assert_eq!(work.node(), subject.actor());
    let root = tempfile::Builder::new()
        .prefix("cvl-vm-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let (guest, driver, spec) = G::setup(root.path(), subject.installation_id);
    let driver = Arc::new(driver);
    let boot = BootClock::open().unwrap().sample().unwrap().0;
    let timing = Timing::new(TimingLimits {
        fast_rate_ppm: 1_000_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 200_000_000,
        completion_host_ns: 2_000_000_000,
        lost_host_ns: 0,
        timer_quantum_ns: 1,
    })
    .unwrap();
    let host = ProtectedVmHost::new(
        subject.installation_id,
        subject.node_id,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        root.path(),
        boot,
        timing,
        DEADLINE,
    )
    .unwrap();
    // The supervisor's durable record, where `ProtectedVmHost` keeps it.
    let record = canaveral_supervisor::FileStore::new(
        root.path()
            .join("compute")
            .join("protected")
            .join(format!(
                "{}-{}",
                permanent_assignment(work.object, work.replica),
                work.permit.id
            ))
            .join("authority"),
    );
    let durable = || record.load().unwrap().deadline;
    // Keep ownership evidence on an interrupted launch or failed cleanup.
    // Removal is allowed only after the driver confirms an empty inventory.
    let root = root.keep();
    eprintln!("private supervisor fixture at {}", root.display());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        host.prepare_for_renewal(&*driver, work, &spec, &trust)
            .unwrap();
        host.supervise(driver.clone(), work, |binding| {
            let (run, admitted) = host
                .launch_with_renewal(binding, work, &trust, |heartbeat| {
                    let claim = VmClaim {
                        launch: None,
                        work,
                        heartbeat,
                        nonce: Uuid::new_v4(),
                        retry: false,
                    };
                    rt.block_on(send(channel, &claim));
                    let placement::Reply::Authority { grant } = rt.block_on(receive(channel))
                    else {
                        panic!("no placement authority")
                    };
                    Some(
                        grant
                            .verified_vm(claim, subject, controller, &checkpoint)
                            .unwrap(),
                    )
                })
                .unwrap();
            assert_eq!(run.generation, admitted.execution.execution_generation);
            let started = binding.report();
            assert_eq!(started.inventory.state(), VmState::Running);
            let first = started.inventory.armed().unwrap().deadline;
            guest.before_renewal(&driver, &run, first);
            binding
                .check_renewal_admission(admitted.required_revocation)
                .unwrap();
            let request = binding.renewal_client().record_request(None).unwrap();
            assert_eq!(renewal::execution(request), admitted.execution);
            rt.block_on(send(channel, &request));
            let Reply::Renewal {
                envelope,
                signature,
            } = rt.block_on(receive(channel))
            else {
                panic!("no renewal grant")
            };
            let renewed = timing
                .deadline(request.request.sent, LEASE_DURATION_NS)
                .unwrap();
            assert!(renewed.due > first.due);
            let accepted = rt.block_on(crate::node_enrolment::supervisor::forward_grant_fixture(
                root.join("renewal.sock"),
                &trust,
                crate::node_enrolment::supervisor::SignedRenewal {
                    envelope: STANDARD.decode(envelope).unwrap(),
                    signature: STANDARD.decode(signature).unwrap(),
                },
                |verified| binding.renewal_client().deliver(&verified),
            ));
            assert_eq!(accepted.outcome, Some(SupervisorOutcome::Accepted(renewed)));
            assert_eq!(accepted.report.inventory.armed().unwrap().deadline, renewed);
            assert_eq!(durable(), Some(renewed));

            // Collect a challenge and durably prepare the committed offer.
            let maintenance = binding
                .begin_maintenance()
                .unwrap()
                .expect("no maintenance request");
            assert_eq!(maintenance.execution, request.execution);
            assert_eq!(maintenance.origin, request.request.origin);
            rt.block_on(send(channel, &maintenance));
            let offer: Offer = rt.block_on(receive(channel));
            assert_eq!(offer.request, maintenance);
            assert_eq!(offer.host, subject.actor());
            assert_eq!(offer.duration_ns, scenario.duration_ns());
            let verified = |offer: &Offer| {
                VerifiedMaintenanceOffer::from_verified(
                    offer.position,
                    offer.host.node_id,
                    offer.host.incarnation,
                    &offer.challenges,
                    offer.request,
                    offer.duration_ns,
                )
                .unwrap()
            };
            let prepared = binding
                .prepare_maintenance(verified(&offer), Some(BOUND))
                .unwrap()
                .expect("the supervisor declined the offer");
            assert_eq!(prepared.request, maintenance);
            assert!(prepared.deadline.due > renewed.complete_by);
            // Preparation moves neither the arm nor the durable deadline.
            assert_eq!(
                binding.report().inventory.armed().unwrap().deadline,
                renewed
            );
            assert_eq!(durable(), Some(renewed));
            // A durable preparation keeps its request: no new challenge.
            assert_eq!(binding.begin_maintenance(), Ok(None));
            rt.block_on(send(channel, &prepared));

            // The deadline the watchdog must enforce once the relay is gone.
            let mut cutoff = match scenario {
                Scenario::Unacknowledged => renewed,
                Scenario::Activated | Scenario::Restarted => {
                    // Install the committed activation of the same offer as
                    // the reply to Control's solicitation.
                    let (activation, solicitation): (Activation, SolicitationId) =
                        rt.block_on(receive(channel));
                    assert_eq!(activation.offer, offer);
                    assert!(activation.position.term >= offer.position.term);
                    assert!(activation.position.index > offer.position.index);
                    let confirmation = binding
                        .install_maintenance(
                            VerifiedMaintenanceActivation::from_verified(
                                activation.position,
                                verified(&activation.offer),
                            ),
                            solicitation,
                            Some(BOUND),
                        )
                        .unwrap();
                    assert_eq!(confirmation.solicitation, solicitation);
                    assert_eq!(confirmation.execution, maintenance.execution);
                    assert_eq!(confirmation.origin, maintenance.origin);
                    let installed = confirmation.installed;
                    assert_eq!(installed.offer, prepared.position);
                    assert_eq!(installed.activation, activation.position);
                    assert_eq!(installed.request, maintenance.id);
                    assert_eq!(installed.challenges, prepared.challenges);
                    assert_eq!(installed.deadline, prepared.deadline);
                    // The original and extended deadlines on the supervisor's
                    // own continuous clock: the extension runs from the
                    // maintenance request, less the test bound's lost time.
                    let extended = installed.deadline;
                    assert_eq!(renewed.duration_ns, LEASE_DURATION_NS);
                    assert_eq!(extended.sent, maintenance.sent);
                    assert!(extended.sent >= renewed.sent);
                    assert_eq!(extended.duration_ns, EXTENSION);
                    assert_eq!(
                        extended.due.0,
                        maintenance.sent.0 + EXTENSION - BOUND.lost_host_ns()
                    );
                    assert!(extended.due > renewed.complete_by);
                    assert!(confirmation.sampled < renewed.due);
                    // The authority, the confirmed arm and the durable record
                    // all carry the extension now.
                    let report = binding.report();
                    assert_eq!(report.authority, Some(extended));
                    assert_eq!(report.inventory.state(), VmState::Running);
                    assert_eq!(report.inventory.armed().unwrap().deadline, extended);
                    assert_eq!(durable(), Some(extended));
                    rt.block_on(send(channel, &confirmation));
                    extended
                }
            };

            // The installed extension, kept for the checks after a restart.
            let extended = cutoff;
            if scenario == Scenario::Restarted {
                // Control's voter and listener are down. Keep every tick
                // withheld, pass the ordinary completion bound, and find the
                // same execution still running, armed on the extension.
                let phase: Phase = rt.block_on(receive(channel));
                assert_eq!(phase, Phase::Down);
                let running = guest.live_beyond(&driver, &run, renewed, extended, || {
                    host.observe_fixture(&*driver, work).unwrap()
                });
                assert_eq!(driver.list().unwrap().len(), 1);
                assert_eq!(
                    binding.report().inventory.armed().unwrap().deadline,
                    extended
                );
                assert_eq!(durable(), Some(extended));
                rt.block_on(send(channel, &Phase::Alive));
                // A fresh request for the same execution, after the ordinary
                // window. It carries no new admission.
                binding
                    .check_renewal_admission(admitted.required_revocation)
                    .unwrap();
                let again = binding.renewal_client().record_request(None).unwrap();
                assert_eq!(renewal::execution(again), admitted.execution);
                assert!(again.request.sent > renewed.complete_by);
                rt.block_on(send(channel, &again));
                let Reply::Renewal {
                    envelope,
                    signature,
                } = rt.block_on(receive(channel))
                else {
                    panic!("no renewal grant after the restart")
                };
                let second = timing
                    .deadline(again.request.sent, LEASE_DURATION_NS)
                    .unwrap();
                assert!(second.due > extended.complete_by);
                let accepted =
                    rt.block_on(crate::node_enrolment::supervisor::forward_grant_fixture(
                        root.join("restart.sock"),
                        &trust,
                        crate::node_enrolment::supervisor::SignedRenewal {
                            envelope: STANDARD.decode(envelope).unwrap(),
                            signature: STANDARD.decode(signature).unwrap(),
                        },
                        |verified| binding.renewal_client().deliver(&verified),
                    ));
                assert_eq!(accepted.outcome, Some(SupervisorOutcome::Accepted(second)));
                let report = binding.report();
                assert_eq!(report.authority, Some(second));
                assert_eq!(report.inventory.state(), VmState::Running);
                assert_eq!(report.inventory.armed().unwrap().deadline, second);
                assert_eq!(durable(), Some(second));
                assert_eq!(driver.list().unwrap().len(), 1);
                cutoff = second;
                // Running past the maintenance deadline's whole window, on
                // the renewal alone, then out at the renewed deadline.
                let running = guest
                    .live_beyond(&driver, &run, extended, second, || {
                        host.observe_fixture(&*driver, work).unwrap()
                    })
                    .or(running);
                guest.halt_at(&driver, &run, second, running, || {
                    host.observe_fixture(&*driver, work).unwrap()
                });
            } else {
                // The relay dies, before the activation could arrive or after
                // the confirmation crossed.
                let eof = rt.block_on(async {
                    timeout(DEADLINE * 4, channel.read(&mut [0]))
                        .await
                        .unwrap()
                        .unwrap()
                });
                assert_eq!(eof, 0, "the relay still carries control traffic");
            }
            assert_eq!(
                binding.report().inventory.armed().unwrap().deadline,
                cutoff
            );
            assert_eq!(durable(), Some(cutoff));

            // Withhold all supervisor ticks. Require the independent driver
            // timer to halt the exact generation at the deadline it carries.
            match scenario {
                Scenario::Unacknowledged => {
                    eprintln!(
                        "run {} prepared maintenance due {} ns without activation; armed due stays {} ns",
                        run.generation, prepared.deadline.due.0, renewed.due.0
                    );
                    guest.after_disconnect(&driver, &run, first, renewed, || {
                        host.observe_fixture(&*driver, work).unwrap()
                    });
                }
                // The watchdog's halt at the renewed deadline came above.
                Scenario::Restarted => {}
                Scenario::Activated => {
                    eprintln!(
                        "run {} installed maintenance due {} ns (completion bound {} ns) past the ordinary due {} ns (completion bound {} ns)",
                        run.generation,
                        cutoff.due.0,
                        cutoff.complete_by.0,
                        renewed.due.0,
                        renewed.complete_by.0
                    );
                    guest.after_extension(&driver, &run, renewed, cutoff, || {
                        host.observe_fixture(&*driver, work).unwrap()
                    });
                }
            }
            assert_eq!(
                driver.observe(&run.instance).unwrap(),
                Observation::new(VmState::Stopped, Some(run.generation))
            );
            let exit = binding.dispatch(Event::Tick);
            let expiry = exit.report.protected_lease_expired.unwrap();
            assert_eq!(expiry.execution, run.generation);
            assert_eq!(expiry.origin, request.request.origin);
            assert_eq!(expiry.due, cutoff.due);
            let by = exit.report.inventory.last_execution_by().unwrap();
            assert!(by >= cutoff.due && by <= cutoff.complete_by);
            match scenario {
                Scenario::Unacknowledged => assert!(by < prepared.deadline.due),
                Scenario::Activated => assert!(by > renewed.complete_by),
                Scenario::Restarted => assert!(by > extended.complete_by),
            }
            assert_eq!(durable(), Some(cutoff));
            let report = host
                .confirmed_stop(binding, work, &admitted, None)
                .unwrap()
                .expect("unconfirmed halt");
            placement::VmStop {
                work,
                execution: admitted.execution,
                report,
            }
        })
        .unwrap()
    }));
    if !driver.list().unwrap().is_empty() {
        if let Err(reason) = host.dispose_fixture(&*driver, work) {
            panic!("cleanup failed: {reason:?}, retained {}", root.display());
        }
    }
    assert!(driver.list().unwrap().is_empty());
    std::fs::remove_dir_all(root).unwrap();
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
