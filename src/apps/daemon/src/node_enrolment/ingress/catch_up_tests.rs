//! Proof 9 at message level. The mesh grant comes from the worker's revision
//! state machine and its in-memory data plane. The ingress driver and the
//! forwarding reactor are the production ones and carry loopback TCP between
//! real clients and backends. Control and the mesh plan service are replaced
//! by replies the test holds back, drops or delivers.

use super::*;
use crate::node_enrolment::mesh::tests::{peer_plan, Machine};
use canaverald::ingress::{
    BoundAddress, BoundPort, Connector, GateWindow, PreparedPorts, MAX_SNAPSHOT_AGE,
};
use std::{
    cell::{Cell, RefCell},
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
};

const REVOKED: Uuid = Uuid::from_u128(3);
const RETAINED: Uuid = Uuid::from_u128(4);
const LIMIT: Duration = Duration::from_secs(5);
const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;

struct SharedClock {
    boot: Uuid,
    nanos: AtomicU64,
}

impl Clock for SharedClock {
    fn sample(&self) -> Option<(Uuid, u64)> {
        Some((self.boot, self.nanos.load(Ordering::SeqCst)))
    }
}

fn nanos(at: Duration) -> u64 {
    at.as_nanos().try_into().unwrap()
}

struct LoopbackConnector;

impl Connector for LoopbackConnector {
    fn connect<'a>(
        &'a self,
        _: &'a IngressPublication,
        backend: IngressBackend,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<TcpStream>> + Send + 'a>> {
        Box::pin(TcpStream::connect((backend.address, backend.port)))
    }
}

fn listen(address: SocketAddr) -> std::net::TcpListener {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    // The listener returns on its old port after the reactor closed it.
    socket.set_reuseaddr(true).unwrap();
    socket.bind(address).unwrap();
    socket.listen(16).unwrap().into_std().unwrap()
}

type Gated = BTreeSet<(Object, u64)>;

/// Stands in for the Linux adapter. As there, a remote backend is gated only
/// while its host is behind the mesh plan under a live grant, admission ends
/// at the snapshot age and flows end at the first backend, grant or lease
/// cutoff. That adapter runs only in the Linux fixture job.
struct MeshGatedPlatform {
    mesh_hosts: Mutex<BTreeSet<Uuid>>,
    reserved: Mutex<BTreeMap<SocketAddr, std::net::TcpListener>>,
    prepared: mpsc::UnboundedSender<(u64, Gated)>,
}

impl MeshGatedPlatform {
    fn observe(&self, machine: &Machine<'_>) {
        *self.mesh_hosts.lock().unwrap() = if machine.grant().is_some() {
            machine.peers()
        } else {
            BTreeSet::new()
        };
    }
}

impl Platform for MeshGatedPlatform {
    fn connector(&self) -> Arc<dyn Connector> {
        Arc::new(LoopbackConnector)
    }

    fn prepare<'a>(
        &'a self,
        projection: &'a IngressProjection,
        horizon: Horizon,
        already_bound: &'a [BoundAddress],
    ) -> Pin<Box<dyn Future<Output = std::io::Result<PreparedPorts>> + Send + 'a>> {
        let hosts = self.mesh_hosts.lock().unwrap().clone();
        let after = |seconds: u64| {
            horizon
                .sent_nanos
                .saturating_add(seconds.saturating_mul(1_000_000_000))
        };
        let attachment = after(
            projection
                .grant_deadline
                .saturating_sub(projection.clock)
                .saturating_sub(INGRESS_ACTIVATION_MARGIN_SECONDS),
        )
        .min(horizon.lease_deadline_nanos);
        let admission = horizon
            .sent_nanos
            .saturating_add(nanos(MAX_SNAPSHOT_AGE))
            .min(attachment);
        let mut gates = BTreeMap::new();
        let mut ports = Vec::new();
        for publication in &projection.publications {
            let eligible: Vec<_> = publication
                .backends
                .iter()
                .filter(|backend| hosts.contains(&backend.node.node_id))
                .collect();
            let Some(flow_until) = eligible
                .iter()
                .map(|backend| after(backend.valid_until.saturating_sub(projection.clock)))
                .min()
            else {
                continue;
            };
            let flow_until = flow_until.min(attachment);
            for backend in eligible {
                gates.insert(
                    (publication.route, backend.permit),
                    GateWindow {
                        accept_until: admission.min(flow_until),
                        flow_until,
                    },
                );
            }
            let listener = IngressRetirement {
                route: publication.route,
                generation: publication.generation,
            };
            for ip in &publication.addresses {
                let address = SocketAddr::new(*ip, publication.port);
                if already_bound
                    .iter()
                    .any(|bound| bound.listener == listener && bound.address == address)
                {
                    continue;
                }
                let reserved = self.reserved.lock().unwrap().remove(&address);
                ports.push(BoundPort {
                    route: publication.route,
                    generation: publication.generation,
                    listener: reserved.unwrap_or_else(|| listen(address)),
                });
            }
        }
        self.prepared
            .send((projection.revision, gates.keys().copied().collect()))
            .unwrap();
        Box::pin(std::future::ready(Ok(PreparedPorts {
            ports,
            gates,
            address_in_use: BTreeSet::new(),
        })))
    }

    fn withdrawn(
        &self,
        _: IngressRetirement,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + '_>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

async fn step<T>(events: &mut mpsc::UnboundedReceiver<T>, name: &str) -> T {
    tokio::time::timeout(Duration::from_secs(30), events.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {name}"))
        .unwrap_or_else(|| panic!("driver closed the channel before {name}"))
}

/// Connect through `address` and return the client, the backend end it
/// reached and that backend's index, after the tag crossed both ways.
async fn admit(
    address: SocketAddr,
    backends: [&TcpListener; 2],
    tag: &[u8],
) -> (TcpStream, TcpStream, usize) {
    let mut client = tokio::time::timeout(LIMIT, TcpStream::connect(address))
        .await
        .unwrap()
        .unwrap();
    client.write_all(tag).await.unwrap();
    let (mut server, index) = tokio::time::timeout(LIMIT, async {
        tokio::select! {
            accepted = backends[0].accept() => (accepted.unwrap().0, 0),
            accepted = backends[1].accept() => (accepted.unwrap().0, 1),
        }
    })
    .await
    .expect("no backend received the admitted connection");
    let mut received = vec![0; tag.len()];
    tokio::time::timeout(LIMIT, server.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, tag);
    server.write_all(tag).await.unwrap();
    tokio::time::timeout(LIMIT, client.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, tag);
    (client, server, index)
}

async fn relays(client: &mut TcpStream, server: &mut TcpStream, tag: &[u8]) {
    let mut received = vec![0; tag.len()];
    client.write_all(tag).await.unwrap();
    tokio::time::timeout(LIMIT, server.read_exact(&mut received))
        .await
        .expect("an established stream stopped before the lease deadline")
        .unwrap();
    assert_eq!(received, tag);
    server.write_all(tag).await.unwrap();
    tokio::time::timeout(LIMIT, client.read_exact(&mut received))
        .await
        .expect("an established stream stopped before the lease deadline")
        .unwrap();
    assert_eq!(received, tag);
}

async fn closed(stream: &mut TcpStream) {
    let result = tokio::time::timeout(LIMIT, stream.read(&mut [0]))
        .await
        .expect("a stream kept forwarding past the lease deadline");
    assert!(matches!(result, Ok(0) | Err(_)), "stream kept forwarding");
}

/// The reactor's sweep closes listeners within one watch interval.
async fn refused(address: SocketAddr) {
    tokio::time::timeout(LIMIT, async {
        while TcpStream::connect(address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a listener stayed open");
}

async fn silent(backend: &TcpListener) {
    assert!(
        tokio::time::timeout(Duration::from_millis(300), backend.accept())
            .await
            .is_err(),
        "a closed route reached a backend"
    );
}

fn listening(request: &Request, generations: &[u64]) {
    let Request::Snapshot {
        observations: IngressObservations(states),
        ..
    } = request
    else {
        panic!("expected a snapshot request");
    };
    let expected = if generations.is_empty() {
        BTreeMap::new()
    } else {
        BTreeMap::from([(IngressRuntimeState::Listening, generations.to_vec())])
    };
    assert_eq!(states, &expected);
}

// Snapshot requests await a challenge acknowledgement from the reactor
// thread, which runs on real time. Only the boot clocks are manual.
#[tokio::test]
async fn ingress_forwards_only_retained_backends_after_expiry_and_complete_catch_up() {
    let directory = tempfile::tempdir().unwrap();
    let mesh_state = tempfile::tempdir().unwrap();
    let recipient = SubjectId {
        installation_id: Uuid::from_u128(1),
        node_id: Uuid::from_u128(2),
        incarnation: 1,
    };
    // The issuer is modelled as a local controller, so the grant depends
    // only on the worker's gate, deadline and revision.
    let controller = recipient.actor();
    let time = Cell::new(Duration::from_secs(3));
    let machine = RefCell::new(Machine::fresh(mesh_state.path(), recipient, &time));
    let clock = Arc::new(SharedClock {
        boot: machine.borrow().boot(),
        nanos: AtomicU64::new(nanos(time.get())),
    });
    let set = |at: Duration| {
        time.set(at);
        clock.nanos.store(nanos(at), Ordering::SeqCst);
    };

    let project = ProjectScope {
        organisation_id: Uuid::from_u128(5),
        project_id: Uuid::from_u128(6),
    };
    let route = |id| Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Route,
        },
        id: Uuid::from_u128(id),
    };
    // Route `retained` has a backend on each host. Route `revoked` has its
    // only backend on the host whose mesh key control revokes.
    let (retained, revoked) = (route(7), route(8));
    let revoked_backend = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let retained_backend = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let backends = [&revoked_backend, &retained_backend];
    let backend = |permit, host, listener: &TcpListener, valid_until| IngressBackend {
        permit,
        node: NodeActor {
            node_id: host,
            incarnation: 1,
        },
        slice_generation: 1,
        slice_base: "10.128.0.0".parse().unwrap(),
        address: LOOPBACK,
        port: listener.local_addr().unwrap().port(),
        valid_until,
    };
    let reserve = || listen(SocketAddr::from((LOOPBACK, 0)));
    let (retained_listener, revoked_listener) = (reserve(), reserve());
    let retained_address = retained_listener.local_addr().unwrap();
    let revoked_address = revoked_listener.local_addr().unwrap();
    let publication = |route, generation, address: SocketAddr, backends| IngressPublication {
        route,
        generation,
        port: address.port(),
        addresses: vec![address.ip()],
        assignment_id: Uuid::from_u128(20 + u128::from(generation)),
        source: LOOPBACK,
        source_slice_generation: 1,
        project_connections: 4,
        backends,
    };
    // Every snapshot below still lists the revoked host's permits, the worst
    // case for a control projection that has not dropped them.
    let projection = |revision, clock: u64| IngressProjection {
        version: INGRESS_PROJECTION_VERSION,
        node: recipient.actor(),
        revision,
        clock,
        grant_deadline: clock + 35,
        limits: IngressLimits::default(),
        preparations: Vec::new(),
        publications: vec![
            publication(
                retained,
                1,
                retained_address,
                vec![
                    backend(1, REVOKED, &revoked_backend, clock + 35),
                    backend(2, RETAINED, &retained_backend, clock + 35),
                ],
            ),
            publication(
                revoked,
                2,
                revoked_address,
                vec![backend(3, REVOKED, &revoked_backend, clock + 35)],
            ),
        ],
        withdrawals: Vec::new(),
        hostname_challenges: Vec::new(),
        hostname_http: Vec::new(),
        hostname_https: Vec::new(),
    };
    let snapshot = |nonce, mesh_revision, projection| {
        Ok(Reply {
            nonce,
            recipient,
            controller,
            projection: Some(Box::new(projection)),
            mesh_revision: Some(mesh_revision),
            certificate: None,
        })
    };

    let (prepared_tx, mut prepared) = mpsc::unbounded_channel();
    let platform = Arc::new(MeshGatedPlatform {
        mesh_hosts: Mutex::default(),
        reserved: Mutex::new(BTreeMap::from([
            (retained_address, retained_listener),
            (revoked_address, revoked_listener),
        ])),
        prepared: prepared_tx,
    });
    let (requests_tx, mut requests) =
        mpsc::unbounded_channel::<(Request, oneshot::Sender<Result<Reply, Failure>>)>();
    let (probes_tx, mut probes) = mpsc::unbounded_channel();
    let driving = drive_platform(
        directory.path(),
        recipient,
        platform.clone(),
        || Some(clock.clone() as Arc<dyn Clock>),
        // Simulate enough descriptors for the default limits.
        || Some(20_000),
        |node| {
            assert_eq!(node, controller.node_id);
            let grant = machine.borrow().grant();
            probes_tx.send(grant).unwrap();
            std::future::ready(grant)
        },
        |request| {
            let requests_tx = &requests_tx;
            async move {
                let (respond, reply) = oneshot::channel();
                requests_tx.send((request, respond)).unwrap();
                reply.await.unwrap()
            }
        },
    );

    let verify = async {
        // Mesh revision 10 gives the ingress host paths to both hosts.
        let nonce = machine.borrow_mut().challenge();
        machine
            .borrow_mut()
            .receive(peer_plan(recipient, 10, nonce, &[REVOKED, RETAINED]))
            .unwrap();
        platform.observe(&machine.borrow());
        let (request, respond) = step(&mut requests, "the first snapshot request").await;
        assert!(respond
            .send(snapshot(request.nonce(), 10, projection(1, 10)))
            .is_ok());
        let first = step(&mut probes, "the first probe").await.unwrap();
        assert_eq!(first.revision, Some(10));
        let deadline = first.deadline;
        assert_eq!(
            step(&mut prepared, "the first preparation").await,
            (1, Gated::from([(retained, 1), (retained, 2), (revoked, 3)]))
        );
        // The next request proves that the reactor applied the snapshot.
        let (request, respond) = step(&mut requests, "the first barrier").await;
        listening(&request, &[1, 2]);
        let mut streams = Vec::new();
        for (address, tag) in [
            (retained_address, b"retained seq 1"),
            (retained_address, b"retained seq 2"),
            (revoked_address, b"revoked  seq 1"),
        ] {
            streams.push(admit(address, backends, tag).await);
        }
        let mut reached: Vec<_> = streams.iter().map(|(_, _, index)| *index).collect();
        reached.sort_unstable();
        assert_eq!(reached, [0, 0, 1]);

        // Control commits the revocation at index 12 while this host is cut
        // off. Its mesh renewal, sent just before expiry, stays unanswered.
        set(deadline - Duration::from_millis(1));
        let renewal = machine.borrow_mut().challenge();
        assert!(respond.send(Err(Failure::Network)).is_ok());
        for (client, server, _) in &mut streams {
            relays(client, server, b"before the deadline").await;
        }
        // New admission already ended at the snapshot age.
        refused(retained_address).await;
        refused(revoked_address).await;
        assert!(machine.borrow().admits(REVOKED));

        // The local deadline closes every stream without any message.
        set(deadline);
        for (client, server, _) in &mut streams {
            closed(client).await;
            closed(server).await;
        }
        assert!(machine.borrow().grant().is_none());
        assert!(!machine.borrow().admits(REVOKED));
        assert!(!machine.borrow().admits(RETAINED));
        assert!(matches!(
            machine
                .borrow_mut()
                .receive(peer_plan(recipient, 11, renewal, &[REVOKED, RETAINED])),
            Err(mesh::Refusal::RenewalAfterExpiry)
        ));

        // The link returns. A fresh mesh challenge is answered with the
        // committed plan, which drops the revoked host.
        set(deadline + Duration::from_secs(1));
        let nonce = machine.borrow_mut().challenge();
        let caught_up = machine
            .borrow_mut()
            .receive(peer_plan(recipient, 12, nonce, &[RETAINED]))
            .unwrap();
        assert_eq!(caught_up.revision, 12);
        platform.observe(&machine.borrow());
        assert!(machine.borrow().admits(RETAINED));
        assert!(!machine.borrow().admits(REVOKED));

        // The ingress snapshot committed at index 11 was held back. It
        // arrives after the mesh grant and must not reopen forwarding.
        set(deadline + Duration::from_secs(2));
        let (_, respond) = step(&mut requests, "a request sent during the cut").await;
        assert!(respond.send(Err(Failure::Network)).is_ok());
        let (request, respond) = step(&mut requests, "the request for the held snapshot").await;
        assert!(respond
            .send(snapshot(request.nonce(), 11, projection(2, 11)))
            .is_ok());
        let current = step(&mut probes, "the probe for the held snapshot")
            .await
            .unwrap();
        assert_eq!(current.revision, Some(12));
        let (request, respond) = step(&mut requests, "the barrier after the held snapshot").await;
        assert!(matches!(
            prepared.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        listening(&request, &[]);
        assert!(TcpStream::connect(retained_address).await.is_err());
        assert!(TcpStream::connect(revoked_address).await.is_err());
        silent(&revoked_backend).await;
        silent(&retained_backend).await;

        // Complete catch-up reopens only what current access allows.
        assert!(respond
            .send(snapshot(request.nonce(), 12, projection(3, 12)))
            .is_ok());
        assert_eq!(
            step(&mut probes, "the probe after catch-up")
                .await
                .unwrap()
                .revision,
            Some(12)
        );
        assert_eq!(
            step(&mut prepared, "the preparation after catch-up").await,
            (3, Gated::from([(retained, 2)]))
        );
        let (request, _respond) = step(&mut requests, "the barrier after catch-up").await;
        listening(&request, &[1]);
        for tag in [b"caught up seq 1", b"caught up seq 2", b"caught up seq 3"] {
            let (_, _, index) = admit(retained_address, backends, tag).await;
            assert_eq!(index, 1, "a new connection reached the revoked backend");
        }
        assert!(TcpStream::connect(revoked_address).await.is_err());
        silent(&revoked_backend).await;
    };
    tokio::select! {
        _ = driving => panic!("ingress driver exited"),
        _ = verify => {}
    }
}
