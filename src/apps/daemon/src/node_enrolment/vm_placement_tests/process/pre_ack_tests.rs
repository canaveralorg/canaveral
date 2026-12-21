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
//! socket or its gate. The relay copies bytes, so it does not rebuild the
//! offer as the host daemon's client would. Only [`Scenario::Restarted`]
//! gives it a mutually authenticated channel (see below); the other two
//! scenarios keep the plain private socket they always had. No supervisor
//! runs for the second host: its challenge is a fresh UUID. The confirmed
//! stop report reaches Control through a private file after the supervisor
//! exits, because the relay that would carry it is gone.
//!
//! The [`extension`](super::extension) tests reuse these three processes and
//! every step up to the preparation with [`Scenario::Activated`]: the offer
//! names only this host, so the same acknowledgement completes it and the
//! store commits the activation before the relay dies.
//!
//! [`Scenario::Restarted`] carries every frame between the supervisor and
//! Control over TLS with client authentication, with no change to a shipping
//! listener, gate or wire format. Control binds a private test acceptor that
//! uses the voter's own server credential and the cluster's real client
//! verifier, so only an active enrolled host incarnation whose certificate
//! chains to the cluster's CA gets through. The relay stands in for the host
//! daemon: it receives the test-enrolled host's private key over the
//! peer-checked private socket and keeps it in memory, never in a file or a
//! log, dials Control, and pins the exact voter from its server certificate
//! and the verified checkpoint. Control then names the sender of every
//! reply from the certificate the verifier admitted, never from a field of
//! the message, and binds the acknowledgement and the confirmation to that
//! identity. A second enrolled host, which no offer names, connects on its
//! own authenticated channel and relays this host's replies: the store's
//! acknowledgement collection and the gate refuse both, and the refused
//! confirmation leaves its solicitation outstanding. A connection with no
//! client certificate is refused. The solicitation is the store's own, issued
//! by the planned shutdown gate on a continuous boot-clock sample.
//!
//! With the confirmation counted, Control reads fresh applied state and a
//! fresh leader authority, and the gate must refuse `None` for timing with
//! `NoQualifiedTiming`, refuse an excessive outage as expired, and, under an
//! explicit TEST-ONLY conservative bound, clear a bounded outage before Control
//! closes. Control measures the real boot-clock time from that clearance to the
//! stopped voter (the stop overhead) and from there to a serving listener (the
//! outage) and requires both inside the limits it gave the gate. A native run
//! also requires that Control serves again before the installed deadline on the
//! same boot clock. The clearance is not reusable: the reopened voter's new
//! term refuses it. No qualified timing is claimed. These values are test
//! fixtures, not host or controller qualification, and a shipping build keeps
//! the maintenance gate closed.

use super::*;
use crate::node_enrolment::supervisor::sessions::maintenance::{
    installed_confirmation, log_id, Activation, Offer,
};
use canaveral_store::replication::{
    AuthenticatedMaintenanceAcknowledgement, AuthenticatedMaintenanceConfirmation,
    MaintenanceAcknowledgement, MaintenanceAcknowledgementError, MaintenanceAcknowledgements,
    MaintenanceConfirmationError, MaintenanceHostRequests, MaintenanceProposal,
    PlannedShutdownBlock, PlannedShutdownClearance, PlannedShutdownConfirmations,
    PlannedShutdownTiming, RenewalInstant,
};
use canaveral_supervisor::{
    BootClock, MaintenanceClockBound, MaintenanceConfirmation, MaintenanceRequest,
    PreparedMaintenance, SolicitationId, Store as _, VerifiedMaintenanceActivation,
    VerifiedMaintenanceOffer,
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
/// [`Scenario::Restarted`]'s test extension. The supervisor waits out the
/// ordinary completion bound while Control is down and then takes a fresh
/// renewal, so the outage a native run must cover is about the lease: roughly
/// 90 seconds of real time. This leaves the planned-shutdown gate room for the
/// stop tail, that outage and the age of the confirmation, and still keeps the
/// renewed deadline, about 182 seconds from the request, beyond the
/// maintenance completion bound, which falls near 162.
const OUTAGE_EXTENSION: u64 = 160 * SECOND;
/// TEST-ONLY limits Control states to the planned shutdown gate for its
/// stop overhead and its outage, and then measures. They are fixtures, not
/// qualified values.
const STOP_TAIL: u64 = 10 * SECOND;
const OUTAGE: u64 = 110 * SECOND;
/// An outage that no installed deadline can cover.
const EXCESSIVE: u64 = 200 * SECOND;
/// A TEST-ONLY conservative timing bound for the gate: a host clock up to ten
/// percent fast and a controller clock up to ten percent slow. Canaveral ships
/// no qualified value.
const TIMING: PlannedShutdownTiming = PlannedShutdownTiming {
    fast_host_ppm: 1_100_000,
    slow_controller_ppm: 900_000,
    stop_tail_real_ns: STOP_TAIL,
};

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
    /// deadline lies beyond the maintenance one. Every frame crosses a
    /// mutually authenticated channel, and before Control closes, the store's
    /// planned shutdown gate must clear the outage on the real confirmation.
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
            Self::Activated => EXTENSION,
            Self::Restarted => OUTAGE_EXTENSION,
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

/// Inputs and pins: see the Apple entry in `process_tests.rs`.
#[cfg(all(target_os = "macos", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Apple silicon Mac, a pre-signed helper and pinned guest media"]
fn real_apple_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement() {
    exercise::<super::apple::Apple>(
        module_path!(),
        "real_apple_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement",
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
        Ok("relay") => return relay(&rt, scenario),
        Ok(role) => panic!("unknown role {role}"),
        Err(_) => {}
    }
    rt.block_on(async {
        use std::os::unix::fs::PermissionsExt;
        let private = tempfile::Builder::new()
            .prefix("cvl-ack-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(G::scratch_parent())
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
                native,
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

/// What the relay needs to dial Control as the test-enrolled host. It holds
/// the host's private key, so it is never printed, logged or written to a
/// file, and has no `Debug`. It crosses only the private socket whose peer
/// Control checked to be this process, and the relay keeps it in memory.
#[derive(Deserialize, Serialize)]
struct HostCredential {
    endpoint: std::net::SocketAddr,
    installation: Uuid,
    /// The control node the host must find at the far end.
    voter: NodeActor,
    checkpoint: Checkpoint,
    key: String,
    issued: Issued,
}

impl HostCredential {
    /// Dial the test acceptor with the host's client certificate and require
    /// the exact voter, from its server certificate, the verified checkpoint
    /// and the installation, before anything crosses.
    async fn dial(&self) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
        let key = key_from_base64(&self.key).unwrap();
        let (_, authorities) = self.checkpoint.enrolment_material();
        let stream = member::connect(&[self.endpoint], &authorities, Some((&key, &self.issued)))
            .await
            .unwrap_or_else(|_| panic!("the host could not authenticate to Control"));
        let voter = member::placement_server(
            &stream,
            self.installation,
            &authorities,
            Some(&self.checkpoint),
        )
        .unwrap_or_else(|_| panic!("the far end is not a pinned voter"));
        assert_eq!(voter, self.voter, "the far end is not the exact voter");
        stream
    }
}

/// Carry frames both ways until Control kills this process. For
/// [`Scenario::Restarted`] the far end is Control's mutually authenticated
/// acceptor, and the first frame from Control is the host's credential.
fn relay(rt: &Runtime, scenario: Scenario) {
    let mut supervisor = inherited(rt);
    let path = std::env::var_os(CONTROL).expect("missing control socket");
    rt.block_on(async {
        let mut control = timeout(SETUP, UnixStream::connect(path))
            .await
            .expect("Control did not accept the relay")
            .unwrap();
        if scenario == Scenario::Restarted {
            let credential: HostCredential = timeout(SETUP, read_frame(&mut control, REPLY_LIMIT))
                .await
                .expect("Control sent no host credential")
                .unwrap();
            drop(control);
            let mut host = timeout(SETUP, credential.dial())
                .await
                .expect("Control did not accept the host");
            drop(credential);
            let _ = tokio::io::copy_bidirectional(&mut supervisor, &mut host).await;
            return;
        }
        let _ = tokio::io::copy_bidirectional(&mut supervisor, &mut control).await;
    });
}

/// Control's end of a message channel, whichever transport carries it.
trait Duplex: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Duplex for T {}

async fn put<T: Serialize>(wire: &mut (impl tokio::io::AsyncWrite + Unpin), message: &T) {
    timeout(DEADLINE, write_frame(wire, message, REPLY_LIMIT))
        .await
        .unwrap()
        .unwrap();
}

/// Why Control's test acceptor named no host.
#[derive(Debug, Eq, PartialEq)]
enum Refused {
    /// The client presented no certificate.
    Unauthenticated,
    /// The certificate is not an active enrolled host incarnation.
    Unknown,
}

/// Control's test acceptor for host channels: the voter's own server
/// credential, with the cluster's real client verifier, which admits only an
/// active enrolled host incarnation whose certificate chains to the CA. The
/// verifier allows a client with no certificate, as the shipping listener's
/// does for enrolment, so [`accept`](Self::accept) refuses that itself.
struct HostListener {
    listener: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    cluster: Arc<Cluster>,
}

impl HostListener {
    async fn bind(store: &SqliteStore, authority: &Authority) -> Self {
        let cluster = Arc::new(cluster_for(store, true).await.unwrap());
        Self {
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            acceptor: Authority::listener(cluster.clone(), authority.server_key().unwrap())
                .unwrap(),
            cluster,
        }
    }

    fn endpoint(&self) -> std::net::SocketAddr {
        self.listener.local_addr().unwrap()
    }

    /// Take the next connection and name the host from the certificate the
    /// verifier admitted.
    async fn accept(
        &self,
    ) -> Result<
        (
            tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
            SubjectId,
        ),
        Refused,
    > {
        let (tcp, _) = timeout(SETUP, self.listener.accept())
            .await
            .expect("no host connected")
            .unwrap();
        let stream = timeout(DEADLINE, self.acceptor.accept(tcp))
            .await
            .expect("the handshake timed out")
            .map_err(|_| Refused::Unknown)?;
        let leaf = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(<[_]>::first)
            .ok_or(Refused::Unauthenticated)?;
        let (subject, _) = self
            .cluster
            .authenticate(leaf)
            .map_err(|_| Refused::Unknown)?;
        Ok((stream, subject))
    }
}

/// An enrolled host that no offer names, on its own authenticated channel,
/// standing in for any peer that relays another host's replies. Both ends
/// run here, so a frame it sends is read from the accepted stream, with the
/// identity the certificate gave.
struct Outsider {
    client: tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
    server: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    identity: NodeActor,
}

impl Outsider {
    async fn connect(
        listener: &HostListener,
        ca: &PublicControlCa,
        (key, issued): (&KeyPair, &Issued),
    ) -> Self {
        let endpoint = [listener.endpoint()];
        let (client, accepted) = tokio::join!(
            member::connect(&endpoint, std::slice::from_ref(ca), Some((key, issued))),
            listener.accept()
        );
        let (server, subject) = accepted.expect("the second host was refused");
        assert_eq!(subject, issued.subject);
        Self {
            client: client.unwrap_or_else(|_| panic!("the second host could not connect")),
            server,
            identity: subject.actor(),
        }
    }

    /// The channel's identity and the message as Control reads it.
    async fn relay<T: Serialize + serde::de::DeserializeOwned>(
        &mut self,
        message: &T,
    ) -> (NodeActor, T) {
        put(&mut self.client, message).await;
        let read = timeout(DEADLINE, read_frame(&mut self.server, REPLY_LIMIT))
            .await
            .unwrap()
            .unwrap();
        (self.identity, read)
    }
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
    native: bool,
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
        Scenario::Activated => 1,
        Scenario::Unacknowledged | Scenario::Restarted => 2,
    };
    let mut enrolled = enrol_vm_hosts(&store, operator, &authority, directory.path(), hosts)
        .await
        .into_iter();
    let (key, issued) = enrolled.next().unwrap();
    // A second host is enrolled and active but runs no supervisor here. The
    // offer names it only when the last acknowledgement is to be missing. In
    // the restart case it is an outsider: no offer names it, it holds no
    // execution, and it serves as the wrong identity on a real channel.
    let spare = enrolled.next();
    let absent = spare
        .as_ref()
        .filter(|_| scenario == Scenario::Unacknowledged)
        .map(|(_, absent)| absent.subject.actor());
    assert_eq!(absent.is_some(), scenario == Scenario::Unacknowledged);
    let spare = spare.filter(|_| scenario == Scenario::Restarted);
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

    // The channel to the supervisor. Where the restart is the test, it is the
    // mutually authenticated one, and Control learns who is on the other end
    // only from the certificate the voter's verifier admitted.
    let mut wire: Box<dyn Duplex + '_> = Box::new(&mut *channel);
    let mut outsider = None;
    let mut sender = None;
    if let Some((spare_key, spare_issued)) = spare.as_ref() {
        let acceptor = HostListener::bind(&store, &authority).await;
        // The host's credential goes only to the process Control checked to
        // be the relay, on the private socket, before the relay dials.
        let credential = HostCredential {
            endpoint: acceptor.endpoint(),
            installation: subject.installation_id,
            voter: controller,
            checkpoint: checkpoint.clone(),
            key: STANDARD.encode(client.key.serialize_der()),
            issued: issued.clone(),
        };
        drop(wire);
        put(channel, &credential).await;
        drop(credential);
        let (stream, peer) = acceptor.accept().await.expect("the host was refused");
        // The same enrolled incarnation, by certificate. It names the sender
        // of everything that follows.
        assert_eq!(peer, subject, "another host answered");
        sender = Some(peer.actor());
        wire = Box::new(stream);
        // A client with no certificate is refused, and one that presents the
        // second host's real certificate is a different identity.
        let address = [acceptor.endpoint()];
        let (bare, refused) = tokio::join!(
            member::connect(&address, std::slice::from_ref(&authority.certificate), None),
            acceptor.accept()
        );
        drop(bare);
        assert_eq!(refused.err(), Some(Refused::Unauthenticated));
        outsider = Some(
            Outsider::connect(&acceptor, &authority.certificate, (spare_key, spare_issued)).await,
        );
        assert_ne!(outsider.as_ref().unwrap().identity, subject.actor());
    }
    // Without the mutual channel, the host is the one this fixture enrolled.
    let sender = sender.unwrap_or_else(|| subject.actor());

    // Admit and renew the execution as the renewal harness does.
    put(
        &mut wire,
        &Setup {
            work,
            subject,
            controller,
            checkpoint: checkpoint.clone(),
        },
    )
    .await;
    let claim: VmClaim = read_frame(&mut wire, REQUEST_LIMIT).await.unwrap();
    assert_eq!(claim.work, work);
    let reply = client.authorize_with_quorum(&store, claim).await;
    put(&mut wire, &reply).await;
    let next: Heartbeat = read_frame(&mut wire, REQUEST_LIMIT).await.unwrap();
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
    put(&mut wire, &grant).await;

    // The store commits one offer naming this host's request and, before
    // the last acknowledgement, a second host's challenge.
    let request: MaintenanceRequest = read_frame(&mut wire, REQUEST_LIMIT).await.unwrap();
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
    put(&mut wire, &offer).await;

    // This host's acknowledgement is counted, as the host the channel
    // authenticated.
    let prepared: PreparedMaintenance = read_frame(&mut wire, REQUEST_LIMIT).await.unwrap();
    assert_eq!(prepared.position, log_id(committed.position));
    assert_eq!(prepared.request, request);
    let mut acknowledgements = MaintenanceAcknowledgements::new(committed.clone());
    let acknowledgement = |host: NodeActor| MaintenanceAcknowledgement {
        host,
        offer: committed.position,
        challenges: vec![prepared.request.id],
    };
    if let Some(other) = outsider.as_mut() {
        // Another enrolled host relays this host's acknowledgement on its own
        // authenticated channel. The store refuses it as another sender, and
        // the same host's name on the other host's own acknowledgement as one
        // that no offer names. Neither counts.
        let (wrong, relayed): (NodeActor, PreparedMaintenance) = other.relay(&prepared).await;
        assert_eq!(relayed, prepared);
        assert_ne!(wrong, sender);
        for (claimed, expected) in [
            (sender, MaintenanceAcknowledgementError::OtherSender),
            (wrong, MaintenanceAcknowledgementError::NotNamed),
        ] {
            assert_eq!(
                acknowledgements.record(
                    AuthenticatedMaintenanceAcknowledgement::from_authenticated(
                        wrong,
                        acknowledgement(claimed),
                    )
                ),
                Err(expected)
            );
        }
        assert_eq!(acknowledgements.missing(), [host]);
    }
    assert_eq!(
        acknowledgements.record(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
            sender,
            acknowledgement(sender),
        )),
        Ok(true)
    );
    // The planned shutdown gate, with the confirmation it counted, for the
    // restart case. The controller clock is the continuous boot clock.
    let clock = BootClock::open().unwrap();
    let generation = renewal::execution(next).execution_generation;
    let mut admitted = None;
    let mut gate = None;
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
            // Where the restart is the test, the store's own gate issues the
            // solicitation on a continuous boot-clock sample taken before it
            // is sent, and counts the reply. Elsewhere it is a fresh UUID.
            let mut collection = None;
            let solicitation = if scenario == Scenario::Restarted {
                // Fresh authority and applied state for the collection. The
                // one live protected execution in the applied inventory must
                // be exactly the one the store admitted.
                let authority = store.leader_command_authority().await.unwrap();
                let applied = store.applied_maintenance().await.unwrap();
                assert_eq!(applied.offer(), Some(&committed));
                assert_eq!(applied.activation(), Some(&activation));
                admitted = Some(
                    admission_for_execution(&store, generation)
                        .await
                        .expect("the execution has no committed admission"),
                );
                let live = admitted.as_ref().unwrap().execution;
                assert_eq!(live.node, host);
                assert_eq!(live.execution_generation, generation);
                assert_eq!(
                    applied.protected_executions().copied().collect::<Vec<_>>(),
                    [live]
                );
                assert!(applied.in_flight_placements().is_empty());
                let mut gate = PlannedShutdownConfirmations::new(authority, &applied)
                    .expect("the gate refused the applied activation");
                let asked = gate.solicit(host, request.id, instant(&clock)).unwrap();
                collection = Some((gate, asked));
                SolicitationId::new(asked.id.get()).unwrap()
            } else {
                SolicitationId::new(Uuid::new_v4()).unwrap()
            };
            put(&mut wire, &(relayed, solicitation)).await;
            let confirmation: MaintenanceConfirmation =
                read_frame(&mut wire, REQUEST_LIMIT).await.unwrap();
            let received = instant(&clock);
            assert_eq!(confirmation.solicitation, solicitation);
            assert_eq!(confirmation.execution, request.execution);
            assert_eq!(confirmation.origin, request.origin);
            let installed = confirmation.installed;
            assert_eq!(installed.offer, log_id(committed.position));
            assert_eq!(installed.activation, log_id(activation.position));
            assert_eq!(installed.request, request.id);
            assert_eq!(installed.challenges, prepared.challenges);
            assert_eq!(installed.deadline, prepared.deadline);
            if let Some((mut counting, asked)) = collection {
                let counted = installed_confirmation(confirmation)
                    .expect("the supervisor bound a nil solicitation");
                assert_eq!(counted.solicitation.get(), asked.id.get());
                // Nothing counts before the host's own reply does.
                let missing = Err(PlannedShutdownBlock::Missing(host));
                let (decided, _) = decision(&store, &counting, &clock, Some(TIMING), OUTAGE).await;
                assert_eq!(decided, missing);
                if let Some(other) = outsider.as_mut() {
                    // Another enrolled host relays the confirmation on its
                    // own authenticated channel. The gate refuses another
                    // sender and keeps the solicitation outstanding.
                    let (wrong, relayed): (NodeActor, MaintenanceConfirmation) =
                        other.relay(&confirmation).await;
                    assert_eq!(relayed, confirmation);
                    assert_ne!(wrong, sender);
                    assert_eq!(
                        counting.record(
                            AuthenticatedMaintenanceConfirmation::from_authenticated(
                                wrong,
                                asked,
                                installed_confirmation(relayed).unwrap(),
                            ),
                            received,
                        ),
                        Err(MaintenanceConfirmationError::OtherSender)
                    );
                    let (decided, _) =
                        decision(&store, &counting, &clock, Some(TIMING), OUTAGE).await;
                    assert_eq!(decided, missing);
                }
                // The channel's own host counts, once. Its reply is used up.
                assert_eq!(
                    counting.record(
                        AuthenticatedMaintenanceConfirmation::from_authenticated(
                            sender, asked, counted,
                        ),
                        received,
                    ),
                    Ok(true)
                );
                assert_eq!(
                    counting.record(
                        AuthenticatedMaintenanceConfirmation::from_authenticated(
                            sender, asked, counted,
                        ),
                        instant(&clock),
                    ),
                    Err(MaintenanceConfirmationError::Unsolicited)
                );
                gate = Some((counting, counted));
            }
            Some(activation)
        }
    };
    let activations: Vec<_> = activation.clone().into_iter().collect();

    if scenario == Scenario::Restarted {
        // The one admission of this execution, and the term that signed.
        let (gate, counted) = gate.expect("the gate counted no confirmation");
        let activation = activation.expect("no activation");
        let old = leader.term;
        // The planned shutdown decision, on fresh applied state and a fresh
        // leader authority read for each call, for the one live execution the
        // confirmation covers. With no qualified timing the gate refuses. An
        // outage that no installed deadline covers is refused as expired. The
        // same bounded outage under the explicit test-only bound is cleared,
        // and only then does Control close.
        let live = admitted.as_ref().unwrap().execution;
        assert_eq!(counted.execution.generation, live.execution_generation);
        let (none, _) = decision(&store, &gate, &clock, None, OUTAGE).await;
        assert_eq!(none, Err(PlannedShutdownBlock::NoQualifiedTiming));
        let (excessive, _) = decision(&store, &gate, &clock, Some(TIMING), EXCESSIVE).await;
        assert_eq!(excessive, Err(PlannedShutdownBlock::Expired(host)));
        let (cleared, cleared_at) = decision(&store, &gate, &clock, Some(TIMING), OUTAGE).await;
        let clearance = cleared.expect("the gate refused a bounded outage under the test bound");
        assert_eq!(clearance.activation, activation.position);
        assert_eq!(clearance.outage_real_ns, OUTAGE);
        assert!(clearance.margin_real_ns > 0);
        eprintln!(
            "gate cleared a {} ns outage with {} ns of margin on the test bound",
            clearance.outage_real_ns, clearance.margin_real_ns
        );
        // Test fault: stop the listener, then close the lone voter's store
        // cleanly. No gate changes. The stop overhead runs from the clearance
        // to the stopped voter, on the boot clock.
        stop.send(()).unwrap();
        server.await.unwrap();
        let marker = stop_voter(store).await;
        let stopped = instant(&clock);
        put(&mut wire, &Phase::Down).await;
        // The supervisor stays up past the ordinary completion bound with
        // Control down, and says so.
        let phase: Phase = read_frame(&mut wire, REQUEST_LIMIT).await.unwrap();
        assert_eq!(phase, Phase::Alive);
        // The same database, identity and keys, with a new leader term.
        store = reopen_voter(directory.path(), marker, transport).await;
        wait_for_fixture_quorum(&store).await;
        let reopened = store.leader_command_authority().await.unwrap();
        assert!(reopened.term > old, "the reopened voter kept its old term");
        // The clearance does not survive the new term: the gate refuses it,
        // and a restart collects every confirmation again.
        let applied = store.applied_maintenance().await.unwrap();
        assert_eq!(
            gate.decide(reopened, &applied, Some(TIMING), OUTAGE, instant(&clock)),
            Err(PlannedShutdownBlock::Leadership)
        );
        assert_eq!(applied.activation(), Some(&activation));
        assert_eq!(
            applied.protected_executions().copied().collect::<Vec<_>>(),
            [live]
        );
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
        // The listener serves again. The stop overhead and the outage, on the
        // boot clock, must fit the limits the gate was given.
        let serving = instant(&clock);
        assert_eq!(serving.origin, cleared_at.origin, "the boot clock changed");
        let overhead = stopped.elapsed_nanos - cleared_at.elapsed_nanos;
        let outage = serving.elapsed_nanos - stopped.elapsed_nanos;
        eprintln!(
            "stop overhead {overhead} ns (limit {STOP_TAIL} ns); outage {outage} ns (limit {OUTAGE} ns)"
        );
        assert!(
            overhead <= TIMING.stop_tail_real_ns,
            "the stop took {overhead} ns, past the {STOP_TAIL} ns stop tail the gate was given"
        );
        assert!(
            outage <= clearance.outage_real_ns,
            "the outage lasted {outage} ns, past the {OUTAGE} ns the gate cleared"
        );
        if native {
            // The supervisor's clock is this boot clock, so the installed
            // deadline can be compared with the instant Control served again.
            assert_eq!(counted.origin.boot, serving.origin);
            assert!(
                serving.elapsed_nanos < counted.deadline.due,
                "Control served again {} ns after the installed deadline",
                serving.elapsed_nanos - counted.deadline.due
            );
        }
        // The supervisor's fresh request: the same execution, after the
        // ordinary window, over the real mTLS path.
        let again: Heartbeat = read_frame(&mut wire, REQUEST_LIMIT).await.unwrap();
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
        put(&mut wire, &grant).await;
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
        let eof = timeout(DEADLINE, wire.read(&mut [0]))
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

/// A controller sample on the boot clock, which counts suspended time and
/// replaces its origin on a reboot, as the gate requires. TEST-ONLY: this
/// process stands in for the controller's clock.
fn instant(clock: &BootClock) -> RenewalInstant {
    let (origin, at) = clock.sample().unwrap();
    RenewalInstant {
        origin,
        elapsed_nanos: at.0,
    }
}

/// One planned shutdown decision. Sample the leader authority and read the
/// applied maintenance state for this decision, then take the controller
/// sample, as the gate requires. Returns the sample with the answer.
async fn decision(
    store: &SqliteStore,
    gate: &PlannedShutdownConfirmations,
    clock: &BootClock,
    timing: Option<PlannedShutdownTiming>,
    outage_real_ns: u64,
) -> (
    Result<PlannedShutdownClearance, PlannedShutdownBlock>,
    RenewalInstant,
) {
    let authority = store.leader_command_authority().await.unwrap();
    let applied = store.applied_maintenance().await.unwrap();
    let now = instant(clock);
    (
        gate.decide(authority, &applied, timing, outage_real_ns, now),
        now,
    )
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
                    assert_eq!(extended.duration_ns, scenario.duration_ns());
                    assert_eq!(
                        extended.due.0,
                        maintenance.sent.0 + scenario.duration_ns() - BOUND.lost_host_ns()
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
