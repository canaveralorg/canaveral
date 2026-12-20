//! The maintenance operations over the real private session socket (D117,
//! D118): the session worker thread answers a `Client` that the socket
//! authenticates by UID, for a live session on the real run loop, supervisor
//! binding, durable record and memory driver watchdog. Lost replies are
//! frames sent on a connection that closes before its reply is read. The
//! maintenance bound is the test-only one; no shutdown timing is supplied.
use super::*;
use crate::node_enrolment::control::renewal_tests::{admit_heartbeat, placed_cluster_vm_store};
use crate::node_enrolment::supervisor::sessions::{
    coordinator::{self, Pinned, Round},
    maintenance::{
        log_id, Activation, CallError, Decline, Offer, Solicitation, MAX_OFFER_CHALLENGES,
    },
    Client,
};
use canaveral_store::replication::{
    AuthenticatedMaintenanceAcknowledgement, AuthenticatedMaintenanceConfirmation,
    CommittedMaintenanceActivation, CommittedMaintenanceOffer, ConfirmationSolicitation,
    LogPosition, MaintenanceAcknowledgement, MaintenanceAcknowledgements, MaintenanceHostRequests,
    MaintenanceProposal, PlannedShutdownBlock, PlannedShutdownConfirmations, RenewalInstant,
};
use canaveral_store::SqliteStore;
use tokio::{net::UnixListener, runtime::Runtime};

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
mod kvm;

/// A test-only controller clock origin, not a qualified controller clock.
const CONTROLLER: Uuid = Uuid::from_u128(0x50c4);

/// A change to an offer the host daemon relays.
type Forgery = fn(&mut Offer);

fn controller(elapsed_nanos: u64) -> RenewalInstant {
    RenewalInstant {
        origin: CONTROLLER,
        elapsed_nanos,
    }
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// A live session behind its worker thread and socket.
struct Served {
    _worker: SocketWorker,
    _root: tempfile::TempDir,
    path: PathBuf,
    client: Client,
    authority: PathBuf,
    /// The fixture's grant signer, not a control node's key.
    signer: rcgen::KeyPair,
    /// The supervisor's fixture boot clock and the scope probe's mode.
    clock_reads: Arc<std::sync::atomic::AtomicU64>,
    scope: Arc<std::sync::atomic::AtomicUsize>,
}

// Drop the sender before removing the socket directory or touching the
// worker's VM. These tests run outside their two-thread Tokio runtime.
struct SocketWorker {
    listener: tokio::task::JoinHandle<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for SocketWorker {
    fn drop(&mut self) {
        self.listener.abort();
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() && !std::thread::panicking() {
                panic!("session worker failed");
            }
        }
    }
}

/// Hand the composed session to a worker thread, as `Worker::spawn` does
/// for the installed one, and answer each connection on a real socket in
/// turn, so a lost reply's call finishes before the next one is read.
fn serve(runtime: &Runtime, trial: Lifecycle, exact: Exact) -> Served {
    let authority = authority_path(&trial, exact);
    let Lifecycle {
        root,
        live,
        signer,
        clock_reads,
        scope,
        ..
    } = trial;
    let (send, receive) = mpsc::sync_channel::<Job>(8);
    let path = root.path().join("sessions.sock");
    let uid = rustix::process::geteuid().as_raw();
    let listener = runtime
        .block_on(async { UnixListener::bind(&path) })
        .unwrap();
    let thread = std::thread::spawn(move || live.drive(receive));
    let worker = Worker(send);
    let listener = runtime.spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            let _ = worker.answer(connection, uid).await;
        }
    });
    let worker = SocketWorker {
        listener,
        thread: Some(thread),
    };
    let client = runtime
        .block_on(Client::connect(path.clone(), uid))
        .unwrap();
    Served {
        _worker: worker,
        _root: root,
        path,
        client,
        authority,
        signer,
        clock_reads,
        scope,
    }
}

impl Served {
    /// Send one call and close the connection without reading its reply.
    fn lose_reply(&self, runtime: &Runtime, operation: Operation) {
        runtime.block_on(async {
            let mut socket = UnixStream::connect(&self.path).await.unwrap();
            let frame = Frame::V2(Box::new(Versioned {
                version: VERSION,
                request: Uuid::new_v4(),
                operation,
            }));
            write_frame(&mut socket, &frame, FRAME_LIMIT).await.unwrap();
            drop(socket);
            // Connections are answered in turn, so this one is read only
            // after the lost call finished.
            self.client
                .call(Operation::List { after: None })
                .await
                .unwrap();
        });
    }

    fn call(&self, runtime: &Runtime, operation: Operation) -> Reply {
        runtime.block_on(self.client.call(operation)).unwrap()
    }

    fn deadline(&self, runtime: &Runtime, exact: Exact) -> Deadline {
        match self.call(runtime, Operation::Observe { exact }) {
            Reply::Live {
                deadline: Some(deadline),
                ..
            } => deadline,
            reply => panic!("expected a live deadline: {reply:?}"),
        }
    }

    fn wait_deadline(&self, runtime: &Runtime, exact: Exact, wanted: Deadline) {
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while self.deadline(runtime, exact) != wanted {
            assert!(
                std::time::Instant::now() < until,
                "the live arm never showed {wanted:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The session's state, with or without a live deadline.
    fn state(&self, runtime: &Runtime, exact: Exact) -> State {
        match self.call(runtime, Operation::Observe { exact }) {
            Reply::Live { session, .. } | Reply::Observation(session) => {
                assert_eq!(session.exact, exact);
                session.state
            }
            reply => panic!("expected an observation: {reply:?}"),
        }
    }

    fn wait_state(&self, runtime: &Runtime, exact: Exact, wanted: State) {
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while self.state(runtime, exact) != wanted {
            assert!(
                std::time::Instant::now() < until,
                "the session never showed {wanted:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait for the arm to show the grant sent at `sent`.
    fn wait_sent(&self, runtime: &Runtime, exact: Exact, sent: Instant) -> Deadline {
        let until = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let deadline = self.deadline(runtime, exact);
            if deadline.sent == sent {
                return deadline;
            }
            assert!(
                std::time::Instant::now() < until,
                "the live arm never showed a grant sent at {sent:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Record is serviced on the same run loop as Deliver. Its sampled
    /// time proves that loop has seen the latest clock advance.
    fn record(&self, runtime: &Runtime, exact: Exact) -> Heartbeat {
        let Reply::Heartbeat(heartbeat) =
            self.call(runtime, Operation::Record { exact, retry: None })
        else {
            panic!("expected an outstanding heartbeat");
        };
        *heartbeat
    }

    fn grant(&self, runtime: &Runtime, exact: Exact, renewal: u64) -> (Heartbeat, SignedRenewal) {
        let heartbeat = self.record(runtime, exact);
        (heartbeat, signed_grant(&self.signer, heartbeat, renewal))
    }

    /// Deliver a signed renewal over the socket. A valid signature is
    /// answered `Delivered` whether or not it moves the arm.
    fn deliver(&self, runtime: &Runtime, exact: Exact, signed: &SignedRenewal) -> Reply {
        let signed = SignedRenewal {
            envelope: signed.envelope.clone(),
            signature: signed.signature.clone(),
        };
        self.call(runtime, Operation::Deliver { exact, signed })
    }

    /// Move the supervisor's fixture clock and the memory driver's clock to
    /// `to` nanoseconds together.
    fn elapse_to(&self, driver: &MemoryDriver, to: u64) {
        let now = driver.continuous_now().unwrap().elapsed().as_nanos() as u64;
        assert!(to >= now, "the clock only moves forward");
        self.clock_reads
            .store(to, std::sync::atomic::Ordering::Release);
        driver.advance(Duration::from_nanos(to - now));
    }

    fn durable(&self) -> Option<Deadline> {
        canaveral_supervisor::FileStore::new(self.authority.clone())
            .load()
            .unwrap()
            .deadline
    }

    /// The supervisor's maintenance journal: its request and preparation.
    fn journal(&self) -> Option<Vec<u8>> {
        std::fs::read(self.authority.with_extension("maintenance")).ok()
    }
}

fn declined(reply: Reply) -> Decline {
    match reply {
        Reply::MaintenanceDeclined(decline) => decline,
        reply => panic!("expected a declined maintenance call: {reply:?}"),
    }
}

/// A request naming `exact` that no supervisor issued.
fn unissued(exact: Exact) -> MaintenanceRequest {
    let execution = exact.execution;
    MaintenanceRequest {
        id: Uuid::new_v4(),
        execution: canaveral_supervisor::renewal::Execution {
            target: canaveral_supervisor::Target {
                installation: execution.installation_id,
                host: execution.node.node_id,
                workload: execution.workload_id,
            },
            placement: canaveral_supervisor::Placement {
                epoch: execution.epoch,
                incarnation: execution.node.incarnation,
                generation: execution.generation,
            },
            generation: execution.execution_generation,
        },
        origin: canaveral_supervisor::ClockOrigin {
            boot: execution.boot_origin,
            supervisor: execution.supervisor_origin,
        },
        sent: canaveral_supervisor::Instant(1),
    }
}

/// A running session on the memory driver for the store's placed work, whose
/// exact execution the store admitted.
fn admitted(
    runtime: &Runtime,
    store: &SqliteStore,
    subject: crate::node_enrolment::SubjectId,
    work: canaveral_domain::PermanentWork,
    driver: &MemoryDriver,
) -> (Lifecycle, Exact) {
    let key = Key {
        installation: subject.installation_id,
        epoch: 1,
        work,
    };
    let mut trial = Lifecycle::with_key(None, Some(driver.clone()), Some(key));
    trial.live.maintenance = Gate::qualified_for_test(Some(BOUND));
    let (exact, heartbeat) = trial.prepare(None);
    runtime.block_on(admit_heartbeat(store, subject, heartbeat));
    let start = trial.start(exact, heartbeat, 5, 1_000);
    trial.live.apply(start).unwrap();
    trial.observe_until(exact, State::Running);
    (trial, exact)
}

/// A maintenance extension installed on a served session through the host
/// coordinator's round, with the store's gate that counted its confirmation.
/// The controller clock samples are fixture values, and the test relays each
/// message itself in place of an authenticated channel.
struct Extension {
    round: Round,
    offer: CommittedMaintenanceOffer,
    activation: CommittedMaintenanceActivation,
    gate: PlannedShutdownConfirmations,
    host: canaveral_domain::NodeActor,
    request: MaintenanceRequest,
    /// The arm the installation put in force.
    deadline: Deadline,
}

impl Extension {
    /// A new solicitation for the installed request, answered through the
    /// round with the same committed activation.
    fn answer(
        &mut self,
        runtime: &Runtime,
        served: &Served,
        exact: Exact,
        sample: u64,
    ) -> Result<(), coordinator::Failure> {
        let solicitation = self
            .gate
            .solicit(self.host, self.request.id, controller(sample))
            .unwrap();
        let answered = runtime.block_on(self.round.answer(
            &served.client,
            &self.offer,
            &self.activation,
            solicitation,
        ));
        assert_eq!(served.state(runtime, exact), State::Running);
        answered.map(|_| ())
    }

    /// Check the original collection against a fresh authority and applied
    /// inventory, just as a caller must do before deciding to stop.
    fn assert_no_qualified_timing(&self, runtime: &Runtime, store: &SqliteStore, sample: u64) {
        let authority = runtime.block_on(store.leader_command_authority()).unwrap();
        let applied = runtime.block_on(store.applied_maintenance()).unwrap();
        assert_eq!(
            self.gate
                .decide(authority, &applied, None, SECOND, controller(sample)),
            Err(PlannedShutdownBlock::NoQualifiedTiming)
        );
    }
}

/// Request, offer, preparation, activation, solicitation and confirmation for
/// the one admitted execution, each through the host coordinator's `Round`
/// over the session socket and the real store's commits. The gate counts the
/// installed confirmation and still refuses unqualified timing.
fn extend(
    runtime: &Runtime,
    store: &SqliteStore,
    served: &Served,
    exact: Exact,
    duration_ns: u64,
) -> Extension {
    let client = &served.client;
    let host = exact.execution.node;
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();
    let applied = runtime.block_on(store.applied_maintenance()).unwrap();
    let pinned = runtime
        .block_on(Pinned::derive(
            client,
            host,
            exact.key.installation,
            exact.key.epoch,
            &applied,
        ))
        .unwrap();
    let mut round = runtime.block_on(Round::collect(client, pinned)).unwrap();
    let request = round.request(exact.key.slot()).unwrap();
    let offer = runtime
        .block_on(store.commit_maintenance_offer(
            authority,
            MaintenanceProposal {
                hosts: vec![MaintenanceHostRequests {
                    host,
                    challenges: vec![request.id],
                }],
                duration_ns,
            },
        ))
        .unwrap()
        .unwrap();
    let acknowledgement = runtime
        .block_on(round.prepare(client, &offer, Some(BOUND)))
        .unwrap();
    let mut acknowledgements = MaintenanceAcknowledgements::new(offer.clone());
    assert_eq!(
        acknowledgements.record(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
            host,
            acknowledgement,
        )),
        Ok(true)
    );
    let activation = runtime
        .block_on(store.commit_maintenance_activation(authority, &acknowledgements))
        .unwrap()
        .unwrap();
    let applied = runtime.block_on(store.applied_maintenance()).unwrap();
    assert_eq!(
        applied.protected_executions().copied().collect::<Vec<_>>(),
        [exact.execution]
    );
    let mut gate = PlannedShutdownConfirmations::new(authority, &applied).unwrap();
    let solicitation = gate.solicit(host, request.id, controller(10)).unwrap();
    let (echoed, confirmation) = runtime
        .block_on(round.answer(client, &offer, &activation, solicitation))
        .unwrap();
    assert_eq!(echoed, solicitation);
    assert_eq!(confirmation.solicitation, solicitation.id);
    assert_eq!(confirmation.offer, offer.position);
    assert_eq!(confirmation.activation, activation.position);
    assert_eq!(confirmation.request, request.id);
    assert_eq!(
        confirmation.execution.generation,
        exact.execution.execution_generation
    );
    assert_eq!(
        gate.record(
            AuthenticatedMaintenanceConfirmation::from_authenticated(host, echoed, confirmation),
            controller(20),
        ),
        Ok(true)
    );
    // The live arm and the durable record both show the installed deadline.
    let installed = served.wait_sent(runtime, exact, Instant(confirmation.deadline.sent));
    assert_eq!(installed.due.0, confirmation.deadline.due);
    assert_eq!(served.durable(), Some(installed));
    Extension {
        round,
        offer,
        activation,
        gate,
        host,
        request,
        deadline: installed,
    }
}

#[test]
fn a_closed_gate_answers_every_socket_phase_with_closed() {
    let runtime = runtime();
    let (mut trial, driver, exact) = running(Gate::default());
    let ordinary = live_deadline(&mut trial, exact);
    let served = serve(&runtime, trial, exact);
    driver.advance(Duration::from_secs(1));
    let client = &served.client;
    assert_eq!(
        runtime.block_on(client.maintenance_request(exact)),
        Err(CallError::Declined(Decline::Closed))
    );
    let request = unissued(exact);
    let offer = Offer {
        position: OFFER,
        host: exact.execution.node,
        challenges: vec![request.id],
        request,
        duration_ns: DURATION,
    };
    assert_eq!(
        runtime.block_on(client.prepare_maintenance(exact, offer.clone())),
        Err(CallError::Declined(Decline::Closed))
    );
    let activation = Activation {
        position: ACTIVATION,
        offer,
    };
    let solicitation = Solicitation {
        id: solicitation(),
        host: exact.execution.node,
        request: request.id,
        offer: OFFER,
        activation: ACTIVATION,
    };
    assert_eq!(
        declined(served.call(
            &runtime,
            Operation::InstallMaintenance {
                exact,
                activation: Box::new(activation),
                solicitation,
            },
        )),
        Decline::Closed
    );
    assert_eq!(served.journal(), None);
    assert_eq!(served.deadline(&runtime, exact), ordinary);
    assert_eq!(served.durable(), Some(ordinary));
}

#[test]
fn the_socket_carries_each_phase_through_lost_replies_into_the_store_gate() {
    let runtime = runtime();
    let (_directory, store, subject, work) = runtime.block_on(placed_cluster_vm_store());

    // The live session runs the store's placed work, and the store admits
    // the exact execution the session prepared.
    let driver = MemoryDriver::new(Uuid::nil());
    let (mut trial, exact) = admitted(&runtime, &store, subject, work, &driver);
    let host = exact.execution.node;
    let ordinary = live_deadline(&mut trial, exact);
    let served = serve(&runtime, trial, exact);
    let client = &served.client;

    // Request. A lost reply carries no authority: the next request replaces
    // it. Another execution in the slot holds no run.
    driver.advance(Duration::from_secs(1));
    served.lose_reply(&runtime, Operation::MaintenanceRequest { exact });
    let request = runtime.block_on(client.maintenance_request(exact)).unwrap();
    let requested = served.journal();
    assert!(requested.is_some());
    let mut stale = exact;
    stale.execution.execution_generation = Uuid::new_v4();
    assert_eq!(
        runtime.block_on(client.maintenance_request(stale)),
        Err(CallError::Declined(Decline::NoRun))
    );

    // The store commits an offer naming the request, and the host daemon
    // takes its own entry from the committed offer.
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();
    let committed = runtime
        .block_on(store.commit_maintenance_offer(
            authority,
            MaintenanceProposal {
                hosts: vec![MaintenanceHostRequests {
                    host,
                    challenges: vec![request.id],
                }],
                duration_ns: DURATION,
            },
        ))
        .unwrap()
        .unwrap();
    let offer = Offer::from_committed(&committed, host, request).unwrap();
    let other_incarnation = NodeActor {
        incarnation: host.incarnation + 1,
        ..host
    };
    assert_eq!(
        Offer::from_committed(&committed, other_incarnation, request),
        None
    );

    // Offers that name another incarnation, execution or origin, exceed the
    // bound or sit at no position are refused before the journal moves.
    let forged: [(Forgery, Decline); 5] = [
        (|offer| offer.host.incarnation += 1, Decline::InvalidOffer),
        (
            |offer| offer.request.origin.supervisor += 1,
            Decline::WrongExecution,
        ),
        (
            |offer| offer.request.execution.generation = Uuid::new_v4(),
            Decline::WrongExecution,
        ),
        (
            |offer| {
                offer.challenges = (1..=MAX_OFFER_CHALLENGES as u128 + 1)
                    .map(|id| Uuid::from_u128(id << 64))
                    .chain([offer.request.id])
                    .collect();
                offer.challenges.sort();
            },
            Decline::InvalidOffer,
        ),
        (|offer| offer.position.index = 0, Decline::InvalidOffer),
    ];
    for (change, decline) in forged {
        let mut forged = offer.clone();
        change(&mut forged);
        assert_eq!(
            declined(served.call(
                &runtime,
                Operation::PrepareMaintenance {
                    exact,
                    offer: Box::new(forged),
                },
            )),
            decline
        );
    }
    assert_eq!(served.journal(), requested);

    // Prepare. A lost reply still leaves the durable preparation, and the
    // retry returns it unchanged without moving the arm.
    served.lose_reply(
        &runtime,
        Operation::PrepareMaintenance {
            exact,
            offer: Box::new(offer.clone()),
        },
    );
    let journal = served.journal();
    assert_ne!(journal, requested);
    let prepared = runtime
        .block_on(client.prepare_maintenance(exact, offer.clone()))
        .unwrap();
    assert_eq!(prepared.position, log_id(committed.position));
    assert_eq!(prepared.request, request);
    assert!(prepared.deadline.due > ordinary.due);
    assert_eq!(served.deadline(&runtime, exact), ordinary);
    assert_eq!(served.durable(), Some(ordinary));

    // The host's acknowledgement activates the offer.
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
    let committed_activation = runtime
        .block_on(store.commit_maintenance_activation(authority, &acknowledgements))
        .unwrap()
        .unwrap();
    let activation = Activation::from_committed(&committed_activation, offer.clone()).unwrap();
    let mut widened = offer.clone();
    widened.challenges.push(Uuid::from_u128(u128::MAX));
    assert_eq!(
        Activation::from_committed(&committed_activation, widened),
        None
    );
    let applied = runtime.block_on(store.applied_maintenance()).unwrap();
    let mut gate = PlannedShutdownConfirmations::new(authority, &applied).unwrap();

    // Install. Every mismatch between the call, its solicitation and the
    // exact execution is refused before the record or the arm moves.
    let first = gate.solicit(host, request.id, controller(10)).unwrap();
    let sent = Solicitation::from_store(&first).unwrap();
    assert_eq!(sent.id.get(), first.id.get());
    let moved = |position: LogPosition| LogPosition {
        index: position.index + 1,
        ..position
    };
    let wrong: [(Activation, Solicitation, Decline); 6] = [
        (
            activation.clone(),
            Solicitation {
                host: other_incarnation,
                ..sent
            },
            Decline::SolicitationMismatch,
        ),
        (
            activation.clone(),
            Solicitation {
                request: Uuid::new_v4(),
                ..sent
            },
            Decline::SolicitationMismatch,
        ),
        (
            activation.clone(),
            Solicitation {
                offer: log_id(moved(first.offer)),
                ..sent
            },
            Decline::SolicitationMismatch,
        ),
        (
            activation.clone(),
            Solicitation {
                activation: log_id(moved(first.activation)),
                ..sent
            },
            Decline::SolicitationMismatch,
        ),
        (
            Activation {
                position: offer.position,
                ..activation.clone()
            },
            Solicitation {
                activation: offer.position,
                ..sent
            },
            Decline::InvalidActivation,
        ),
        (
            Activation {
                offer: Offer {
                    duration_ns: 0,
                    ..offer.clone()
                },
                ..activation.clone()
            },
            sent,
            Decline::InvalidOffer,
        ),
    ];
    for (activation, solicitation, decline) in wrong {
        assert_eq!(
            declined(served.call(
                &runtime,
                Operation::InstallMaintenance {
                    exact,
                    activation: Box::new(activation),
                    solicitation,
                },
            )),
            decline
        );
    }
    // The client refuses a mismatched solicitation without sending it.
    assert_eq!(
        runtime.block_on(client.answer_solicitation(
            exact,
            activation.clone(),
            ConfirmationSolicitation {
                activation: moved(first.activation),
                ..first
            },
        )),
        Err(CallError::Declined(Decline::SolicitationMismatch))
    );
    assert_eq!(served.journal(), journal);
    assert_eq!(served.durable(), Some(ordinary));
    assert_eq!(served.deadline(&runtime, exact), ordinary);

    // A lost install reply still installs through the confirmed arm. Its
    // solicitation gets no answer, and a new one is answered with the same
    // activation on a fresh sample bound to the new ID.
    driver.advance(Duration::from_secs(1));
    served.lose_reply(
        &runtime,
        Operation::InstallMaintenance {
            exact,
            activation: Box::new(activation.clone()),
            solicitation: sent,
        },
    );
    assert_eq!(served.durable(), Some(prepared.deadline));
    served.wait_deadline(&runtime, exact, prepared.deadline);
    driver.advance(Duration::from_secs(1));
    let second = gate.solicit(host, request.id, controller(20)).unwrap();
    let answered = runtime
        .block_on(client.answer_solicitation(exact, activation.clone(), second))
        .unwrap();
    let (echoed, confirmation) = answered;
    assert_eq!(echoed, second);
    assert_eq!(confirmation.solicitation, second.id);
    assert_eq!(confirmation.offer, committed.position);
    assert_eq!(confirmation.activation, committed_activation.position);
    assert_eq!(confirmation.request, request.id);
    assert_eq!(confirmation.deadline.sent, prepared.deadline.sent.0);
    assert_eq!(confirmation.deadline.due, prepared.deadline.due.0);
    assert_eq!(
        confirmation.execution.generation,
        exact.execution.execution_generation
    );
    assert_eq!(served.durable(), Some(prepared.deadline));

    // The store's gate counts the reply relayed unchanged for the host.
    assert_eq!(
        gate.record(
            AuthenticatedMaintenanceConfirmation::from_authenticated(host, echoed, confirmation),
            controller(30),
        ),
        Ok(true)
    );
    // No qualified shutdown timing exists, so the gate never clears.
    assert_eq!(
        gate.decide(authority, &applied, None, SECOND, controller(40)),
        Err(PlannedShutdownBlock::NoQualifiedTiming)
    );
    assert_eq!(served.deadline(&runtime, exact), prepared.deadline);

    drop(served);
    runtime.block_on(async {
        std::sync::Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    });
}

/// Ordinary authority returns on the same generation after an installed
/// maintenance extension. The maintenance bound, the grant signer and the
/// controller clock samples are fixture values; the grants take the real
/// signed renewal path of the supervisor's `Record` and `Deliver`.
#[test]
fn ordinary_grants_resume_on_the_same_generation_after_an_installed_maintenance_extension() {
    let runtime = runtime();
    let (_directory, store, subject, work) = runtime.block_on(placed_cluster_vm_store());
    let driver = MemoryDriver::new(Uuid::nil());
    let (mut trial, exact) = admitted(&runtime, &store, subject, work, &driver);
    let ordinary = live_deadline(&mut trial, exact);
    let served = serve(&runtime, trial, exact);
    served.elapse_to(&driver, SECOND);
    let mut extension = extend(&runtime, &store, &served, exact, DURATION);
    let installed = extension.deadline;
    assert!(installed.due > ordinary.complete_by);
    extension.assert_no_qualified_timing(&runtime, &store, 30);

    // An ordinary grant during the extension cannot shorten the arm, in the
    // live session or on disk. A grant recorded now stays unused for later.
    served.elapse_to(&driver, 30 * SECOND);
    let (early_request, early) = served.grant(&runtime, exact, 3);
    assert_eq!(early_request.request.sent.0, 30 * SECOND);
    assert!(early_request.request.sent.0 + LEASE_DURATION_NS < installed.due.0);
    assert!(matches!(
        served.deliver(&runtime, exact, &early),
        Reply::Delivered
    ));
    let (stale_request, stale) = served.grant(&runtime, exact, 4);
    assert_ne!(
        early_request.request.challenge,
        stale_request.request.challenge
    );
    assert_eq!(served.deadline(&runtime, exact), installed);
    assert_eq!(served.durable(), Some(installed));

    // Past the ordinary completion bound the same generation still runs.
    served.elapse_to(&driver, ordinary.complete_by.0 + SECOND);
    assert_eq!(
        served.record(&runtime, exact).request.sent.0,
        ordinary.complete_by.0 + SECOND
    );
    assert_eq!(served.state(&runtime, exact), State::Running);
    assert_eq!(served.deadline(&runtime, exact), installed);
    served.elapse_to(&driver, installed.due.0 - 40 * SECOND);
    assert_eq!(served.state(&runtime, exact), State::Running);

    // Control returns: a fresh ordinary grant sent after the return, valid
    // beyond the maintenance deadline, replaces the installed arm.
    let (heartbeat, fresh) = served.grant(&runtime, exact, 5);
    assert_eq!(heartbeat.request.sent.0, installed.due.0 - 40 * SECOND);
    assert!(heartbeat.request.sent > installed.sent);
    assert!(matches!(
        served.deliver(&runtime, exact, &fresh),
        Reply::Delivered
    ));
    let returned = served.wait_sent(&runtime, exact, heartbeat.request.sent);
    // The ordinary lease from the new request, less the timer's rounding.
    let lease = heartbeat.request.sent.0 + LEASE_DURATION_NS;
    assert!(returned.due.0 <= lease && returned.due.0 + SECOND > lease);
    assert!(returned.due > installed.due);
    assert!(returned.complete_by > installed.complete_by);
    assert_eq!(served.durable(), Some(returned));

    // Neither a replay of the return nor the grant recorded earlier, nor a
    // tampered one, moves the arm, and the spent activation installs nothing.
    assert!(matches!(
        served.deliver(&runtime, exact, &fresh),
        Reply::Delivered
    ));
    assert!(matches!(
        served.deliver(&runtime, exact, &stale),
        Reply::Delivered
    ));
    let mut forged = SignedRenewal {
        envelope: fresh.envelope.clone(),
        signature: fresh.signature.clone(),
    };
    forged.signature[7] ^= 1;
    assert!(matches!(
        served.deliver(&runtime, exact, &forged),
        Reply::Refused(Refusal::InvalidGrant)
    ));
    assert_eq!(
        extension.answer(&runtime, &served, exact, 50),
        Err(coordinator::Failure::Call(
            exact.key.slot(),
            CallError::Declined(Decline::Supervisor)
        ))
    );
    assert_eq!(served.deadline(&runtime, exact), returned);
    assert_eq!(served.durable(), Some(returned));

    // Past the old maintenance cutoff and its stop tail the run continues.
    served.elapse_to(&driver, installed.complete_by.0 + SECOND);
    assert_eq!(
        served.record(&runtime, exact).request.sent.0,
        installed.complete_by.0 + SECOND
    );
    assert_eq!(served.state(&runtime, exact), State::Running);
    assert_eq!(served.deadline(&runtime, exact), returned);
    extension.assert_no_qualified_timing(&runtime, &store, 60);

    // A confirmed stop of the same generation, then cleanup.
    assert!(matches!(
        served.call(&runtime, Operation::Stop { exact }),
        Reply::Uncertain
    ));
    served.scope.store(2, std::sync::atomic::Ordering::Release);
    served.wait_state(&runtime, exact, State::Stopped);
    drop(served);
    runtime.block_on(async {
        std::sync::Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    });
}
