//! Phase 1 proof 10 on the disposable lab guests: a real sole voter, `c1`,
//! stops and restarts while a real, already deployed protected VM on `h1`
//! keeps running on an installed maintenance extension (D118, D106).
//!
//! Everything here compiles only into a Linux test binary built with
//! `native-host-fixture`, and every entry is `#[ignore]`. Nothing here is part
//! of a shipping build, adds a wire or storage format, opens a shipping gate
//! or decides policy. Each entry refuses to start unless all of these hold:
//! the explicit lab value in [`LAB_ENV`] for that guest's role, the exact
//! guest name, and the root-owned, empty, mode 0600 marker file that the
//! operator puts on a disposable lab guest.
//!
//! Three entries, on two guests, the operator starts in this order:
//!
//! 1. `h1`, root, in the sandbox unit in place of its service binary:
//!    [`super::supervisor::linux`]'s `lab_proof10::h1_supervisor_service`. It
//!    runs the installed root service. Its worker is the same test binary's
//!    `h1_supervisor_worker`, as the supervisor user, which is the installed
//!    worker with its maintenance gate opened to a TEST-ONLY bound.
//! 2. `h1`, as the daemon user: [`h1_companion`]. It stands in for the host
//!    daemon's channel to the controller, which does not exist yet. It relays
//!    the controller's committed offer and activation and the store's
//!    solicitation to the real supervisor socket through the existing
//!    `Pinned` and `Round` operations, and returns the acknowledgement and
//!    the installed confirmation over a private mutually authenticated TLS
//!    port, with the host's own enrolled certificate.
//! 3. `c1`, as the installed daemon user, runs `config::compose::proof10_trial`.
//!    It uses the normal sole-voter
//!    composition, plus a controller task that drives the store's offer,
//!    acknowledgement, activation, solicitation and planned shutdown gate.
//!
//! Optional negative control, selected on BOTH `c1` and `h1` by also setting
//! [`CASE_ENV`] to `pre-ack-negative-control`: the real offer is committed and
//! prepared on `h1`, which never acknowledges it and sends only a distinct
//! LAB-ONLY notice. `c1` checks that no activation was committed, the applied
//! execution is untouched and no placement is in flight, writes the one-shot
//! `proof10-preack.json` marker (ids, positions and clock values, no key
//! material), tells `h1`, which then prints `proof10 preack negative
//! confirmed marker=<id>` and exits, and keeps serving for up to ten minutes
//! for the operator's abrupt stop. It makes no clearance or shutdown decision
//! and then fails if it was not stopped. Nothing here stops a process.
//!
//! The controller names the sender of every reply from the certificate the
//! cluster's real client verifier admitted, never from a message field. Only
//! the exact enrolled `h1` incarnation the operator's request names is
//! served; any other peer is refused and dropped.
//!
//! Stand-ins and limits: the maintenance clock bound and the gate's timing
//! are TEST-ONLY fixtures, not qualified host or controller values. `h1` has
//! no replica snapshot, so the companion pins the one running execution the
//! supervisor lists with `Pinned::new`, not `Pinned::derive`; the controller
//! requires that execution to be exactly the one its own applied state holds
//! before it offers anything. The offer and activation the companion relays
//! are the controller's, read from its own replica, over the authenticated
//! channel. This shows no qualified shutdown timing and no permission to
//! operate with maintenance open; a shipping build keeps the gate closed.

use super::*;
use crate::node_enrolment::supervisor::sessions::{
    coordinator::{Pinned, Round},
    Client, Exact, Operation, Reply, State,
};
use canaveral_store::replication::{
    AuthenticatedMaintenanceAcknowledgement, AuthenticatedMaintenanceConfirmation,
    CommittedMaintenanceActivation, CommittedMaintenanceOffer, ConfirmationSolicitation,
    ConfirmedExecution, HostDeadline, InstalledMaintenanceConfirmation, LeaderCommandAuthority,
    LogPosition, MaintenanceAcknowledgement, MaintenanceAcknowledgements, MaintenanceHostRequests,
    MaintenanceProposal, PlannedShutdownBlock, PlannedShutdownClearance,
    PlannedShutdownConfirmations, PlannedShutdownTiming, RenewalInstant, SolicitationId,
    SupervisorOrigin,
};
use canaveral_store::SqliteStore;
use canaveral_supervisor::{BootClock, MaintenanceClockBound};
use std::os::unix::fs::MetadataExt;
use std::sync::Weak;
use tokio::time::timeout;

use super::control::lab_proof10::HostListener;

/// The explicit lab value each entry requires, per guest role.
pub(crate) const LAB_ENV: &str = "CVL_TEST_PHASE1_PROOF10";
pub(crate) const C1_VALUE: &str = "disposable-c1-only";
pub(crate) const H1_VALUE: &str = "disposable-h1-only";
pub(crate) const C1_HOST: &str = "lima-cvl-lab-c1";
pub(crate) const H1_HOST: &str = "lima-cvl-lab-h1";
const MARKER: &str = "/etc/canaveral-lab-guest";
const DAEMON_USER: &str = "canaveral-core";
/// The node name the controller requires for the one enrolled host.
const H1_NODE: &str = "cvl-lab-h1";
/// The daemon's installed state directory on `h1`, which holds the enrolled
/// host's own identity. The companion reads it as the daemon user.
const H1_STATE: &str = "/var/lib/canaveral-core";
/// The private mutual-TLS port the controller binds on `c1`'s lab address,
/// next to the enrolment port. Only the companion dials it.
pub(crate) const RELAY_PORT: u16 = 18460;

const SECOND: u64 = 1_000_000_000;
/// TEST-ONLY maintenance clock bound: a host clock that loses at most one
/// second over any maintenance interval. NOT a qualified host value.
pub(in crate::node_enrolment) const TEST_ONLY_MAINTENANCE_BOUND: MaintenanceClockBound =
    MaintenanceClockBound::qualified(SECOND, canaveral_domain::MAX_MAINTENANCE_DURATION_NS);
/// TEST-ONLY extension the offer asks for, measured from the supervisor's
/// request. It covers the clearance, the roughly 104 second outage the
/// operator causes and the renewal after the restart, with the controller's
/// own protocol time and the operator's signal lag taken out.
pub(crate) const EXTENSION: u64 = 200 * SECOND;
/// TEST-ONLY limits the controller states to the planned shutdown gate for
/// its stop overhead and its outage, and then measures. Fixtures, not
/// qualified values.
pub(crate) const STOP_TAIL: u64 = 10 * SECOND;
pub(crate) const OUTAGE: u64 = 120 * SECOND;
/// An outage that no installed deadline can cover.
const EXCESSIVE: u64 = 400 * SECOND;
/// TEST-ONLY conservative timing: a host clock up to ten percent fast and a
/// controller clock up to ten percent slow. Canaveral ships no qualified
/// value.
pub(crate) const TIMING: PlannedShutdownTiming = PlannedShutdownTiming {
    fast_host_ppm: 1_100_000,
    slow_controller_ppm: 900_000,
    stop_tail_real_ns: STOP_TAIL,
};
/// The longest the controller waits for one frame of the companion.
const FRAME: Duration = Duration::from_secs(30);
/// The longest the controller waits for the companion to connect.
const CONNECT: Duration = Duration::from_secs(300);
/// The longest the controller waits for the operator's trigger.
pub(crate) const TRIGGER_WAIT: Duration = Duration::from_secs(1800);

/// The explicit, opt-in negative control, selected on BOTH guests with the
/// same value of [`CASE_ENV`] next to the usual [`LAB_ENV`]. Unset, every
/// entry behaves as before. Any other value is refused.
pub(crate) const CASE_ENV: &str = "CVL_TEST_PHASE1_PROOF10_CASE";
const PREACK_CASE: &str = "pre-ack-negative-control";
/// The one-shot marker of the pre-acknowledgement case, on `c1`.
pub(crate) const PREACK_FILE: &str = "proof10-preack.json";
/// How long `c1` stays up, serving, for the operator's abrupt stop after it
/// wrote the marker. No clearance or shutdown decision is made meanwhile.
const PARK: Duration = Duration::from_secs(600);
/// How long `c1` listens for a stray frame from `h1` after the notice.
const QUIET: Duration = Duration::from_secs(3);

/// Whether the pre-acknowledgement negative control was requested. Call it
/// only after [`lab_guest`] and [`daemon_user_guard`] passed.
fn preack_requested() -> bool {
    match std::env::var(CASE_ENV) {
        Err(std::env::VarError::NotPresent) => false,
        Ok(case) if case == PREACK_CASE => true,
        _ => panic!("the proof 10 case is not one this entry knows"),
    }
}

fn utc_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// The lab file names, relative to the controller's base directory.
pub(crate) const TRIGGER_FILE: &str = "proof10.once";
pub(crate) const CLEARED_FILE: &str = "proof10-cleared.json";
pub(crate) const STOPPED_FILE: &str = "proof10-stopped.json";

/// Refuse to run anywhere but the marked, disposable, named lab guest with
/// the explicit value for its role.
pub(crate) fn lab_guest(hostname: &str, value: &str) {
    assert_eq!(
        std::env::var(LAB_ENV).as_deref(),
        Ok(value),
        "the explicit lab value is not set for this guest"
    );
    assert_eq!(
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .unwrap()
            .trim(),
        hostname,
        "this is not the named lab guest"
    );
    let marker = std::fs::symlink_metadata(MARKER).expect("no lab guest marker");
    assert!(
        marker.is_file() && marker.uid() == 0 && marker.mode() & 0o7777 == 0o600,
        "the lab guest marker is not a root-owned 0600 file"
    );
    assert_eq!(marker.len(), 0, "the lab guest marker is not empty");
}

/// The controller's word to the companion.
#[derive(Deserialize, Serialize)]
enum Command {
    /// Pin and collect the maintenance request of the running execution.
    Collect,
    /// Prepare the committed offer on every pinned execution.
    Prepare { offer: CommittedMaintenanceOffer },
    /// Install the committed activation as the answer to one solicitation.
    Install {
        activation: CommittedMaintenanceActivation,
        solicitation: Box<WireSolicitation>,
    },
    /// Nothing more follows.
    Done,
    /// Pre-acknowledgement case only: prepare the committed offer exactly as
    /// `Prepare` does, but never return the acknowledgement. The answer is a
    /// distinct LAB-ONLY notice that counts as nothing.
    PrepareWithheld { offer: CommittedMaintenanceOffer },
    /// Pre-acknowledgement case only: the controller confirmed the negative
    /// case and wrote the marker with this id. Nothing more follows.
    NegativeConfirmed { marker: Uuid },
}

/// LAB-ONLY attestation that the host durably prepared the offer and has
/// withheld its acknowledgement. Never an acknowledgement, never counted.
/// Safe fields only: positions, ids and clock values.
#[derive(Deserialize, Serialize)]
struct PreparedNotice {
    offer: LogPosition,
    execution_generation: Uuid,
    /// The supervisor's original request sample, on its clock.
    request_sent: u64,
    request_boot: Uuid,
    duration_ns: u64,
    /// The host's own boot clock and UTC at the end of the preparation.
    boot_origin: Uuid,
    boot_ns: u64,
    utc_ms: u64,
}

/// The companion's answer. A refusal names a fixed step, never a secret.
#[derive(Deserialize, Serialize)]
enum Answer {
    Collected {
        exact: Exact,
        requests: MaintenanceHostRequests,
    },
    Acknowledged(MaintenanceAcknowledgement),
    Confirmed {
        solicitation: WireSolicitation,
        confirmation: WireConfirmation,
    },
    Refused(String),
    /// Pre-acknowledgement case only. See [`PreparedNotice`].
    PreparedWithheld(PreparedNotice),
}

/// The store's solicitation, field for field.
#[derive(Clone, Copy, Deserialize, Serialize)]
struct WireSolicitation {
    id: Uuid,
    authority: LeaderCommandAuthority,
    host: NodeActor,
    request: Uuid,
    offer: LogPosition,
    activation: LogPosition,
}

impl WireSolicitation {
    fn from_store(solicitation: ConfirmationSolicitation) -> Self {
        Self {
            id: solicitation.id.get(),
            authority: solicitation.authority,
            host: solicitation.host,
            request: solicitation.request,
            offer: solicitation.offer,
            activation: solicitation.activation,
        }
    }

    fn into_store(self) -> Option<ConfirmationSolicitation> {
        Some(ConfirmationSolicitation {
            id: SolicitationId::new(self.id)?,
            authority: self.authority,
            host: self.host,
            request: self.request,
            offer: self.offer,
            activation: self.activation,
        })
    }
}

/// The installed confirmation, field for field.
#[derive(Clone, Copy, Deserialize, Serialize)]
struct WireConfirmation {
    installation: Uuid,
    host: Uuid,
    workload: Uuid,
    epoch: u64,
    incarnation: u64,
    placement_generation: u64,
    generation: Uuid,
    boot: Uuid,
    supervisor: u64,
    offer: LogPosition,
    activation: LogPosition,
    request: Uuid,
    challenges: [u8; 32],
    sent: u64,
    duration_ns: u64,
    due: u64,
    initiate_by: u64,
    complete_by: u64,
    solicitation: Uuid,
    sampled: u64,
}

impl WireConfirmation {
    fn from_store(confirmation: InstalledMaintenanceConfirmation) -> Self {
        let InstalledMaintenanceConfirmation {
            execution,
            origin,
            offer,
            activation,
            request,
            challenges,
            deadline,
            solicitation,
            sampled,
        } = confirmation;
        Self {
            installation: execution.installation,
            host: execution.host,
            workload: execution.workload,
            epoch: execution.epoch,
            incarnation: execution.incarnation,
            placement_generation: execution.placement_generation,
            generation: execution.generation,
            boot: origin.boot,
            supervisor: origin.supervisor,
            offer,
            activation,
            request,
            challenges,
            sent: deadline.sent,
            duration_ns: deadline.duration_ns,
            due: deadline.due,
            initiate_by: deadline.initiate_by,
            complete_by: deadline.complete_by,
            solicitation: solicitation.get(),
            sampled,
        }
    }

    fn into_store(self) -> Option<InstalledMaintenanceConfirmation> {
        Some(InstalledMaintenanceConfirmation {
            execution: ConfirmedExecution {
                installation: self.installation,
                host: self.host,
                workload: self.workload,
                epoch: self.epoch,
                incarnation: self.incarnation,
                placement_generation: self.placement_generation,
                generation: self.generation,
            },
            origin: SupervisorOrigin {
                boot: self.boot,
                supervisor: self.supervisor,
            },
            offer: self.offer,
            activation: self.activation,
            request: self.request,
            challenges: self.challenges,
            deadline: HostDeadline {
                sent: self.sent,
                duration_ns: self.duration_ns,
                due: self.due,
                initiate_by: self.initiate_by,
                complete_by: self.complete_by,
            },
            solicitation: SolicitationId::new(self.solicitation)?,
            sampled: self.sampled,
        })
    }
}

/// What the companion needs to dial the controller as the enrolled host. It
/// holds the host's private key, so it has no `Debug` and is never printed,
/// logged or written to a file.
pub(in crate::node_enrolment) struct Credential {
    pub(in crate::node_enrolment) installation: Uuid,
    /// The controller's enrolment endpoints. Only their address is used.
    pub(in crate::node_enrolment) endpoints: Vec<SocketAddr>,
    pub(in crate::node_enrolment) authorities: Vec<PublicControlCa>,
    pub(in crate::node_enrolment) checkpoint: Option<Checkpoint>,
    pub(in crate::node_enrolment) key: String,
    pub(in crate::node_enrolment) issued: Issued,
}

impl Credential {
    /// The one lab address of the controller: its enrolment address, on the
    /// lab network, with the private relay port.
    fn relay(&self) -> SocketAddr {
        let [endpoint] = &self.endpoints[..] else {
            panic!("expected the one enrolled control endpoint");
        };
        match endpoint.ip() {
            std::net::IpAddr::V4(ip) if matches!(ip.octets(), [192, 168, 104, 1..=254]) => {
                SocketAddr::new(ip.into(), RELAY_PORT)
            }
            _ => panic!("the control endpoint is not on the lab network"),
        }
    }

    /// Dial the controller's private acceptor with the host's client
    /// certificate and require a pinned sole voter before anything crosses.
    /// `None` while the controller is not listening yet.
    async fn dial(
        &self,
    ) -> Option<(
        tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
        NodeActor,
    )> {
        let key = key_from_base64(&self.key).expect("the host key is unreadable");
        let authorities = match &self.checkpoint {
            Some(checkpoint) => checkpoint.enrolment_material().1,
            None => self.authorities.clone(),
        };
        let Ok(stream) =
            member::connect(&[self.relay()], &authorities, Some((&key, &self.issued))).await
        else {
            return None;
        };
        let voter = member::placement_server(
            &stream,
            self.installation,
            &authorities,
            self.checkpoint.as_ref(),
        )
        .unwrap_or_else(|_| panic!("the far end is not a pinned sole voter"));
        Some((stream, voter))
    }
}

async fn put<T: Serialize>(wire: &mut (impl AsyncWrite + Unpin), message: &T) {
    timeout(FRAME, write_frame(wire, message, REPLY_LIMIT))
        .await
        .expect("a frame timed out")
        .expect("a frame was not written");
}

async fn get<T: DeserializeOwned>(wire: &mut (impl AsyncRead + Unpin)) -> T {
    timeout(FRAME, read_frame(wire, REPLY_LIMIT))
        .await
        .expect("a frame timed out")
        .expect("a frame was not read")
}

/// Only the unprivileged daemon user may drive the voter or its companion.
pub(crate) fn daemon_user_guard() {
    let daemon = nix::unistd::User::from_name(DAEMON_USER)
        .unwrap()
        .expect("no daemon user");
    let me = nix::unistd::geteuid();
    assert!(
        !me.is_root() && me == daemon.uid,
        "the companion runs as the daemon user only"
    );
}

/// The h1 companion. Run it as the daemon user on `h1`, after the supervisor
/// unit is up and the protected VM is running. It dials the controller, which
/// waits for it, and serves commands until the controller says `Done`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable lab: h1 supervisor entry, a running protected VM and the c1 controller"]
async fn h1_companion() {
    lab_guest(H1_HOST, H1_VALUE);
    daemon_user_guard();
    let preack = preack_requested();
    let state = MemberState::read(Path::new(H1_STATE))
        .expect("the host state is unreadable")
        .expect("the host is not enrolled");
    let credential = state
        .lab_credential()
        .expect("the host has no active enrolled identity");
    let host = credential.issued.subject.actor();
    drop(state);
    let client = Client::installed()
        .await
        .expect("no supervisor socket for the daemon user");

    // The controller listens only once the operator's request is in. Its
    // first command then pins the running execution and takes a fresh
    // maintenance request, so the offer's deadline is charged from that
    // request and not from this process's start.
    let (mut wire, voter) = timeout(TRIGGER_WAIT + CONNECT, async {
        loop {
            if let Some(connected) = credential.dial().await {
                return connected;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("the controller never listened");
    drop(credential);
    eprintln!(
        "proof10 companion connected to voter node {}",
        voter.node_id
    );

    let mut round: Option<Round> = None;
    let mut offer: Option<CommittedMaintenanceOffer> = None;
    let mut pinned_exact: Option<Exact> = None;
    // After the withheld preparation only the controller's confirmation of
    // the negative case may follow. Nothing is ever acknowledged or installed.
    let mut withheld = false;
    loop {
        let command = get::<Command>(&mut wire).await;
        if withheld {
            let Command::NegativeConfirmed { marker } = command else {
                panic!("the controller sent more after the withheld preparation");
            };
            eprintln!("proof10 preack negative confirmed marker={marker}");
            return;
        }
        let answer = match command {
            Command::Done => return,
            Command::NegativeConfirmed { .. } => panic!("a confirmation before a notice"),
            Command::Collect if round.is_none() => {
                // Pin the one running execution on this host incarnation.
                // A pin is no permission.
                let Ok(Reply::Sessions {
                    sessions,
                    next: None,
                }) = client.call(Operation::List { after: None }).await
                else {
                    panic!("the supervisor listed no complete session page");
                };
                let running: Vec<Exact> = sessions
                    .iter()
                    .filter(|view| {
                        view.state == State::Running && view.exact.execution.node == host
                    })
                    .map(|view| view.exact)
                    .collect();
                assert_eq!(running.len(), 1, "expected the one deployed protected VM");
                let exact = running[0];
                let pinned = Pinned::new(host, running).expect("the pin was refused");
                match Round::collect(&client, pinned).await {
                    Ok(collected) => {
                        let requests = collected.requests();
                        pinned_exact = Some(exact);
                        round = Some(collected);
                        Answer::Collected { exact, requests }
                    }
                    Err(error) => {
                        eprintln!("proof10 collect refused: {error:?}");
                        Answer::Refused("collect".into())
                    }
                }
            }
            Command::Prepare { .. } if preack => {
                Answer::Refused("prepare in the pre-ack case".into())
            }
            Command::PrepareWithheld { .. } if !preack => {
                Answer::Refused("withheld outside the pre-ack case".into())
            }
            Command::PrepareWithheld { offer: committed } => {
                match (round.as_mut(), pinned_exact) {
                    (Some(collected), Some(exact)) => {
                        // The same real durable preparation as `Prepare`. The
                        // acknowledgement it returns is dropped here, never sent.
                        match collected
                            .prepare(&client, &committed, Some(TEST_ONLY_MAINTENANCE_BOUND))
                            .await
                        {
                            Ok(_withheld) => {
                                let request = collected
                                    .request(exact.key.slot())
                                    .expect("the pinned execution has a request");
                                let (origin, at) = BootClock::open()
                                    .expect("open the Linux boot clock")
                                    .sample()
                                    .expect("sample the boot clock");
                                withheld = true;
                                let notice = PreparedNotice {
                                    offer: committed.position,
                                    execution_generation: exact.execution.execution_generation,
                                    request_sent: request.sent.0,
                                    request_boot: request.origin.boot,
                                    duration_ns: committed.proposal.duration_ns,
                                    boot_origin: origin,
                                    boot_ns: at.0,
                                    utc_ms: utc_ms(),
                                };
                                eprintln!(
                                    "proof10 preack h1 prepared offer index {} at utc_ms {} boot_ns {}, acknowledgement withheld",
                                    notice.offer.index, notice.utc_ms, notice.boot_ns
                                );
                                Answer::PreparedWithheld(notice)
                            }
                            Err(error) => {
                                eprintln!("proof10 prepare refused: {error:?}");
                                Answer::Refused("prepare".into())
                            }
                        }
                    }
                    _ => Answer::Refused("prepare before collect".into()),
                }
            }
            Command::Prepare { offer: committed } => match round.as_mut() {
                Some(collected) => {
                    match collected
                        .prepare(&client, &committed, Some(TEST_ONLY_MAINTENANCE_BOUND))
                        .await
                    {
                        Ok(acknowledgement) => {
                            offer = Some(committed);
                            Answer::Acknowledged(acknowledgement)
                        }
                        Err(error) => {
                            eprintln!("proof10 prepare refused: {error:?}");
                            Answer::Refused("prepare".into())
                        }
                    }
                }
                None => Answer::Refused("prepare before collect".into()),
            },
            Command::Install {
                activation,
                solicitation,
            } => match (round.as_ref(), offer.as_ref(), solicitation.into_store()) {
                (Some(collected), Some(offer), Some(solicitation)) => {
                    match collected
                        .answer(&client, offer, &activation, solicitation)
                        .await
                    {
                        Ok((echoed, installed)) => Answer::Confirmed {
                            solicitation: WireSolicitation::from_store(echoed),
                            confirmation: WireConfirmation::from_store(installed),
                        },
                        Err(error) => {
                            eprintln!("proof10 install refused: {error:?}");
                            Answer::Refused("install".into())
                        }
                    }
                }
                _ => Answer::Refused("install without a prepared offer".into()),
            },
            Command::Collect => Answer::Refused("a second collect".into()),
        };
        let refused = matches!(answer, Answer::Refused(_));
        put(&mut wire, &answer).await;
        assert!(!refused, "the companion refused a command");
    }
}

/// The request file the operator writes, after the VM is ready.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trial {
    installation: Uuid,
    /// The one enrolled `h1` incarnation that may relay.
    host: NodeActor,
}

/// The boot-clock instant at which the gate cleared the outage.
pub(crate) struct Cleared {
    pub(crate) origin: Uuid,
    pub(crate) elapsed_nanos: u64,
}

fn instant(clock: &BootClock) -> RenewalInstant {
    let (origin, at) = clock.sample().expect("the boot clock is unavailable");
    RenewalInstant {
        origin,
        elapsed_nanos: at.0,
    }
}

/// One planned shutdown decision, on a fresh leader authority and fresh
/// applied state, with the controller sample taken after both.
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

/// The controller's side, run on `c1` beside the normal serve path. It waits
/// for the operator's request in `base`, then for the one enrolled host on
/// the private mutual-TLS port at `relay`, then drives the real store through
/// the offer, the acknowledgement, the activation, one solicitation and the
/// planned shutdown gate, and writes the clearance marker. It holds the store
/// only while it runs, so it is gone before the voter stops.
pub(crate) async fn controller(
    store: Weak<SqliteStore>,
    base: &Path,
    state: &Path,
    relay: SocketAddr,
) -> Cleared {
    let preack = preack_requested();
    assert!(
        matches!(std::fs::symlink_metadata(base.join(PREACK_FILE)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound),
        "a pre-acknowledgement marker is already there"
    );
    let request = base.join(TRIGGER_FILE);
    let pause = Duration::from_millis(50);
    while !request.try_exists().unwrap() {
        tokio::time::sleep(pause).await;
    }
    let trial: Trial =
        serde_json::from_str(&private_file::read_owned_credential(&request).unwrap())
            .expect("one lab trigger");
    let store = store.upgrade().expect("the store is gone");
    let store = &*store;
    let clock = BootClock::open().expect("open the Linux boot clock");

    // The installation, the roles and the one live execution are exactly
    // the lab's before anything is offered.
    let before = store.read_control_snapshot().await.unwrap().unwrap();
    assert!(before.installation_id == trial.installation && before.epoch == 1);
    assert!(store.is_sole_voter().await.unwrap());
    let row = before
        .nodes
        .iter()
        .find(|row| row.id == trial.host.node_id)
        .expect("the named host is not enrolled");
    assert!(row.name == H1_NODE && row.cluster.incarnation == trial.host.incarnation);
    assert!(row.cluster.state == NodeState::Active && !row.cluster.roles.control);
    assert!(before
        .voters
        .iter()
        .all(|set| !set.contains(&trial.host.node_id)));
    let applied = store.applied_maintenance().await.unwrap();
    let live: Vec<_> = applied.protected_executions().copied().collect();
    let [live] = &live[..] else {
        panic!("expected the one deployed protected execution");
    };
    assert!(live.node == trial.host && live.installation_id == trial.installation);
    assert!(applied.in_flight_placements().is_empty());

    // Only the named host incarnation, on a certificate the cluster's real
    // client verifier admits, is served.
    let listener = HostListener::bind(relay).await;
    let (mut wire, sender) = timeout(CONNECT, async {
        loop {
            match listener.accept(store, state).await {
                Ok((stream, subject))
                    if subject.installation_id == trial.installation
                        && subject.actor() == trial.host =>
                {
                    return (stream, subject.actor());
                }
                Ok(_) | Err(_) => eprintln!("proof10 refused a peer"),
            }
        }
    })
    .await
    .expect("the enrolled host never connected");
    assert_eq!(sender, trial.host);

    put(&mut wire, &Command::Collect).await;
    let Answer::Collected { exact, requests } = get(&mut wire).await else {
        panic!("the companion collected no request");
    };
    assert_eq!(
        exact.execution, *live,
        "the companion pinned another execution"
    );
    assert_eq!(requests.host, trial.host);
    let [request] = requests.challenges[..] else {
        panic!("expected exactly one challenge");
    };

    // The offer is the store's own, committed through the leader. The
    // companion prepares it and the acknowledgement is bound to the
    // certificate's identity.
    let authority = store.leader_command_authority().await.unwrap();
    let committed = store
        .commit_maintenance_offer(
            authority,
            MaintenanceProposal {
                hosts: vec![requests],
                duration_ns: EXTENSION,
            },
        )
        .await
        .unwrap()
        .expect("the store refused the offer");
    if preack {
        // Negative control: the real offer is committed and prepared on the
        // host, whose acknowledgement is positively withheld. No activation
        // is built, committed or solicited on this path, and it never falls
        // through to the one below. It ends in the park and then a panic.
        drop(listener);
        put(
            &mut wire,
            &Command::PrepareWithheld {
                offer: committed.clone(),
            },
        )
        .await;
        let Answer::PreparedWithheld(notice) = get(&mut wire).await else {
            panic!("the companion sent no preparation notice");
        };
        assert_eq!(notice.offer, committed.position);
        assert_eq!(notice.execution_generation, live.execution_generation);
        assert_eq!(notice.duration_ns, EXTENSION);
        // Nothing else may arrive from the host: no acknowledgement.
        let stray: Result<Result<Answer, _>, _> =
            timeout(QUIET, read_frame(&mut wire, REPLY_LIMIT)).await;
        assert!(
            stray.is_err(),
            "the host sent a frame after its withheld preparation"
        );
        // Fresh applied state: the offer, no activation, the one untouched
        // protected execution and no placement that could still be admitted.
        let applied = store.applied_maintenance().await.unwrap();
        assert_eq!(applied.offer(), Some(&committed));
        assert!(
            applied.activation().is_none(),
            "an activation exists in the pre-acknowledgement case"
        );
        assert_eq!(
            applied.protected_executions().copied().collect::<Vec<_>>(),
            [*live]
        );
        assert!(applied.in_flight_placements().is_empty());
        let (origin, at) = clock.sample().expect("sample the boot clock");
        let marker_id = Uuid::new_v4();
        let marker = serde_json::json!({
            "schema": "proof10-preack/1",
            "test_only": true,
            "lab_only": true,
            "reason": PREACK_CASE,
            "marker_id": marker_id,
            "boot_origin": origin,
            "boot_ns": at.0,
            "utc_ms": utc_ms(),
            "execution_generation": live.execution_generation,
            "offer_index": committed.position.index,
            "host_request_sent": notice.request_sent,
            "host_request_boot": notice.request_boot,
            "duration_ns": EXTENSION,
            "no_activation": true,
            "h1_boot_origin": notice.boot_origin,
            "h1_prepared_boot_ns": notice.boot_ns,
            "h1_prepared_utc_ms": notice.utc_ms,
        });
        // One shot: it is never replaced.
        private_file::write_durable(
            &base.join(PREACK_FILE),
            marker.to_string().as_bytes(),
            false,
        )
        .unwrap();
        eprintln!("proof10 preack marker {marker_id} written, parking for the operator's stop");
        put(&mut wire, &Command::NegativeConfirmed { marker: marker_id }).await;
        drop(wire);
        // Keep serving. No clearance and no shutdown decision follow.
        tokio::time::sleep(PARK).await;
        panic!("the pre-acknowledgement control was not stopped within the park window");
    }
    put(
        &mut wire,
        &Command::Prepare {
            offer: committed.clone(),
        },
    )
    .await;
    let Answer::Acknowledged(acknowledgement) = get(&mut wire).await else {
        panic!("the companion did not acknowledge the offer");
    };
    let mut acknowledgements = MaintenanceAcknowledgements::new(committed.clone());
    assert_eq!(
        acknowledgements.record(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
            sender,
            acknowledgement,
        )),
        Ok(true)
    );
    assert!(acknowledgements.complete());
    let activation = store
        .commit_maintenance_activation(authority, &acknowledgements)
        .await
        .unwrap()
        .expect("the store refused the activation");
    assert_eq!(activation.offer, committed.position);

    // The store's own gate issues the solicitation on a continuous boot
    // clock sample taken before it is sent, and counts the reply.
    let authority = store.leader_command_authority().await.unwrap();
    let applied = store.applied_maintenance().await.unwrap();
    assert_eq!(applied.offer(), Some(&committed));
    assert_eq!(applied.activation(), Some(&activation));
    assert_eq!(
        applied.protected_executions().copied().collect::<Vec<_>>(),
        [*live]
    );
    assert!(applied.in_flight_placements().is_empty());
    let mut gate = PlannedShutdownConfirmations::new(authority, &applied)
        .expect("the gate refused the applied activation");
    let asked = gate
        .solicit(trial.host, request, instant(&clock))
        .expect("the gate issued no solicitation");
    put(
        &mut wire,
        &Command::Install {
            activation: activation.clone(),
            solicitation: Box::new(WireSolicitation::from_store(asked)),
        },
    )
    .await;
    let Answer::Confirmed {
        solicitation,
        confirmation,
    } = get(&mut wire).await
    else {
        panic!("the companion did not confirm the installation");
    };
    let received = instant(&clock);
    let echoed = solicitation.into_store().expect("a nil solicitation");
    let installed = confirmation.into_store().expect("a nil solicitation");
    assert_eq!(echoed, asked, "the reply echoed another solicitation");
    assert_eq!(installed.offer, committed.position);
    assert_eq!(installed.activation, activation.position);
    assert_eq!(installed.request, request);
    assert_eq!(installed.solicitation, asked.id);
    assert_eq!(
        gate.record(
            AuthenticatedMaintenanceConfirmation::from_authenticated(sender, echoed, installed),
            received,
        ),
        Ok(true)
    );
    put(&mut wire, &Command::Done).await;
    drop(wire);

    // No qualified timing, an outage nothing can cover, then the bounded
    // outage under the TEST-ONLY timing.
    let (none, _) = decision(store, &gate, &clock, None, OUTAGE).await;
    assert_eq!(none, Err(PlannedShutdownBlock::NoQualifiedTiming));
    let (excessive, _) = decision(store, &gate, &clock, Some(TIMING), EXCESSIVE).await;
    assert_eq!(excessive, Err(PlannedShutdownBlock::Expired(trial.host)));
    let (cleared, at) = decision(store, &gate, &clock, Some(TIMING), OUTAGE).await;
    let clearance = cleared.expect("the gate refused a bounded outage under the test timing");
    assert_eq!(clearance.activation, activation.position);
    assert_eq!(clearance.outage_real_ns, OUTAGE);
    assert!(clearance.margin_real_ns > 0);

    // Safe timing evidence only: ids, positions and clock values.
    let utc = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let marker = serde_json::json!({
        "schema": "proof10-cleared/1",
        "test_only": true,
        "boot_origin": at.origin,
        "cleared_boot_ns": at.elapsed_nanos,
        "utc_ms": utc,
        "outage_ns": OUTAGE,
        "excessive_ns": EXCESSIVE,
        "stop_tail_ns": STOP_TAIL,
        "margin_ns": clearance.margin_real_ns,
        "fast_host_ppm": TIMING.fast_host_ppm,
        "slow_controller_ppm": TIMING.slow_controller_ppm,
        "offer_index": committed.position.index,
        "activation_index": activation.position.index,
        "execution_generation": live.execution_generation,
        "deadline_sent": installed.deadline.sent,
        "deadline_due": installed.deadline.due,
        "deadline_initiate_by": installed.deadline.initiate_by,
        "deadline_complete_by": installed.deadline.complete_by,
        "supervisor_boot": installed.origin.boot,
    });
    private_file::write_durable(
        &base.join(CLEARED_FILE),
        marker.to_string().as_bytes(),
        false,
    )
    .unwrap();
    eprintln!(
        "proof10 gate cleared a {OUTAGE} ns outage with {} ns of margin on the TEST-ONLY timing",
        clearance.margin_real_ns
    );
    Cleared {
        origin: at.origin,
        elapsed_nanos: at.elapsed_nanos,
    }
}
