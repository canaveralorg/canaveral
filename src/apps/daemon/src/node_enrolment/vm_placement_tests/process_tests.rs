//! Exercise the actual process boundary with a private, inherited socket.
//! Only the parent contacts Control. Only the child opens the driver.
use super::*;
use canaveral_supervisor::{Deadline, Event, Outcome as SupervisorOutcome};
use canaveral_vm::{Observation, RunRef};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream as Socket;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::runtime::Runtime;

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[path = "process/kvm_tests.rs"]
pub(in crate::node_enrolment) mod kvm;

#[cfg(all(target_os = "macos", feature = "native-host-fixture"))]
#[path = "process/apple_tests.rs"]
mod apple;

#[path = "process/move_tests.rs"]
mod handoff;

#[path = "process/pre_ack_tests.rs"]
mod pre_ack;

#[path = "process/election_tests.rs"]
mod election;

#[path = "process/extension_tests.rs"]
mod extension;

#[path = "process/restart_tests.rs"]
mod restart;

const CHILD: &str = "CNV_TEST_VM_SUPERVISOR_CHILD";
const SETUP: Duration = Duration::from_secs(45);
const CLEANUP: Duration = Duration::from_secs(30);
const LEASE: Duration = Duration::from_nanos(LEASE_DURATION_NS);

#[test]
fn separate_supervisor_confirms_renewed_vm_halt_after_transport_closes() {
    exercise::<Portable>(
        "separate_supervisor_confirms_renewed_vm_halt_after_transport_closes",
        false,
    );
}

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Linux KVM host and pinned stateless guest"]
fn separate_supervisor_confirms_real_kvm_watchdog_halt() {
    exercise::<kvm::Kvm>("separate_supervisor_confirms_real_kvm_watchdog_halt", true);
}

/// Inputs, all absolute paths or digests: `CNV_APPLE_DRIVER_RENEWAL=1`,
/// `CNV_APPLE_HELPER` (the pre-signed helper), `CNV_APPLE_ARTIFACTS` (the
/// rehearsal's `base.raw`, `raw.sha256`, `kernel` and `rehearsal-initrd`) and
/// the pins `CNV_APPLE_BASE_SHA256`, `CNV_APPLE_KERNEL_SHA256` and
/// `CNV_APPLE_INITRD_SHA256`. See [`apple`].
#[cfg(all(target_os = "macos", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Apple silicon Mac, a pre-signed helper and pinned guest media"]
fn separate_supervisor_echoes_past_the_first_lease_after_renewal_then_confirms_apple_framework_stop(
) {
    exercise::<apple::Apple>(
        "separate_supervisor_echoes_past_the_first_lease_after_renewal_then_confirms_apple_framework_stop",
        true,
    );
}

/// Child of the Linux ingress rehearsal. Only this test uses its TAP. All
/// other KVM cases, including the renewal probe, keep an isolated guest.
#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[test]
#[ignore = "launched by the routed ingress rehearsal inside its private attachment"]
fn separate_supervisor_hosts_the_routed_ingress_probe() {
    assert_eq!(std::env::var("CVL_ROUTED_PROBE").as_deref(), Ok("1"));
    exercise::<kvm::NativeGuest<true>>("separate_supervisor_hosts_the_routed_ingress_probe", true);
}

#[derive(Serialize)]
struct NativeHalt {
    running_ns: u64,
    halt_record_ns: u64,
    stopped_ns: u64,
}

trait Guest {
    // Keep an explicit trial budget. DriverBinding refuses a backend whose
    // stop_bound exceeds this value before it issues any launch challenge.
    const COMPLETION_HOST_NS: u64 = 2_000_000_000;

    // Keep Unix socket paths short. A native harness can supply its own
    // private parent so an interrupted run is visible to its cleanup check.
    fn scratch_parent() -> std::path::PathBuf {
        "/tmp".into()
    }

    fn move_media() -> Option<[u8; 32]> {
        None
    }

    /// Four voters instead of one: Control cuts the leader off while the guest
    /// runs, and the renewal comes from its successor. The supervisor is told
    /// the issuer and term to expect before the grant arrives. See [`election`].
    const SUCCESSION: bool = false;

    type Backend: Driver + 'static;
    fn setup(root: &Path, installation: Uuid) -> (Self, Self::Backend, VmSpec)
    where
        Self: Sized;
    fn before_renewal(&self, driver: &Self::Backend, run: &RunRef, first: Deadline) -> Option<u64>;
    fn after_disconnect(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl FnOnce() -> Observation,
    ) -> Option<NativeHalt>;
    /// With every supervisor tick withheld, pass `ordinary.complete_by`,
    /// observe the same generation `Running` through the scoped handle, and
    /// return only once the driver's own watchdog has halted it at
    /// `extended`, the installed maintenance deadline.
    fn after_extension(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        ordinary: Deadline,
        extended: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt>;
    /// With every supervisor tick withheld, pass `window.complete_by` while
    /// `before` is still ahead, and observe the same generation `Running`
    /// through the scoped handle. Return the boot-clock nanoseconds of the
    /// observation where the guest has real time.
    fn live_beyond(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        window: Deadline,
        before: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<u64>;
    /// Called once the renewal has reached the driver, so that a simulated
    /// clock can move on before the supervisor's second challenge: a real
    /// clock needs nothing. See [`election`].
    fn before_second_request(&self, _: &Self::Backend) {}
    /// As [`Guest::after_disconnect`], once the supervisor's second challenge
    /// has drawn no grant: the armed deadline is still `renewed`, and
    /// `first` is the lease the run must outlive.
    fn after_succession(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        self.after_disconnect(driver, run, first, renewed, observe)
    }
    /// Return only once the driver's own watchdog has halted the run at
    /// `armed`, the deadline it carries. `running` is `live_beyond`'s answer.
    fn halt_at(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        armed: Deadline,
        running: Option<u64>,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt>;
}

struct Portable;

impl Guest for Portable {
    type Backend = MemoryDriver;

    fn setup(_: &Path, installation: Uuid) -> (Self, MemoryDriver, VmSpec) {
        let driver = MemoryDriver::new(installation);
        let (_, now) = BootClock::open().unwrap().sample().unwrap();
        driver.advance(Duration::from_nanos(now.0));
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
        (Self, driver, spec)
    }

    fn before_renewal(&self, driver: &MemoryDriver, _: &RunRef, _: Deadline) -> Option<u64> {
        driver.advance(Duration::from_secs(12));
        None
    }

    fn after_disconnect(
        &self,
        driver: &MemoryDriver,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl FnOnce() -> Observation,
    ) -> Option<NativeHalt> {
        assert!(renewed.due.0 > first.due.0 + 1);
        driver.advance(Duration::from_nanos(renewed.duration_ns - 1));
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        // A live protected run redacts its state on the unscoped handle.
        assert_eq!(
            driver.observe(&run.instance).unwrap(),
            Observation::new(VmState::Unknown, Some(run.generation))
        );
        driver.advance(Duration::from_nanos(1));
        None
    }

    fn before_second_request(&self, driver: &MemoryDriver) {
        // The next challenge must be stamped later than the granted one.
        driver.advance(Duration::from_millis(1));
    }

    fn after_succession(
        &self,
        driver: &MemoryDriver,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        // Past the first lease, completion included, and still running; then
        // halted exactly at the once-renewed deadline.
        let running = self.live_beyond(driver, run, first, renewed, &observe);
        self.halt_at(driver, run, renewed, running, observe)
    }

    fn after_extension(
        &self,
        driver: &MemoryDriver,
        run: &RunRef,
        ordinary: Deadline,
        extended: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        let now = || driver.continuous_now().unwrap().elapsed().as_nanos() as u64;
        let live = || {
            assert_eq!(
                observe(),
                Observation::new(VmState::Running, Some(run.generation))
            );
            // A live protected run redacts its state on the unscoped handle.
            assert_eq!(
                driver.observe(&run.instance).unwrap(),
                Observation::new(VmState::Unknown, Some(run.generation))
            );
        };
        assert!(now() < ordinary.due.0);
        assert!(ordinary.complete_by.0 + 1 < extended.due.0);
        // One nanosecond past the whole ordinary window, completion included.
        driver.advance(Duration::from_nanos(ordinary.complete_by.0 + 1 - now()));
        live();
        driver.advance(Duration::from_nanos(extended.due.0 - 1 - now()));
        live();
        driver.advance(Duration::from_nanos(1));
        assert_eq!(now(), extended.due.0);
        None
    }

    fn live_beyond(
        &self,
        driver: &MemoryDriver,
        run: &RunRef,
        window: Deadline,
        before: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<u64> {
        let now = || driver.continuous_now().unwrap().elapsed().as_nanos() as u64;
        assert!(now() < window.due.0);
        assert!(window.complete_by.0 + 1 < before.due.0);
        // One nanosecond past the whole window, completion included.
        driver.advance(Duration::from_nanos(window.complete_by.0 + 1 - now()));
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        // A live protected run redacts its state on the unscoped handle.
        assert_eq!(
            driver.observe(&run.instance).unwrap(),
            Observation::new(VmState::Unknown, Some(run.generation))
        );
        None
    }

    fn halt_at(
        &self,
        driver: &MemoryDriver,
        run: &RunRef,
        armed: Deadline,
        _: Option<u64>,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        let now = || driver.continuous_now().unwrap().elapsed().as_nanos() as u64;
        assert!(now() < armed.due.0);
        driver.advance(Duration::from_nanos(armed.due.0 - 1 - now()));
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        driver.advance(Duration::from_nanos(1));
        assert_eq!(now(), armed.due.0);
        None
    }
}

#[derive(Serialize, Deserialize)]
struct Setup {
    work: PermanentWork,
    subject: SubjectId,
    controller: NodeActor,
    checkpoint: Checkpoint,
}

fn exercise<G: Guest>(case: &str, native: bool) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if std::env::var_os(CHILD).is_some() {
        let stdin = std::io::stdin();
        rustix::io::fcntl_setfd(stdin.as_fd(), rustix::io::FdFlags::CLOEXEC).unwrap();
        let fd = rustix::io::fcntl_dupfd_cloexec(stdin.as_fd(), 3).unwrap();
        let _entered = rt.enter();
        let mut channel = UnixStream::from_std(Socket::from(fd)).unwrap();
        let setup: Setup = rt.block_on(async {
            tokio::time::timeout(SETUP, read_frame(&mut channel, REPLY_LIMIT))
                .await
                .expect("Control setup timed out")
                .unwrap()
        });
        let trust = HostRenewalTrust::from_verified_checkpoint(
            &setup.checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let stop = run_guest::<G>(&rt, &mut channel, setup, trust, None);
        rt.block_on(send(&mut channel, &stop));
        return;
    }
    rt.block_on(async {
        // Waiting behind other cluster tests can exceed the supervisor's
        // setup deadline. Acquire the slot before spawning the child and
        // hold it through voter shutdown.
        let _cluster = if G::SUCCESSION {
            Some(CLUSTER.lock().await)
        } else {
            None
        };
        let module = module_path!().split_once("::").unwrap().1;
        let (mut channel, socket) = UnixStream::pair().unwrap();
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
        let mut child = command
            .env(CHILD, "1")
            .stdin(Stdio::from(OwnedFd::from(socket.into_std().unwrap())))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        drop(command);
        // Keep the child alive for scoped cleanup if a parent assertion fails.
        use futures_util::FutureExt;
        // The two leases may run nearly back to back. Leave independent time
        // for bootstrap, teardown and reporting beyond both lease windows.
        let budget = SETUP + LEASE * 2 + CLEANUP + DEADLINE * 4;
        let result = std::panic::AssertUnwindSafe(tokio::time::timeout(
            budget,
            controlling::<G>(&mut channel, native),
        ))
        .catch_unwind()
        .await;
        drop(channel);
        let status = tokio::time::timeout(LEASE + CLEANUP, child.wait())
            .await
            .expect("supervisor did not exit")
            .unwrap();
        let stop_event = result
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            .expect("transport test timed out");
        assert!(status.success(), "supervisor process failed: {status}");
        if let Some(line) = stop_event {
            eprintln!("{line}");
        }
    });
}

/// Control's half of the run. Erased: inline, the four-voter lab's future
/// overflows the compiler's layout depth.
fn controlling<G: Guest>(
    channel: &mut UnixStream,
    native: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + '_>> {
    if G::SUCCESSION {
        Box::pin(election::control(channel, native))
    } else {
        Box::pin(control(channel))
    }
}

async fn send<T: Serialize>(stream: &mut UnixStream, message: &T) {
    tokio::time::timeout(DEADLINE, write_frame(stream, message, REPLY_LIMIT))
        .await
        .unwrap()
        .unwrap();
}

async fn receive<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> T {
    tokio::time::timeout(DEADLINE, read_frame(stream, REPLY_LIMIT))
        .await
        .unwrap()
        .unwrap()
}

async fn control(stream: &mut UnixStream) -> Option<String> {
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
    let (key, issued) = enrol_vm_hosts(&store, operator, &authority, directory.path(), 1)
        .await
        .pop()
        .unwrap();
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
    let (stop, server) =
        serve_renewal_listener(listener, store.clone(), directory.path().to_owned(), lane);
    let controller = control.actor();
    let control = ControlLink {
        store: &store,
        controller,
        checkpoint: &checkpoint,
        endpoint,
        ca: &authority.certificate,
    };
    let (report, _) = control
        .until_halt(stream, &client, &issued, work, None)
        .await;
    client.report(&report).await.unwrap();
    assert_eq!(admission_for_run(&store, &report).await, None);
    assert!(matches!(
        unassign(&store, controller, subject, work).await,
        Applied::Recorded { .. }
    ));
    stop.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    None
}

struct ControlLink<'a> {
    store: &'a SqliteStore,
    controller: NodeActor,
    checkpoint: &'a Checkpoint,
    endpoint: SocketAddr,
    ca: &'a PublicControlCa,
}

impl ControlLink<'_> {
    // A verified physical halt still leaves the reservation held. The caller
    // must submit the exact report before a move or a release can succeed.
    async fn until_halt(
        &self,
        stream: &mut UnixStream,
        client: &VmClient,
        issued: &Issued,
        work: PermanentWork,
        exclude_boot: Option<Uuid>,
    ) -> (placement::VmStop, Heartbeat) {
        let subject = client.subject;
        assert_eq!(subject, issued.subject);
        let controller = self.controller;
        let store = self.store;
        send(
            stream,
            &Setup {
                work,
                subject,
                controller,
                checkpoint: self.checkpoint.clone(),
            },
        )
        .await;
        let claim: VmClaim = read_frame(stream, REQUEST_LIMIT).await.unwrap();
        assert_eq!(claim.work, work);
        assert_ne!(
            Some(renewal::execution(claim.heartbeat).boot_origin),
            exclude_boot,
            "both native workers reported the same boot"
        );
        let reply = client.authorize_with_quorum(store, claim).await;
        send(stream, &reply).await;
        let next: Heartbeat = read_frame(stream, REQUEST_LIMIT).await.unwrap();
        assert_eq!(next.execution, claim.heartbeat.execution);
        assert_eq!(next.request.origin, claim.heartbeat.request.origin);
        assert!(next.request.sent > claim.heartbeat.request.sent);
        let grant =
            renew_over_mtls(self.endpoint, self.ca, (&client.key, issued), next, None).await;
        send(stream, &grant).await;
        // The parent can read the halt report but can no longer send grants.
        stream.shutdown().await.unwrap();
        assert_eq!(
            unassign(store, controller, subject, work).await,
            Applied::Rejected(ErrorCode::PermanentBusy)
        );
        // The accepted deadline is at most one lease from sending this reply.
        let report: placement::VmStop =
            tokio::time::timeout(LEASE + CLEANUP, read_frame(stream, REQUEST_LIMIT))
                .await
                .expect("missing halt report after lease and cleanup window")
                .unwrap();
        assert_eq!(report.work, work);
        assert_eq!(report.execution, renewal::execution(next));
        assert_eq!(
            report.report.stop_evidence,
            Some(StopEvidence::ExitConfirmed)
        );
        assert!(admission_for_run(store, &report).await.is_some());
        assert_eq!(
            unassign(store, controller, subject, work).await,
            Applied::Rejected(ErrorCode::PermanentBusy)
        );
        (report, next)
    }
}

fn run_guest<G: Guest>(
    rt: &Runtime,
    channel: &mut UnixStream,
    setup: Setup,
    trust: HostRenewalTrust,
    session: Option<handoff::Session>,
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
        .tempdir_in(G::scratch_parent())
        .unwrap();
    let (guest, driver, spec) = G::setup(root.path(), subject.installation_id);
    let driver = Arc::new(driver);
    let boot = BootClock::open().unwrap().sample().unwrap().0;
    let timing = Timing::new(TimingLimits {
        fast_rate_ppm: 1_000_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 200_000_000,
        completion_host_ns: G::COMPLETION_HOST_NS,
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
            assert_eq!(host.runs(work).unwrap(), std::slice::from_ref(&run));
            assert_eq!(run.generation, admitted.execution.execution_generation);
            let started = binding.report();
            assert_eq!(started.inventory.state(), VmState::Running);
            let first = started.inventory.armed().unwrap().deadline;
            let marker_ns = guest.before_renewal(&driver, &run, first);
            binding
                .check_renewal_admission(admitted.required_revocation)
                .unwrap();
            let request = binding.renewal_client().record_request(None).unwrap();
            assert_eq!(renewal::execution(request), admitted.execution);
            rt.block_on(send(channel, &request));
            let successor = G::SUCCESSION
                .then(|| rt.block_on(election::expectation(channel, &checkpoint, controller)));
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
                |verified| {
                    let Message::Grant(grant) = verified.message() else {
                        panic!("no grant");
                    };
                    assert_eq!(grant.heartbeat, request);
                    match successor {
                        None => assert_eq!(grant.issuer, controller.node_id),
                        Some(successor) => successor.assert_grant(grant),
                    }
                    assert_eq!(grant.required_revocation, admitted.required_revocation);
                    binding.renewal_client().deliver(&verified)
                },
            ));
            assert_eq!(accepted.outcome, Some(SupervisorOutcome::Accepted(renewed)));
            let inventory = accepted.report.inventory;
            assert_eq!(inventory.generation(), Some(run.generation));
            assert_eq!(inventory.state(), VmState::Running);
            assert_eq!(inventory.armed().unwrap().deadline, renewed);
            assert_eq!(inventory.armed().unwrap().request, Some(request.request));

            if let Some(successor) = successor {
                // The supervisor's own second challenge. Control deposes the
                // successor too, so nothing may renew or replace the deadline.
                guest.before_second_request(&driver);
                let second = binding.renewal_client().record_request(None).unwrap();
                successor.assert_next(request, second);
                rt.block_on(send(channel, &second));
                rt.block_on(election::no_later_grant(channel));
                let inventory = binding.report().inventory;
                assert_eq!(inventory.generation(), Some(run.generation));
                assert_eq!(inventory.state(), VmState::Running);
                assert_eq!(inventory.armed().unwrap().deadline, renewed);
                assert_eq!(inventory.armed().unwrap().request, Some(request.request));
            } else {
                let eof = rt.block_on(async {
                    tokio::time::timeout(DEADLINE, channel.read(&mut [0]))
                        .await
                        .unwrap()
                        .unwrap()
                });
                assert_eq!(eof, 0, "renewal transport still open");
            }

            eprintln!(
                "run {} first due {} ns, renewed request {} ns, renewed due {} ns",
                run.generation, first.due.0, renewed.sent.0, renewed.due.0
            );

            // Withhold all supervisor ticks. Require the independent driver
            // timer to halt the exact generation before asking for a report.
            let observe = || host.observe_fixture(&*driver, work).unwrap();
            let halt = if G::SUCCESSION {
                guest.after_succession(&driver, &run, first, renewed, observe)
            } else {
                guest.after_disconnect(&driver, &run, first, renewed, observe)
            };
            assert_eq!(
                driver.observe(&run.instance).unwrap(),
                Observation::new(VmState::Stopped, Some(run.generation))
            );
            let exit = binding.dispatch(Event::Tick);
            let expiry = exit.report.protected_lease_expired.unwrap();
            assert_eq!(expiry.execution, run.generation);
            assert_eq!(expiry.origin, request.request.origin);
            assert_eq!(expiry.due, renewed.due);
            let by = exit.report.inventory.last_execution_by().unwrap();
            assert!(by >= renewed.due && by <= renewed.complete_by);
            let report = host
                .confirmed_stop(binding, work, &admitted, None)
                .unwrap()
                .expect("unconfirmed halt");
            if let Some(session) = session {
                assert_eq!(marker_ns.is_some(), session.native());
                assert_eq!(halt.is_some(), session.native());
                session.record(serde_json::json!({
                    "session": session, "host": subject.node_id, "boot": boot,
                    "workload": admitted.execution.workload_id, "execution": run.generation,
                    "permit": work.permit.id, "first_sent_ns": first.sent.0,
                    "first_due_ns": first.due.0, "marker_ns": marker_ns,
                    "renewed_sent_ns": renewed.sent.0, "renewed_due_ns": renewed.due.0,
                    "complete_by_ns": renewed.complete_by.0, "native_halt": halt,
                    "confirmed_ns": by.0,
                }));
            }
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
