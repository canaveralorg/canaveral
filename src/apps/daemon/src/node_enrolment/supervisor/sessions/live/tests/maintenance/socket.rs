//! The maintenance operations over the real private session socket (D117,
//! D118): the session worker thread answers a `Client` that the socket
//! authenticates by UID, for a live session on the real run loop, supervisor
//! binding, durable record and memory driver watchdog. Lost replies are
//! frames sent on a connection that closes before its reply is read. The
//! maintenance bound is the test-only one; no shutdown timing is supplied.
use super::*;
use crate::node_enrolment::control::renewal_tests::{admit_heartbeat, placed_cluster_vm_store};
use crate::node_enrolment::supervisor::sessions::{
    maintenance::{
        log_id, Activation, CallError, Decline, Offer, Solicitation, MAX_OFFER_CHALLENGES,
    },
    Client,
};
use canaveral_store::replication::{
    AuthenticatedMaintenanceAcknowledgement, AuthenticatedMaintenanceConfirmation,
    ConfirmationSolicitation, LogPosition, MaintenanceAcknowledgement, MaintenanceAcknowledgements,
    MaintenanceHostRequests, MaintenanceProposal, PlannedShutdownBlock,
    PlannedShutdownConfirmations, RenewalInstant,
};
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
    let Lifecycle { root, live, .. } = trial;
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
    let key = Key {
        installation: subject.installation_id,
        epoch: 1,
        work,
    };
    let mut trial = Lifecycle::with_key(None, Some(driver.clone()), Some(key));
    trial.live.maintenance = Gate::qualified_for_test(Some(BOUND));
    let (exact, heartbeat) = trial.prepare(None);
    runtime.block_on(admit_heartbeat(&store, subject, heartbeat));
    let start = trial.start(exact, heartbeat, 5, 1_000);
    trial.live.apply(start).unwrap();
    trial.observe_until(exact, State::Running);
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
