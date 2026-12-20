//! The host maintenance coordinator over the real private session socket
//! (D118): live sessions on one host, each on its real run loop,
//! supervisor binding, durable record and memory driver watchdog, behind one
//! session worker. The offers and the activation come from a real replicated
//! store. A proxy in front of the socket loses, delays or forges chosen
//! replies after the supervisor answered them. The maintenance bound is the
//! test-only one.
use super::*;
use crate::node_enrolment::control::renewal_tests::{admit_heartbeat, placed_cluster_vm_store};
use crate::node_enrolment::read_frame;
use crate::node_enrolment::supervisor::sessions::{
    coordinator::{self, Mismatch, OfferMismatch, Pinned, Round, Unpinned},
    maintenance::{CallError, Decline},
    Client, Response, EXCHANGE,
};
use canaveral_domain::PermanentWork;
use canaveral_store::replication::{
    AppliedMaintenance, AuthenticatedMaintenanceAcknowledgement, CommittedMaintenanceOffer,
    ConfirmationSolicitation, LeaderCommandAuthority, MaintenanceAcknowledgement,
    MaintenanceAcknowledgements, MaintenanceHostRequests, MaintenanceProposal,
    PlannedShutdownConfirmations, SolicitationId as StoreSolicitationId,
};
use canaveral_store::SqliteStore;
use std::sync::Mutex;
use tokio::{net::UnixListener, runtime::Runtime};

mod hosts;

type Picks = Box<dyn Fn(&Operation) -> bool + Send>;

/// What the proxy does with the supervisor's reply to a picked call.
enum Action {
    /// Close the connection without the reply.
    Lose,
    /// Hold the reply past the client's exchange bound.
    Delay,
    /// Change the reply before relaying it.
    Forge(fn(&mut Reply)),
}

struct Fault {
    picks: Picks,
    skip: usize,
    action: Action,
}

/// Faults applied in order, each once, to the calls they pick.
#[derive(Clone, Default)]
struct Faults(Arc<Mutex<Vec<Fault>>>);

impl Faults {
    fn add(&self, picks: Picks, skip: usize, action: Action) {
        self.0.lock().unwrap().push(Fault {
            picks,
            skip,
            action,
        });
    }

    fn take(&self, operation: &Operation) -> Option<Action> {
        let mut faults = self.0.lock().unwrap();
        let index = faults.iter().position(|fault| (fault.picks)(operation))?;
        if faults[index].skip > 0 {
            faults[index].skip -= 1;
            return None;
        }
        Some(faults.remove(index).action)
    }

    fn pending(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

fn preparing(exact: Exact) -> Picks {
    Box::new(
        move |operation| matches!(operation, Operation::PrepareMaintenance { exact: e, .. } if *e == exact),
    )
}

fn installing(exact: Exact) -> Picks {
    Box::new(
        move |operation| matches!(operation, Operation::InstallMaintenance { exact: e, .. } if *e == exact),
    )
}

fn listing() -> Picks {
    Box::new(|operation| matches!(operation, Operation::List { .. }))
}

fn sessions(reply: &mut Reply) -> &mut Vec<SessionView> {
    match reply {
        Reply::Sessions { sessions, .. } => sessions,
        reply => panic!("expected sessions: {reply:?}"),
    }
}

fn preparation(reply: &mut Reply) -> &mut canaveral_supervisor::PreparedMaintenance {
    match reply {
        Reply::MaintenancePrepared(prepared) => prepared,
        reply => panic!("expected a preparation: {reply:?}"),
    }
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// Running sessions on one host behind its session worker, reached
/// through the proxy, with the heartbeat each prepared.
struct Host<const N: usize = 2> {
    _root: tempfile::TempDir,
    client: Client,
    faults: Faults,
    driver: MemoryDriver,
    exacts: [Exact; N],
    heartbeats: [Heartbeat; N],
    ordinary: [Deadline; N],
    authorities: [PathBuf; N],
}

/// The store's placed work and a second work item on the same host.
fn keys(installation: Uuid, work: PermanentWork) -> [Key; 2] {
    let first = Key {
        installation,
        epoch: 1,
        work,
    };
    let mut second = first;
    second.work.permit.id += 1;
    second.work.object.id = Uuid::new_v4();
    [first, second]
}

fn run(trial: &mut Lifecycle, key: Key) -> (Exact, Heartbeat) {
    trial.key = key;
    let (exact, heartbeat) = trial.prepare(None);
    let start = trial.start(exact, heartbeat, 5, u64::MAX / 2);
    trial.live.apply(start).unwrap();
    trial.observe_until(exact, State::Running);
    (exact, heartbeat)
}

fn host<const N: usize>(runtime: &Runtime, gate: Gate, keys: [Key; N]) -> Host<N> {
    let driver = MemoryDriver::new(Uuid::nil());
    let mut trial = Lifecycle::with_key(None, Some(driver.clone()), Some(keys[0]));
    trial.live.maintenance = gate;
    let runs = keys.map(|key| run(&mut trial, key));
    let exacts = runs.map(|(exact, _)| exact);
    let heartbeats = runs.map(|(_, heartbeat)| heartbeat);
    let ordinary = exacts.map(|exact| live_deadline(&mut trial, exact));
    let authorities = exacts.map(|exact| authority_path(&trial, exact));
    let Lifecycle { root, live, .. } = trial;
    let (send, receive) = mpsc::sync_channel::<Job>(8);
    std::thread::spawn(move || live.drive(receive));
    let worker = Worker(send);
    let backend = root.path().join("sessions.sock");
    let front = root.path().join("proxy.sock");
    let uid = rustix::process::geteuid().as_raw();
    let (listener, proxy) = runtime.block_on(async {
        (
            UnixListener::bind(&backend).unwrap(),
            UnixListener::bind(&front).unwrap(),
        )
    });
    // The session worker answers connections in turn.
    runtime.spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            let _ = worker.answer(connection, uid).await;
        }
    });
    let faults = Faults::default();
    let picked = faults.clone();
    runtime.spawn(async move {
        while let Ok((mut connection, _)) = proxy.accept().await {
            let (faults, backend) = (picked.clone(), backend.clone());
            tokio::spawn(async move {
                let Ok(frame) = read_frame::<Frame>(&mut connection, FRAME_LIMIT).await else {
                    return;
                };
                let action = match &frame {
                    Frame::V2(call) => faults.take(&call.operation),
                    _ => None,
                };
                let mut socket = UnixStream::connect(&backend).await.unwrap();
                write_frame(&mut socket, &frame, FRAME_LIMIT).await.unwrap();
                let Ok(mut response) = read_frame::<Response>(&mut socket, FRAME_LIMIT).await
                else {
                    return;
                };
                match action {
                    None => {}
                    Some(Action::Lose) => return,
                    Some(Action::Delay) => {
                        tokio::time::sleep(EXCHANGE + Duration::from_secs(1)).await;
                        return;
                    }
                    Some(Action::Forge(forge)) => forge(&mut response.reply),
                }
                let _ = write_frame(&mut connection, &response, FRAME_LIMIT).await;
            });
        }
    });
    let client = runtime.block_on(Client::connect(front, uid)).unwrap();
    Host {
        _root: root,
        client,
        faults,
        driver,
        exacts,
        heartbeats,
        ordinary,
        authorities,
    }
}

impl<const N: usize> Host<N> {
    /// Each supervisor's maintenance journal: its request and preparation.
    fn journals(&self) -> [Option<Vec<u8>>; N] {
        self.authorities
            .clone()
            .map(|path| std::fs::read(path.with_extension("maintenance")).ok())
    }

    fn durable(&self) -> [Option<Deadline>; N] {
        self.authorities.clone().map(|path| {
            canaveral_supervisor::FileStore::new(path)
                .load()
                .unwrap()
                .deadline
        })
    }

    fn deadline(&self, runtime: &Runtime, exact: Exact) -> Deadline {
        match runtime.block_on(self.client.call(Operation::Observe { exact })) {
            Ok(Reply::Live {
                deadline: Some(deadline),
                ..
            }) => deadline,
            reply => panic!("expected a live deadline: {reply:?}"),
        }
    }

    /// Neither the durable record nor the live arm moved.
    fn assert_ordinary(&self, runtime: &Runtime) {
        assert_eq!(self.durable(), self.ordinary.map(Some));
        for (exact, ordinary) in self.exacts.into_iter().zip(self.ordinary) {
            assert_eq!(self.deadline(runtime, exact), ordinary);
        }
    }
}

async fn commit(
    store: &SqliteStore,
    authority: LeaderCommandAuthority,
    host: canaveral_domain::NodeActor,
    challenges: Vec<Uuid>,
) -> CommittedMaintenanceOffer {
    store
        .commit_maintenance_offer(
            authority,
            MaintenanceProposal {
                hosts: vec![MaintenanceHostRequests { host, challenges }],
                duration_ns: DURATION,
            },
        )
        .await
        .unwrap()
        .unwrap()
}

fn shutdown(runtime: &Runtime, store: Arc<SqliteStore>) {
    runtime.block_on(async {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    });
}

#[test]
fn a_closed_gate_collects_nothing_from_either_session() {
    let runtime = runtime();
    let fixture = super::super::super::super::tests::fixture(6, Uuid::nil(), State::Prepared);
    let host = host(
        &runtime,
        Gate::default(),
        keys(fixture.exact.key.installation, fixture.exact.key.work),
    );
    let [first, second] = host.exacts;
    host.driver.advance(Duration::from_secs(1));
    let pinned = Pinned::new(first.execution.node, [first, second]).unwrap();
    assert_eq!(
        runtime
            .block_on(Round::collect(&host.client, pinned))
            .unwrap_err(),
        coordinator::Failure::Call(first.key.slot(), CallError::Declined(Decline::Closed))
    );
    assert_eq!(host.journals(), [None, None]);
    host.assert_ordinary(&runtime);
}

#[test]
fn one_acknowledgement_follows_every_pinned_execution_preparing_the_same_offer() {
    use coordinator::Failure::{Call, Inventory, Offer, Unverified};
    let runtime = runtime();
    let (_directory, store, subject, work) = runtime.block_on(placed_cluster_vm_store());
    let host = host(
        &runtime,
        Gate::qualified_for_test(Some(BOUND)),
        keys(subject.installation_id, work),
    );
    let [a, b] = host.exacts;
    let node = a.execution.node;
    let client = &host.client;
    host.driver.advance(Duration::from_secs(1));
    let collect = |pinned: Pinned| runtime.block_on(Round::collect(client, pinned));

    // A stale pin collects nothing: an unpinned live session, another
    // execution in a pinned slot, or a pinned execution the supervisor does
    // not run.
    let mut changed = b;
    changed.execution.execution_generation = Uuid::new_v4();
    let mut absent = b;
    absent.key.work.permit.id += 10;
    absent.execution.execution_generation = Uuid::new_v4();
    let stale = [
        (vec![a], Mismatch::Extra(b.key.slot())),
        (vec![a, changed], Mismatch::Changed(b.key.slot())),
        (vec![a, b, absent], Mismatch::Missing(absent.key.slot())),
    ];
    for (executions, mismatch) in stale {
        let pinned = Pinned::new(node, executions).unwrap();
        assert_eq!(collect(pinned).unwrap_err(), Inventory(mismatch));
    }
    assert_eq!(host.journals(), [None, None]);

    let mut round = collect(Pinned::new(node, [a, b]).unwrap()).unwrap();
    let requests = round.requests();
    let (first, second) = (
        round.request(a.key.slot()).unwrap(),
        round.request(b.key.slot()).unwrap(),
    );
    let mut challenges = vec![first.id, second.id];
    challenges.sort();
    assert_eq!(requests.host, node);
    assert_eq!(requests.challenges, challenges);
    let collected = host.journals();
    assert!(collected.iter().all(Option::is_some));

    // Offers that miss a challenge or add one, both committed, and edits of
    // the real offer that name another incarnation or this host twice, are
    // refused before anything is sent, as is a bound that does not cover the
    // duration and the missing bound every build has.
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();
    let missing = runtime.block_on(commit(&store, authority, node, vec![first.id]));
    let mut widened = challenges.clone();
    widened.push(Uuid::from_u128(u128::MAX));
    let extra = runtime.block_on(commit(&store, authority, node, widened));
    let offer = runtime.block_on(commit(&store, authority, node, challenges.clone()));
    let mut other_incarnation = offer.clone();
    other_incarnation.proposal.hosts[0].host.incarnation += 1;
    let mut twice = offer.clone();
    twice.proposal.hosts.push(twice.proposal.hosts[0].clone());
    let short = MaintenanceClockBound::qualified(SECOND, DURATION - 1);
    let mut prepare = |offer: &CommittedMaintenanceOffer, bound| {
        runtime.block_on(round.prepare(client, offer, bound))
    };
    assert_eq!(prepare(&offer, None), Err(coordinator::Failure::Closed));
    let refused = [
        (&missing, BOUND, OfferMismatch::Challenges),
        (&extra, BOUND, OfferMismatch::Challenges),
        (&other_incarnation, BOUND, OfferMismatch::NotNamed),
        (&twice, BOUND, OfferMismatch::NotNamed),
        (&offer, short, OfferMismatch::NotCovered),
    ];
    for (offer, bound, mismatch) in refused {
        assert_eq!(prepare(offer, Some(bound)), Err(Offer(mismatch)));
    }
    assert_eq!(host.journals(), collected);

    // A forged preparation never counts, though the supervisor durably
    // prepared before the reply was changed: another challenge digest, then
    // a deadline charged with less than the bound.
    host.faults.add(
        preparing(a),
        0,
        Action::Forge(|reply| preparation(reply).challenges[0] ^= 1),
    );
    assert_eq!(prepare(&offer, Some(BOUND)), Err(Unverified(a.key.slot())));
    let journals = host.journals();
    assert_ne!(journals[0], collected[0]);
    assert_eq!(journals[1], collected[1]);
    host.faults.add(
        preparing(b),
        0,
        Action::Forge(|reply| {
            let deadline = &mut preparation(reply).deadline;
            deadline.due = Instant(deadline.due.0 + 1);
        }),
    );
    assert_eq!(prepare(&offer, Some(BOUND)), Err(Unverified(b.key.slot())));
    let prepared = host.journals();
    assert_ne!(prepared[1], collected[1]);

    // A lost reply and one that outlasts the exchange bound are uncertain.
    host.faults.add(preparing(b), 0, Action::Lose);
    assert_eq!(
        prepare(&offer, Some(BOUND)),
        Err(Call(b.key.slot(), CallError::Uncertain))
    );
    host.faults.add(preparing(a), 0, Action::Delay);
    let began = std::time::Instant::now();
    assert_eq!(
        prepare(&offer, Some(BOUND)),
        Err(Call(a.key.slot(), CallError::Uncertain))
    );
    assert!(began.elapsed() >= EXCHANGE);

    // A session that turns uncertain after both preparations, or a list that
    // names one twice, still yields nothing.
    host.faults.add(
        listing(),
        1,
        Action::Forge(|reply| sessions(reply)[1].state = State::Uncertain),
    );
    assert_eq!(
        prepare(&offer, Some(BOUND)),
        Err(Inventory(Mismatch::Uncertain(b.key.slot())))
    );
    host.faults.add(
        listing(),
        1,
        Action::Forge(|reply| {
            let sessions = sessions(reply);
            sessions.push(sessions[0]);
        }),
    );
    assert_eq!(
        prepare(&offer, Some(BOUND)),
        Err(Inventory(Mismatch::Duplicate(a.key.slot())))
    );
    // Every retry re-confirmed the same durable preparations.
    assert_eq!(host.journals(), prepared);
    host.assert_ordinary(&runtime);

    // An unpinned stopped session holds no authority. The retry returns the
    // host's one acknowledgement, and a repeat sends nothing.
    host.faults.add(
        listing(),
        0,
        Action::Forge(|reply| {
            let sessions = sessions(reply);
            let mut stopped = sessions[1];
            stopped.exact.key.work.permit.id += 100;
            stopped.state = State::Stopped;
            sessions.push(stopped);
        }),
    );
    let acknowledgement = prepare(&offer, Some(BOUND)).unwrap();
    assert_eq!(
        acknowledgement,
        MaintenanceAcknowledgement {
            host: node,
            offer: offer.position,
            challenges: challenges.clone(),
        }
    );
    assert_eq!(host.faults.pending(), 0);
    host.faults.add(preparing(a), 0, Action::Lose);
    assert_eq!(prepare(&offer, Some(BOUND)), Ok(acknowledgement.clone()));
    assert_eq!(host.faults.pending(), 1);
    host.faults.clear();
    assert_eq!(host.journals(), prepared);
    host.assert_ordinary(&runtime);

    // The controller counts it once and activates the offer.
    let mut acknowledgements = MaintenanceAcknowledgements::new(offer.clone());
    let relayed = || {
        AuthenticatedMaintenanceAcknowledgement::from_authenticated(node, acknowledgement.clone())
    };
    assert_eq!(acknowledgements.record(relayed()), Ok(true));
    assert_eq!(acknowledgements.record(relayed()), Ok(false));
    assert!(acknowledgements.complete());
    let activation = runtime
        .block_on(store.commit_maintenance_activation(authority, &acknowledgements))
        .unwrap()
        .unwrap();

    // Each execution installs on its own solicitation. One for a request
    // outside the round, or for an offer the round did not acknowledge, is
    // refused before sending. A lost install reply is answered on a new
    // solicitation.
    let solicit = |request: Uuid| ConfirmationSolicitation {
        id: StoreSolicitationId::new(Uuid::new_v4()).unwrap(),
        authority,
        host: node,
        request,
        offer: offer.position,
        activation: activation.position,
    };
    let answer = |offer: &CommittedMaintenanceOffer, solicitation| {
        runtime.block_on(round.answer(client, offer, &activation, solicitation))
    };
    assert_eq!(
        answer(&offer, solicit(Uuid::new_v4())),
        Err(Offer(OfferMismatch::Solicitation))
    );
    assert_eq!(
        answer(&extra, solicit(first.id)),
        Err(Offer(OfferMismatch::NotAcknowledged))
    );
    host.faults.add(installing(b), 0, Action::Lose);
    assert_eq!(
        answer(&offer, solicit(second.id)),
        Err(Call(b.key.slot(), CallError::Uncertain))
    );
    let mut installed = Vec::new();
    for (exact, request) in [(a, first), (b, second)] {
        let sent = solicit(request.id);
        let (echoed, confirmation) = answer(&offer, sent).unwrap();
        assert_eq!(echoed, sent);
        assert_eq!(confirmation.solicitation, sent.id);
        assert_eq!(confirmation.request, request.id);
        assert_eq!(confirmation.offer, offer.position);
        assert_eq!(confirmation.activation, activation.position);
        assert_eq!(
            confirmation.execution.generation,
            exact.execution.execution_generation
        );
        installed.push(confirmation.deadline);
    }
    let durable = host.durable();
    for (deadline, installed) in durable.iter().zip(&installed) {
        let deadline = deadline.unwrap();
        assert_eq!(
            (deadline.sent.0, deadline.due.0),
            (installed.sent, installed.due)
        );
    }
    for (index, ordinary) in host.ordinary.iter().enumerate() {
        assert!(durable[index].unwrap().due > ordinary.due);
    }

    drop(host);
    shutdown(&runtime, store);
}

#[test]
fn concurrent_rounds_and_a_session_lost_midway_yield_no_acknowledgement() {
    use coordinator::Failure::{Call, Inventory};
    let runtime = runtime();
    let (_directory, store, subject, work) = runtime.block_on(placed_cluster_vm_store());
    let host = host(
        &runtime,
        Gate::qualified_for_test(Some(BOUND)),
        keys(subject.installation_id, work),
    );
    let [a, b] = host.exacts;
    let node = a.execution.node;
    let client = &host.client;
    host.driver.advance(Duration::from_secs(1));
    let pinned = || Pinned::new(node, [a, b]).unwrap();
    let collect = || runtime.block_on(Round::collect(client, pinned()));
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();

    // A second round replaces each request before the first prepares, so
    // the first round's offer prepares nothing.
    let mut earlier = collect().unwrap();
    let mut later = collect().unwrap();
    let replaced = host.journals();
    let offer = runtime.block_on(commit(
        &store,
        authority,
        node,
        earlier.requests().challenges,
    ));
    assert_eq!(
        runtime.block_on(earlier.prepare(client, &offer, Some(BOUND))),
        Err(Call(a.key.slot(), CallError::Declined(Decline::Declined)))
    );
    assert_eq!(host.journals(), replaced);

    // Lists that add a live session for another incarnation or an unpinned
    // running one yield nothing.
    let offer = runtime.block_on(commit(&store, authority, node, later.requests().challenges));
    type Forgery = fn(&mut Reply);
    let forged: [(Forgery, Mismatch); 2] = [
        (
            |reply| {
                let sessions = sessions(reply);
                let mut other = sessions[1];
                other.exact.key.work.permit.id += 100;
                other.exact.execution.node.incarnation += 1;
                sessions.push(other);
            },
            Mismatch::OtherHost(Slot {
                permit: b.key.work.permit.id + 100,
                ..b.key.slot()
            }),
        ),
        (
            |reply| {
                let sessions = sessions(reply);
                let mut extra = sessions[1];
                extra.exact.key.work.permit.id += 100;
                sessions.push(extra);
            },
            Mismatch::Extra(Slot {
                permit: b.key.work.permit.id + 100,
                ..b.key.slot()
            }),
        ),
    ];
    for (forge, mismatch) in forged {
        host.faults.add(listing(), 0, Action::Forge(forge));
        assert_eq!(
            runtime.block_on(later.prepare(client, &offer, Some(BOUND))),
            Err(Inventory(mismatch))
        );
    }
    assert_eq!(host.journals(), replaced);

    // Both prepare, but the reply for the second is lost. The durable
    // preparation keeps the supervisor from issuing a new request, so a new
    // round cannot start over it.
    host.faults.add(preparing(b), 0, Action::Lose);
    assert_eq!(
        runtime.block_on(later.prepare(client, &offer, Some(BOUND))),
        Err(Call(b.key.slot(), CallError::Uncertain))
    );
    let prepared = host.journals();
    assert!(prepared
        .iter()
        .zip(&replaced)
        .all(|(prepared, replaced)| prepared != replaced));
    assert_eq!(
        collect().unwrap_err(),
        Call(a.key.slot(), CallError::Declined(Decline::Declined))
    );
    assert_eq!(host.journals(), prepared);

    // The second session stops before the retry: no acknowledgement, and
    // the first keeps its durable preparation and ordinary arm.
    assert!(matches!(
        runtime.block_on(client.call(Operation::Stop { exact: b })),
        Ok(Reply::Uncertain)
    ));
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while matches!(
        runtime.block_on(client.call(Operation::Observe { exact: b })),
        Ok(Reply::Live { session, .. }) if session.state == State::Running
    ) {
        assert!(
            std::time::Instant::now() < until,
            "the session kept running"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let failure = runtime.block_on(later.prepare(client, &offer, Some(BOUND)));
    assert!(
        matches!(
            failure,
            Err(Inventory(Mismatch::Uncertain(slot) | Mismatch::NotRunning(slot)))
                if slot == b.key.slot()
        ),
        "{failure:?}"
    );
    assert_eq!(host.journals()[0], prepared[0]);
    assert_eq!(host.durable()[0], Some(host.ordinary[0]));
    assert_eq!(host.deadline(&runtime, a), host.ordinary[0]);

    drop(host);
    shutdown(&runtime, store);
}

#[test]
fn a_pin_derived_from_the_applied_snapshot_names_exactly_the_committed_execution() {
    use coordinator::Failure::{Inventory, Snapshot};
    let runtime = runtime();
    let (_directory, store, subject, work) = runtime.block_on(placed_cluster_vm_store());
    let [key, _] = keys(subject.installation_id, work);
    let host = host(&runtime, Gate::qualified_for_test(Some(BOUND)), [key]);
    let [a] = host.exacts;
    let node = a.execution.node;
    let installation = subject.installation_id;
    let generation = a.execution.execution_generation;
    let client = &host.client;
    host.driver.advance(Duration::from_secs(1));
    let applied = || runtime.block_on(store.applied_maintenance()).unwrap();
    let derive = |host: NodeActor, epoch: u64, applied: &AppliedMaintenance| {
        runtime.block_on(Pinned::derive(client, host, installation, epoch, applied))
    };

    // Placed and permitted but not admitted: the permit may still be
    // admitted on this host, so nothing is pinned.
    let placed = applied();
    assert_eq!(placed.protected_executions().count(), 0);
    assert_eq!(placed.in_flight_placements(), [node]);
    assert_eq!(derive(node, 1, &placed), Err(Snapshot(Unpinned::Pending)));

    // The store admits the exact execution the session runs.
    runtime.block_on(admit_heartbeat(&store, subject, host.heartbeats[0]));
    let admitted = applied();
    assert_eq!(
        admitted.protected_executions().copied().collect::<Vec<_>>(),
        [a.execution]
    );
    assert_eq!(
        admitted.protected_placements().collect::<Vec<_>>(),
        [(
            a.execution,
            a.key.work.permit.id,
            canaveral_domain::LeaseBinding::Vm
        )]
    );
    assert!(admitted.in_flight_placements().is_empty());
    let pinned = derive(node, 1, &admitted).unwrap();
    assert_eq!(pinned, Pinned::new(node, [a]).unwrap());

    // Another incarnation of this host or another epoch pins nothing from
    // the same snapshot, nor does a listing that does not run exactly the
    // committed execution under a key that names it, or that adds a live
    // uncommitted session.
    let rebooted = NodeActor {
        incarnation: node.incarnation + 1,
        ..node
    };
    assert_eq!(
        derive(rebooted, 1, &admitted),
        Err(Snapshot(Unpinned::StaleHost(node)))
    );
    assert_eq!(
        derive(node, 2, &admitted),
        Err(Snapshot(Unpinned::OtherInstallation(generation)))
    );
    type Forgery = fn(&mut Reply);
    let extra = Slot {
        permit: a.key.work.permit.id + 100,
        ..a.key.slot()
    };
    let forged: [(Forgery, coordinator::Failure); 7] = [
        (
            |reply| sessions(reply).clear(),
            Snapshot(Unpinned::Unlisted(generation)),
        ),
        (
            |reply| sessions(reply)[0].state = State::Uncertain,
            Inventory(Mismatch::Uncertain(a.key.slot())),
        ),
        (
            |reply| sessions(reply)[0].state = State::Stopped,
            Inventory(Mismatch::NotRunning(a.key.slot())),
        ),
        (
            |reply| sessions(reply)[0].exact.execution.boot_origin = Uuid::new_v4(),
            Inventory(Mismatch::Changed(a.key.slot())),
        ),
        (
            |reply| sessions(reply)[0].exact.key.work.object.id = Uuid::new_v4(),
            Inventory(Mismatch::Unbound(a.key.slot())),
        ),
        // All execution fields agree. Only the permit differs.
        (
            |reply| sessions(reply)[0].exact.key.work.permit.id += 100,
            Inventory(Mismatch::Unbound(extra)),
        ),
        (
            |reply| {
                let sessions = sessions(reply);
                let mut other = sessions[0];
                other.exact.key.work.permit.id += 100;
                other.exact.execution.execution_generation = Uuid::new_v4();
                sessions.push(other);
            },
            Inventory(Mismatch::Extra(extra)),
        ),
    ];
    for (forge, failure) in forged {
        host.faults.add(listing(), 0, Action::Forge(forge));
        assert_eq!(derive(node, 1, &admitted), Err(failure));
    }
    assert_eq!(host.faults.pending(), 0);
    assert_eq!(host.journals(), [None]);
    host.assert_ordinary(&runtime);

    // The derived pin carries the round: one request per committed
    // execution, an acknowledgement the store counts, and an activation
    // whose offer covers the applied inventory at the planned shutdown gate.
    let mut round = runtime.block_on(Round::collect(client, pinned)).unwrap();
    let request = round.request(a.key.slot()).unwrap();
    assert_eq!(
        round.requests(),
        MaintenanceHostRequests {
            host: node,
            challenges: vec![request.id],
        }
    );
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();
    let offer = runtime.block_on(commit(&store, authority, node, vec![request.id]));
    let acknowledgement = runtime
        .block_on(round.prepare(client, &offer, Some(BOUND)))
        .unwrap();
    let mut acknowledgements = MaintenanceAcknowledgements::new(offer.clone());
    assert_eq!(
        acknowledgements.record(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
            node,
            acknowledgement
        )),
        Ok(true)
    );
    assert!(acknowledgements.complete());
    runtime
        .block_on(store.commit_maintenance_activation(authority, &acknowledgements))
        .unwrap()
        .unwrap();
    assert!(PlannedShutdownConfirmations::new(authority, &applied()).is_ok());
    host.assert_ordinary(&runtime);

    drop(host);
    shutdown(&runtime, store);
}
