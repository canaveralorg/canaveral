use super::*;
use crate::node_enrolment::ingress::{drive, Reply as ControlReply, Request as ControlRequest};
use crate::node_enrolment::mesh::{
    tests::{routed_peer_plan, Machine},
    Refusal,
};
use canaverald::ingress::Engine;
use serde_json::Value;
use std::cell::{Cell, RefCell, RefMut};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::Command as Process;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod vm;

type Controller = network::ProjectNetworks<network::Linux>;
const MESH: &str = "mesh-fixture";
const WAIT: Duration = Duration::from_secs(2);

fn enter<T: Send + 'static>(
    namespace: &network::NetNamespace,
    task: impl FnOnce() -> T + Send + 'static,
) -> T {
    let descriptor = namespace.descriptor().unwrap();
    std::thread::spawn(move || {
        move_into_link_name_space(descriptor.as_fd(), Some(LinkNameSpaceType::Network)).unwrap();
        task()
    })
    .join()
    .unwrap()
}

fn run(program: &str, args: &[&str]) -> Vec<u8> {
    let output = Process::new(program).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn ip(namespace: &network::NetNamespace, args: &[&str]) -> Vec<u8> {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
    enter(namespace, move || {
        run(
            "/usr/sbin/ip",
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    })
}

fn connect_mesh(local: &network::NetNamespace, remote: &network::NetNamespace) {
    use std::os::fd::AsRawFd;
    run(
        "/usr/sbin/ip",
        &[
            "link",
            "add",
            "ingress-fixt-a",
            "type",
            "veth",
            "peer",
            "name",
            "ingress-fixt-b",
        ],
    );
    for (name, host, address, via, destination) in [
        (
            "ingress-fixt-a",
            local,
            "198.18.253.1/30",
            "198.18.253.2",
            "10.128.0.64/26",
        ),
        (
            "ingress-fixt-b",
            remote,
            "198.18.253.2/30",
            "198.18.253.1",
            "10.128.0.0/26",
        ),
    ] {
        let descriptor = host.descriptor().unwrap();
        let path = format!("/proc/{}/fd/{}", std::process::id(), descriptor.as_raw_fd());
        run("/usr/sbin/ip", &["link", "set", name, "netns", &path]);
        enter(host, || {
            run(
                "/usr/sbin/sysctl",
                &[
                    "-qw",
                    "net.ipv4.ip_forward=1",
                    "net.ipv4.conf.all.rp_filter=0",
                    "net.ipv4.conf.default.rp_filter=0",
                ],
            );
        });
        ip(
            host,
            &["link", "set", name, "name", MESH, "addrgenmode", "none"],
        );
        ip(host, &["-4", "addr", "add", address, "dev", MESH]);
        let mtu = canaveral_mesh::MESH_MTU.to_string();
        ip(host, &["link", "set", MESH, "mtu", &mtu, "up"]);
        ip(
            host,
            &[
                "-4",
                "route",
                "add",
                destination,
                "via",
                via,
                "dev",
                MESH,
                "proto",
                "99",
            ],
        );
    }
}

fn tool(path: &str) -> network::Tool {
    let bytes = fs::read(path).unwrap();
    let digest: [u8; 32] = ring::digest::digest(&ring::digest::SHA256, &bytes)
        .as_ref()
        .try_into()
        .unwrap();
    network::Tool::new(Path::new(path).canonicalize().unwrap(), digest)
        .unwrap_or_else(|error| panic!("cannot verify ingress fixture tool {path}: {error:?}"))
}

/// The real nft, unless the test asks one namespace to fail one ingress
/// step: before any change (`preflight`), after a table replacement commits
/// (`commit`) or at the read back (`readback`). A `once` fault clears itself
/// when it fires; an `always` one stays until cleared. Tool checks need a
/// root-owned path that no group or other user can write. The Ubuntu
/// fixture mounts /run with noexec and a runner can own /opt. Use the
/// same root-owned parent as the container fixture.
struct FaultyNft {
    dir: tempfile::TempDir,
}

impl FaultyNft {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("cvl-ingress-fixture-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/var/lib")
            .unwrap();
        let script = format!(
            r#"#!/bin/sh
control='{}'
real=/usr/sbin/nft
[ -f "$control" ] || exec "$real" "$@"
read -r mode step namespace < "$control"
[ "$(/bin/readlink /proc/self/ns/net)" = "$namespace" ] || exec "$real" "$@"
case "$step $*" in
"preflight -j list ruleset" | "readback -j list table inet cnv_ingress") ;;
"commit -f -")
    rules=$(/bin/cat)
    printf '%s\n' "$rules" | "$real" "$@" || exit
    case "$rules" in
    *"table inet cnv_ingress {{"*) ;;
    *) exit 0 ;;
    esac ;;
*) exec "$real" "$@" ;;
esac
[ "$mode" = once ] && /bin/rm -f "$control"
exit 1
"#,
            dir.path().join("fault").display()
        );
        let path = dir.path().join("nft");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self { dir }
    }

    fn tool(&self) -> network::Tool {
        tool(self.dir.path().join("nft").to_str().unwrap())
    }

    fn fail(&self, mode: &str, step: &str, namespace: &network::NetNamespace) {
        let id = enter(namespace, || {
            fs::read_link("/proc/thread-self/ns/net").unwrap()
        });
        let fault = format!("{mode} {step} {}\n", id.display());
        fs::write(self.dir.path().join("fault"), fault).unwrap();
    }

    fn clear(&self) {
        let _ = fs::remove_file(self.dir.path().join("fault"));
    }

    fn pending(&self) -> bool {
        self.dir.path().join("fault").exists()
    }
}

fn controller(namespace: &network::NetNamespace, path: &Path) -> Controller {
    controller_with(namespace, path, tool("/usr/sbin/nft"))
}

fn controller_with(
    namespace: &network::NetNamespace,
    path: &Path,
    nft: network::Tool,
) -> Controller {
    let engine = network::Linux::new_routed_fixture(
        network::LinuxConfig {
            ip: tool("/usr/sbin/ip"),
            nft,
            nsenter: tool("/usr/bin/nsenter"),
            conntrack: tool("/usr/sbin/conntrack"),
            uplink: None,
            denied: Vec::new(),
            upstream: None,
            dns_port: 53,
        },
        network::NetNamespace::new(namespace.descriptor().unwrap()).unwrap(),
        MESH.into(),
    )
    .unwrap();
    Controller::open(
        path,
        network::Range {
            base: Ipv4Addr::new(10, 161, 0, 0),
            prefix: 24,
            project_prefix: 27,
        },
        &network_floors(),
        engine,
    )
    .unwrap()
}

fn make_network(id: u128) -> network::Network {
    network::Network {
        project: Uuid::from_u128(id).try_into().unwrap(),
        generation: NonZeroU64::MIN,
    }
}

fn spec(controller: &Controller, network: network::Network, id: u128) -> network::AttachmentSpec {
    let now = controller.clock().unwrap();
    let replica = format!("fixture-replica-{id}").try_into().unwrap();
    let id = Uuid::from_u128(id);
    network::AttachmentSpec {
        network,
        attachment: id.try_into().unwrap(),
        assignment: id.try_into().unwrap(),
        service: "fixture-service".to_owned().try_into().unwrap(),
        replica,
        egress: network::Egress::None,
        deadline: Some(network::Deadline {
            millis: NonZeroU64::new(now.millis.get() + 60_000).unwrap(),
            ..now
        }),
    }
}

fn attach(
    controller: &mut Controller,
    network: network::Network,
    endpoint: Ipv4Addr,
    id: u64,
) -> (network::NetNamespace, network::AttachmentHandle) {
    let guest = network::NetNamespace::ingress().unwrap();
    let attachment = controller
        .execute(
            NonZeroU64::new(id).unwrap(),
            network::Command::AttachRouted(spec(controller, network, id.into()), endpoint),
            Some(&guest),
            &network_floors(),
        )
        .unwrap();
    let network::Outcome::Attached(handle, address) = attachment else {
        panic!("expected attachment: {attachment:?}");
    };
    assert_eq!(address, endpoint);
    // The host executor never marks an attachment Ready, so neither does this.
    (guest, handle)
}

fn subnet(base: [u8; 4]) -> network::Subnet {
    network::Subnet {
        base: base.into(),
        prefix: 26,
    }
}

fn listener(namespace: &network::NetNamespace, address: Ipv4Addr) -> tokio::net::TcpListener {
    let listener = enter(namespace, move || TcpListener::bind((address, 0)).unwrap());
    listener.set_nonblocking(true).unwrap();
    tokio::net::TcpListener::from_std(listener).unwrap()
}

fn target(
    namespace: Arc<network::NetNamespace>,
    source: Ipv4Addr,
    peer: SocketAddr,
    backend: IngressBackend,
) -> Target {
    let SocketAddr::V4(peer) = peer else {
        unreachable!()
    };
    Target {
        namespace,
        source,
        peer,
        backend,
    }
}

fn direct(target: Target) -> tokio::net::TcpStream {
    let socket = std::thread::spawn(move || open_socket(&target))
        .join()
        .unwrap()
        .unwrap();
    tokio::net::TcpStream::from_std(socket).unwrap()
}

fn dump_probe_state(namespace: &network::NetNamespace, backend: Ipv4Addr) {
    enter(namespace, move || {
        let backend = backend.to_string();
        for (program, args) in [
            (
                "/usr/sbin/nft",
                &["list", "table", "inet", "cnv_ingress"][..],
            ),
            ("/usr/sbin/ip", &["-d", "link", "show"][..]),
            ("/usr/sbin/ip", &["-4", "addr", "show"][..]),
            ("/usr/sbin/ip", &["-4", "route", "show"][..]),
            ("/usr/sbin/ip", &["-4", "neigh", "show"][..]),
            ("/usr/sbin/conntrack", &["-L", "-d", backend.as_str()][..]),
        ] {
            match Process::new(program).args(args).output() {
                Ok(output) => eprintln!(
                    "{program} {args:?}: {}\n{}{}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                ),
                Err(error) => eprintln!("{program} {args:?}: {error}"),
            }
        }
    });
}

async fn refused(target: Target) {
    let socket = std::thread::spawn(move || open_socket(&target))
        .join()
        .unwrap();
    let socket = socket.expect("connect probe must create and bind a socket");
    let stream = tokio::net::TcpStream::from_std(socket).unwrap();
    if let Ok(ready) = tokio::time::timeout(Duration::from_millis(350), stream.writable()).await {
        ready.expect("connect probe must poll its socket");
        assert!(
            stream.take_error().unwrap().is_some(),
            "ungranted backend accepted TCP"
        );
    }
}

async fn connects(target: Target, backend: &tokio::net::TcpListener) {
    let client = direct(target);
    let accepted = tokio::time::timeout(WAIT, backend.accept())
        .await
        .expect("granted backend refused TCP")
        .unwrap();
    drop((client, accepted));
}

#[derive(Clone, Copy, Debug)]
enum Refresh {
    Runs,
    Skipped,
    /// The update fails before it changes the kernel gate.
    FailsUnchanged,
}

async fn exchange(
    public: SocketAddr,
    backend: &tokio::net::TcpListener,
) -> (tokio::net::TcpStream, tokio::net::TcpStream) {
    tokio::time::timeout(WAIT, async {
        let mut client = tokio::net::TcpStream::connect(public).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let (mut upstream, _) = backend.accept().await.unwrap();
        let mut data = [0; 4];
        upstream.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"ping");
        upstream.write_all(b"pong").await.unwrap();
        client.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"pong");
        (client, upstream)
    })
    .await
    .unwrap()
}

async fn wait_for_listener(
    platform: &LinuxPlatform,
    projection: &IngressProjection,
    mut snapshot: impl FnMut() -> Horizon,
    route: Object,
    permit: Version,
) -> (Horizon, PreparedPorts) {
    let lease = snapshot().lease_deadline_nanos;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let horizon = Horizon {
                lease_deadline_nanos: lease,
                ..snapshot()
            };
            let prepared = platform.prepare(projection, horizon, &[]).await.unwrap();
            assert!(
                prepared.address_in_use.is_empty(),
                "expected the listener address to be free"
            );
            // A successful batch can omit a deferred publication. A returned
            // listener and its exact backend gate confirm admission together.
            if !prepared.ports.is_empty() && prepared.gates.contains_key(&(route, permit)) {
                return (horizon, prepared);
            }
            tokio::time::sleep(Duration::from_millis(
                projection.limits.refresh_interval_millis(),
            ))
            .await;
        }
    })
    .await
    .expect("ingress listener never obtained its local backend gate")
}

#[tokio::test]
#[ignore = "requires isolated Linux network namespaces, nftables and conntrack"]
async fn routed_ingress_admits_exact_ports_and_withdraws_before_address_reuse() {
    assert_eq!(std::env::var("CNV_INGRESS_FIXTURE").as_deref(), Ok("1"));
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_test_writer()
        .try_init();
    let first = network::NetNamespace::ingress().unwrap();
    let second = network::NetNamespace::ingress().unwrap();
    connect_mesh(&first, &second);
    let mut journal = tempfile::Builder::new();
    journal.permissions(fs::Permissions::from_mode(0o700));
    let local_state = journal.tempdir().unwrap();
    let remote_state = journal.tempdir().unwrap();
    let nft = FaultyNft::new();
    let mut local = controller_with(
        &first,
        &local_state.path().canonicalize().unwrap(),
        nft.tool(),
    );
    let mut remote = controller(&second, &remote_state.path().canonicalize().unwrap());
    let floors = network_floors();
    let project = make_network(1);
    let foreign = make_network(2);
    let first_slice = subnet([10, 128, 0, 0]);
    let second_slice = subnet([10, 128, 0, 64]);
    let foreign_slice = subnet([10, 128, 16, 0]);
    local.ensure_ingress(project, first_slice, &floors).unwrap();
    remote
        .ensure_ingress(project, second_slice, &floors)
        .unwrap();
    local
        .ensure_ingress(foreign, foreign_slice, &floors)
        .unwrap();

    let source = Ipv4Addr::new(10, 128, 0, 2);
    let local_address = Ipv4Addr::new(10, 128, 0, 3);
    let sibling_address = Ipv4Addr::new(10, 128, 0, 4);
    let remote_address = Ipv4Addr::new(10, 128, 0, 66);
    let foreign_address = Ipv4Addr::new(10, 128, 16, 2);
    let (local_guest, local_handle) = attach(&mut local, project, local_address, 11);
    let (sibling, sibling_handle) = attach(&mut local, project, sibling_address, 12);
    let (remote_guest, _) = attach(&mut remote, project, remote_address, 13);
    let (foreign_guest, _) = attach(&mut local, foreign, foreign_address, 14);
    let gateway = first_slice.gateway();
    let local_listen = listener(&local_guest, local_address);
    let remote_listen = listener(&remote_guest, remote_address);
    let protected = [
        listener(&local_guest, local_address),
        listener(&sibling, sibling_address),
        listener(&foreign_guest, foreign_address),
        listener(&first, gateway),
    ];
    run(
        "/usr/sbin/ip",
        &["addr", "add", "192.0.2.27/32", "dev", "lo"],
    );
    let occupied = bind_public("192.0.2.27:0".parse().unwrap()).unwrap();
    let public_address = occupied.local_addr().unwrap();
    let node = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 1,
    };
    let other_node = NodeActor {
        node_id: Uuid::from_u128(2),
        incarnation: 1,
    };
    let route = Object {
        collection: Collection::Permanent {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from(project.project),
            },
            resource_kind: PermanentKind::Route,
        },
        id: Uuid::from_u128(15),
    };
    let backends: Vec<_> = [
        (&local_listen, node, first_slice),
        (&remote_listen, other_node, second_slice),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (listen, node, slice))| {
        let SocketAddr::V4(address) = listen.local_addr().unwrap() else {
            unreachable!()
        };
        IngressBackend {
            permit: index as u64 + 1,
            node,
            slice_generation: 1,
            slice_base: slice.base,
            address: *address.ip(),
            port: address.port(),
            valid_until: 45,
        }
    })
    .collect();
    let clock = Arc::new(BootClock::open().unwrap());
    let horizon = || {
        let (boot, sent) = clock.sample_non_decreasing().unwrap();
        Horizon {
            boot,
            sent_nanos: sent.0,
            lease_deadline_nanos: sent.0
                + (INGRESS_GRANT_SECONDS - INGRESS_ACTIVATION_MARGIN_SECONDS) * 1_000_000_000,
        }
    };
    let subject = SubjectId {
        installation_id: Uuid::from_u128(1),
        node_id: node.node_id,
        incarnation: node.incarnation,
    };
    let state = crate::node_enrolment::private_scratch();
    let host = Arc::new(FixtureHost {
        networks_offline: Default::default(),
        fail_next_network_access: Default::default(),
        queue: Queue::test_queue(state.path().join("queue"), subject),
        networks: Mutex::new(Networks {
            controller: local,
            floors: floors.clone(),
        }),
        remote: Arc::new(threads::Fresh::new(threads::MESH_PREFIX_FRESHNESS)),
        local: Mutex::new(vec![passing(project, backends[0].permit, local_handle)]),
    });
    let platform = LinuxPlatform::open(host.clone()).unwrap();
    let retirement = IngressRetirement {
        route,
        generation: 1,
    };
    let assignment_id = Uuid::from_u128(10);
    let local_backend = backends[0];
    let remote_backend = backends[1];
    let engine = Engine::spawn(node, clock.clone(), platform.connector()).unwrap();
    let mut projection = IngressProjection {
        version: INGRESS_PROJECTION_VERSION,
        node,
        revision: 1,
        clock: 10,
        grant_deadline: 10 + INGRESS_GRANT_SECONDS,
        limits: IngressLimits::default(),
        preparations: Vec::new(),
        withdrawals: Vec::new(),
        hostname_challenges: Vec::new(),
        hostname_http: Vec::new(),
        hostname_https: Vec::new(),
        publications: vec![IngressPublication {
            route,
            generation: 1,
            port: public_address.port(),
            addresses: vec![public_address.ip()],
            assignment_id,
            source,
            source_slice_generation: 1,
            project_connections: 2,
            backends,
        }],
    };
    let before = platform
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    assert!(before.ports.is_empty());
    assert!(before.address_in_use.contains(&key(retirement)));
    assert!(before.gates.contains_key(&(route, local_backend.permit)));
    assert!(!before.gates.contains_key(&(route, remote_backend.permit)));

    let ingress = platform.state.lock().unwrap().live[&key(retirement)]
        .namespace
        .clone();
    let links = veths(&ingress);
    assert_eq!(links.len(), 1);
    let ingress_port = &links[0];
    assert!(!ingress_port.1.is_empty());
    let mesh_port = veths(&first)
        .into_iter()
        .find(|port| port.1 == ingress_port.1)
        .expect("matching ingress port in mesh namespace");
    assert_ipv4_only(&ingress, &ingress_port.0);
    assert_ipv4_only(&first, &mesh_port.0);
    enter(&first, || {
        canaveral_mesh::linux::check_namespace_routes(MESH, None)
    })
    .unwrap();

    ip(
        &ingress,
        &[
            "-4",
            "route",
            "add",
            &format!("{foreign_address}/32"),
            "via",
            &gateway.to_string(),
            "dev",
            &ingress_port.0,
        ],
    );
    let prefix = canaveral_mesh::ProjectPrefix::try_from(second_slice.base).unwrap();
    let prefixes = BTreeSet::from([(other_node, prefix)]);
    let _prefix_updates =
        threads::refreshing(&threads::MESH_PREFIXES, host.remote.clone(), move || {
            prefixes.clone()
        })
        .unwrap();
    tokio::time::timeout(WAIT, async {
        while host.remote_prefixes().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // Control lists the local backend throughout. Only this host's passing
    // observation of that exact replica, over its own attachment, admits it.
    // Each fault starts from a healthy local installation and must close its
    // kernel tuple whether the next update runs, is skipped or fails. The
    // remote backend stays reachable.
    let healthy = passing(project, local_backend.permit, local_handle);
    let mut next_generation = project;
    next_generation.generation = NonZeroU64::new(2).unwrap();
    let guest_ports = veths(&local_guest);
    assert_eq!(guest_ports.len(), 1);
    let alias = &guest_ports[0].1;
    assert!(!alias.is_empty());
    let mut matching = veths(&first)
        .into_iter()
        .filter(|(_, other)| other == alias);
    let held_port = matching
        .next()
        .expect("local attachment port in mesh namespace");
    assert!(matching.next().is_none(), "ambiguous local veth alias");
    let relabel = |alias: &str| {
        ip(
            &first,
            &["link", "set", "dev", &held_port.0, "alias", alias],
        );
    };
    let local_target = |ingress: &Arc<network::NetNamespace>| {
        target(
            ingress.clone(),
            source,
            local_listen.local_addr().unwrap(),
            local_backend,
        )
    };
    let remote_target = |ingress: &Arc<network::NetNamespace>| {
        target(
            ingress.clone(),
            source,
            remote_listen.local_addr().unwrap(),
            remote_backend,
        )
    };
    let namespace = || {
        platform.state.lock().unwrap().live[&key(retirement)]
            .namespace
            .clone()
    };
    for (fault, replica) in [
        ("missing", None),
        ("failed port check", Some(healthy)),
        (
            "another permit",
            Some(LocalReplica {
                permit: local_backend.permit + 100,
                ..healthy
            }),
        ),
        (
            "another network generation",
            Some(LocalReplica {
                network: next_generation,
                ..healthy
            }),
        ),
        (
            "another attachment",
            Some(LocalReplica {
                handle: sibling_handle,
                ..healthy
            }),
        ),
        (
            "never observed",
            Some(LocalReplica {
                local_until: None,
                ..healthy
            }),
        ),
        (
            "expired",
            Some(LocalReplica {
                local_until: Some(Instant(1)),
                ..healthy
            }),
        ),
        (
            "consumer refused",
            Some(LocalReplica {
                consumer_refused: true,
                ..healthy
            }),
        ),
    ] {
        for refresh in [Refresh::Runs, Refresh::Skipped, Refresh::FailsUnchanged] {
            let case = format!("{fault}, update {refresh:?}");
            *host.local.lock().unwrap() = vec![healthy];
            let prepared = platform
                .prepare_blocking(&projection, horizon(), &[])
                .unwrap();
            assert!(
                prepared.gates.contains_key(&(route, local_backend.permit)),
                "{case}: the healthy local backend has no gate"
            );
            let previous_remote = prepared.gates[&(route, remote_backend.permit)];
            connects(local_target(&namespace()), &local_listen).await;

            *host.local.lock().unwrap() = replica.into_iter().collect();
            if fault == "failed port check" {
                relabel("foreign");
            }
            let mut current = horizon();
            match refresh {
                Refresh::Runs => {}
                // Under a second of admission is left, so no batch runs.
                Refresh::Skipped => current.sent_nanos -= 2_500_000_000,
                // A foreign veth alias may stop attachment renewal before
                // nft is invoked. Fail the first controller access here.
                // The following port check and withdrawal must still run.
                Refresh::FailsUnchanged if fault == "failed port check" => {
                    host.fail_next_network_access
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                // A valid update fails before it changes the kernel gate, so
                // the cached remote tuple still describes it.
                Refresh::FailsUnchanged => nft.fail("once", "preflight", &namespace()),
            }
            let prepared = platform
                .prepare_blocking(&projection, current, &[])
                .unwrap();
            assert!(!nft.pending(), "{case}: the update did not run");
            assert!(
                !host
                    .fail_next_network_access
                    .load(std::sync::atomic::Ordering::SeqCst),
                "{case}: the controller was never called"
            );
            assert!(
                prepared.gates.contains_key(&(route, remote_backend.permit)),
                "{case}: the remote backend lost its gate"
            );
            if matches!(refresh, Refresh::Skipped | Refresh::FailsUnchanged) {
                assert_eq!(
                    prepared.gates[&(route, remote_backend.permit)],
                    previous_remote,
                    "{case}: the retained remote window changed"
                );
            }
            assert!(
                !prepared.gates.contains_key(&(route, local_backend.permit)),
                "{case}: the local backend was admitted"
            );
            connects(remote_target(&namespace()), &remote_listen).await;
            refused(local_target(&namespace())).await;
            if fault == "failed port check" {
                relabel(&held_port.1);
            }
        }
    }

    // A short local observation bounds local admission only. A stream that
    // was already open and the remote backend keep their own cutoffs.
    *host.local.lock().unwrap() = vec![healthy];
    platform
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    let mut held = direct(local_target(&namespace()));
    let (mut held_backend, _) = tokio::time::timeout(WAIT, local_listen.accept())
        .await
        .unwrap()
        .unwrap();
    copy_response(&mut held, &mut held_backend).await;
    let current = horizon();
    let until = current.sent_nanos + 1_500_000_000;
    *host.local.lock().unwrap() = vec![LocalReplica {
        local_until: Some(Instant(until)),
        ..healthy
    }];
    let prepared = platform
        .prepare_blocking(&projection, current, &[])
        .unwrap();
    let own = prepared.gates[&(route, local_backend.permit)];
    let sibling_gate = prepared.gates[&(route, remote_backend.permit)];
    assert!(own.accept_until <= until);
    assert!(own.accept_until < sibling_gate.accept_until);
    assert_eq!(own.flow_until, sibling_gate.flow_until);
    sleep_until(&clock, until).await;
    connects(remote_target(&namespace()), &remote_listen).await;
    refused(local_target(&namespace())).await;
    copy_response(&mut held, &mut held_backend).await;
    drop((held, held_backend));
    *host.local.lock().unwrap() = vec![healthy];

    // The same handle's observation ending earlier while no update runs
    // narrows the kernel's new admission to it on that pass. The stream it
    // already carries and the remote backend keep their cutoffs.
    platform
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    let mut held = direct(local_target(&namespace()));
    let (mut held_backend, _) = tokio::time::timeout(WAIT, local_listen.accept())
        .await
        .unwrap()
        .unwrap();
    copy_response(&mut held, &mut held_backend).await;
    let mut skipped = horizon();
    let until = skipped.sent_nanos + 1_000_000_000;
    // Model a wall-clamped reactor deadline that is already earlier
    // than the observation. The kernel's boot timer is still later.
    {
        let mut state = platform.state.lock().unwrap();
        let installed = state
            .live
            .get_mut(&key(retirement))
            .unwrap()
            .gate
            .as_mut()
            .unwrap()
            .backends
            .iter_mut()
            .find(|entry| entry.backend.permit == local_backend.permit)
            .unwrap();
        assert!(installed.timer_until > until);
        installed.accept_until = until - 100_000_000;
    }
    // Under a second of admission is left, so no batch runs.
    skipped.sent_nanos -= 2_500_000_000;
    *host.local.lock().unwrap() = vec![LocalReplica {
        local_until: Some(Instant(until)),
        ..healthy
    }];
    let prepared = platform
        .prepare_blocking(&projection, skipped, &[])
        .unwrap();
    let own = prepared.gates[&(route, local_backend.permit)];
    let sibling_gate = prepared.gates[&(route, remote_backend.permit)];
    assert!(own.accept_until <= until);
    assert!(own.accept_until < sibling_gate.accept_until);
    assert_eq!(own.flow_until, sibling_gate.flow_until);
    let cached = platform.state.lock().unwrap().live[&key(retirement)]
        .gate
        .as_ref()
        .unwrap()
        .backends
        .iter()
        .find(|entry| entry.backend.permit == local_backend.permit)
        .unwrap()
        .timer_until;
    assert!(
        cached <= until,
        "the cached local admission was not narrowed"
    );
    // Probe the packet gate directly on both sides of the shorter cutoff.
    connects(local_target(&namespace()), &local_listen).await;
    sleep_until(&clock, until).await;
    refused(local_target(&namespace())).await;
    connects(remote_target(&namespace()), &remote_listen).await;
    copy_response(&mut held, &mut held_backend).await;
    drop((held, held_backend));
    *host.local.lock().unwrap() = vec![healthy];

    // A stale gate must be revoked even if the cached flow window
    // appears elapsed. Fail both revocation and detach. A pinned
    // namespace must stay tracked until closure can be confirmed.
    let prepared = platform
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    assert!(prepared.gates.contains_key(&(route, local_backend.permit)));
    let pinned = namespace();
    {
        let mut state = platform.state.lock().unwrap();
        let row = *state
            .journal
            .rows
            .iter()
            .find(|row| row.retirement == retirement)
            .unwrap();
        let live = state.live.get_mut(&key(retirement)).unwrap();
        live.gate.as_mut().unwrap().flow_until = 1;
        host.networks_offline
            .store(true, std::sync::atomic::Ordering::SeqCst);
        platform.withdraw_obsolete(&mut state, row, &[], horizon().boot);
        let live = &state.live[&key(retirement)];
        assert!(live.closing && live.gate.is_none());
        assert!(Arc::ptr_eq(&live.namespace, &pinned));
    }
    let prepared = platform
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    assert!(prepared.gates.is_empty());
    host.networks_offline
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let mut skipped = horizon();
    skipped.sent_nanos -= 2_500_000_000;
    let prepared = platform
        .prepare_blocking(&projection, skipped, &[])
        .unwrap();
    assert!(prepared.gates.is_empty());
    assert!(!platform.state.lock().unwrap().live[&key(retirement)].closing);
    refused(remote_target(&pinned)).await;
    refused(local_target(&pinned)).await;
    drop(pinned);

    // Replacement must discard the entire previous gate before detach.
    // Simulate a source mismatch in the in-memory journal. The network
    // controller refuses to detach someone else's address.
    let prepared = platform
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    assert!(prepared.gates.contains_key(&(route, remote_backend.permit)));
    assert!(prepared.gates.contains_key(&(route, local_backend.permit)));
    let pinned = namespace();
    {
        let mut state = platform.state.lock().unwrap();
        let entry = state
            .journal
            .rows
            .iter()
            .position(|row| row.retirement == retirement)
            .unwrap();
        let original = state.journal.rows[entry];
        let mut conflict = original;
        conflict.source = local_backend.address;
        assert_ne!(conflict.source, original.source);
        state.journal.rows[entry] = conflict;
        let (deadline, _) = deadlines(&projection, horizon()).unwrap();
        let result = platform.prepare_attachment(&mut state, conflict, deadline);
        state.journal.rows[entry] = original;
        assert!(result.is_err());
        let live = &state.live[&key(retirement)];
        assert!(live.closing && live.gate.is_none());
        assert!(Arc::ptr_eq(&live.namespace, &pinned));
        assert!(!platform
            .dialer
            .targets
            .lock()
            .unwrap()
            .keys()
            .any(|(candidate, _)| *candidate == key(retirement)));
    }
    refused(remote_target(&pinned)).await;
    refused(local_target(&pinned)).await;
    drop(pinned);

    // A replacement that may have committed leaves the gate's contents
    // unknown. The gate is closed and read back closed, so no backend is
    // reported or reachable until the next update installs it again.
    for step in ["commit", "readback"] {
        let prepared = platform
            .prepare_blocking(&projection, horizon(), &[])
            .unwrap();
        assert!(prepared.gates.contains_key(&(route, remote_backend.permit)));
        nft.fail("once", step, &namespace());
        let prepared = platform
            .prepare_blocking(&projection, horizon(), &[])
            .unwrap();
        assert!(!nft.pending(), "{step}: the update did not run");
        assert!(
            prepared.gates.is_empty(),
            "{step}: a possibly committed failure kept cached gates"
        );
        assert!(
            !platform.state.lock().unwrap().live[&key(retirement)].closing,
            "{step}: the closure was not confirmed"
        );
        refused(remote_target(&namespace())).await;
        refused(local_target(&namespace())).await;
        let prepared = platform
            .prepare_blocking(&projection, horizon(), &[])
            .unwrap();
        assert!(prepared.gates.contains_key(&(route, remote_backend.permit)));
        assert!(prepared.gates.contains_key(&(route, local_backend.permit)));
        connects(remote_target(&namespace()), &remote_listen).await;
        connects(local_target(&namespace()), &local_listen).await;
    }

    // While no read back can confirm the closure, nothing is reported and
    // nothing is installed. Here each replacement did commit, so the kernel
    // refuses too. The first confirmed closure lets the update run again.
    nft.fail("always", "readback", &namespace());
    for _ in 0..2 {
        let prepared = platform
            .prepare_blocking(&projection, horizon(), &[])
            .unwrap();
        assert!(
            prepared.gates.is_empty(),
            "an unconfirmed gate was reported"
        );
        assert!(platform.state.lock().unwrap().live[&key(retirement)].closing);
    }
    refused(remote_target(&namespace())).await;
    refused(local_target(&namespace())).await;
    nft.clear();
    let prepared = platform
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    assert!(!platform.state.lock().unwrap().live[&key(retirement)].closing);
    assert!(prepared.gates.contains_key(&(route, remote_backend.permit)));
    assert!(prepared.gates.contains_key(&(route, local_backend.permit)));
    connects(remote_target(&namespace()), &remote_listen).await;
    connects(local_target(&namespace()), &local_listen).await;

    drop(occupied);
    let current = horizon();
    let prepared = platform.prepare(&projection, current, &[]).await.unwrap();
    assert_eq!(prepared.ports.len(), 1);
    assert!(prepared.address_in_use.is_empty());
    let gate = prepared.gates[&(route, remote_backend.permit)];
    let requested_accept = current.sent_nanos + 3_000_000_000;
    assert!(gate.accept_until <= requested_accept);
    assert!(requested_accept - gate.accept_until < 1_010_000_000);
    assert!(gate.flow_until <= current.lease_deadline_nanos);
    assert!(current.lease_deadline_nanos - gate.flow_until < 1_010_000_000);
    engine
        .reconcile_prepared(current, projection.clone(), prepared)
        .await
        .unwrap();
    let (mut local_stream, _local_backend_stream) = exchange(public_address, &local_listen).await;
    let (mut remote_stream, mut remote_peer) = exchange(public_address, &remote_listen).await;
    assert!(
        socket2::SockRef::from(&remote_peer).tcp_mss().unwrap()
            <= u32::from(canaveral_mesh::MESH_MTU) - 40
    );
    copy_response(&mut remote_stream, &mut remote_peer).await;

    let inbound = listener(&ingress, source);
    let local_guest = Arc::new(local_guest);
    // Each denied destination has a live listener. These probes bypass the
    // dialer's target check and exercise the packet gate in both directions.
    let probes = protected
        .iter()
        .map(|listener| {
            target(
                ingress.clone(),
                source,
                listener.local_addr().unwrap(),
                local_backend,
            )
        })
        .chain([target(
            local_guest.clone(),
            local_address,
            inbound.local_addr().unwrap(),
            local_backend,
        )]);
    let mut checks = tokio::task::JoinSet::new();
    for probe in probes {
        checks.spawn(refused(probe));
    }
    while let Some(result) = checks.join_next().await {
        result.unwrap();
    }
    drop(inbound);

    let mut kernel_client = direct(target(
        ingress.clone(),
        source,
        local_listen.local_addr().unwrap(),
        local_backend,
    ));
    let (mut kernel_backend, _) = tokio::time::timeout(WAIT, local_listen.accept())
        .await
        .unwrap()
        .unwrap();
    copy_response(&mut kernel_client, &mut kernel_backend).await;

    let replacement = network::NetNamespace::ingress().unwrap();
    let next = {
        let mut networks = host.networks().unwrap();
        let Networks { controller, floors } = &mut *networks;
        let next = spec(controller, project, 16);
        assert!(controller
            .attach_ingress(next.clone(), source, &replacement, floors)
            .is_err());
        assert!(!controller
            .cleanup_slice(project, first_slice, Some(source), floors)
            .unwrap());
        next
    };

    sleep_until(&clock, gate.accept_until).await;
    refused(target(
        ingress.clone(),
        source,
        local_listen.local_addr().unwrap(),
        local_backend,
    ))
    .await;
    copy_response(&mut remote_stream, &mut remote_peer).await;

    copy_response(&mut kernel_client, &mut kernel_backend).await;

    sleep_until(&clock, gate.flow_until).await;
    let _ = kernel_backend.write_all(b"past cutoff").await;
    assert!(
        !matches!(
            tokio::time::timeout(Duration::from_millis(350), kernel_client.read(&mut [0])).await,
            Ok(Ok(bytes)) if bytes > 0
        ),
        "kernel forwarded payload after the flow cutoff"
    );
    drop(kernel_backend);
    drop(kernel_client);
    for stream in [&mut local_stream, &mut remote_stream] {
        assert!(matches!(
            tokio::time::timeout(WAIT, stream.read(&mut [0]))
                .await
                .unwrap(),
            Ok(0) | Err(_)
        ));
    }

    // The packet cutoff may round down before the attachment lease expires.
    sleep_until(&clock, current.lease_deadline_nanos).await;
    let (current, prepared) =
        wait_for_listener(&platform, &projection, horizon, route, local_backend.permit).await;
    let reopened_gate = prepared.gates[&(route, local_backend.permit)];
    drop(prepared);
    assert!(
        veths(&ingress).is_empty(),
        "expired namespace kept a routed port"
    );
    let ingress = platform.state.lock().unwrap().live[&key(retirement)]
        .namespace
        .clone();
    let exact = || {
        target(
            ingress.clone(),
            source,
            local_listen.local_addr().unwrap(),
            local_backend,
        )
    };
    let probe = direct(exact());
    let (accepted, _) = match tokio::time::timeout(WAIT, local_listen.accept()).await {
        Ok(result) => result.unwrap(),
        Err(error) => {
            eprintln!(
                "probe {:?} to {:?}, socket error {:?}",
                probe.local_addr(),
                probe.peer_addr(),
                probe.take_error()
            );
            eprintln!(
                "reopened gate {reopened_gate:?}, boot-clock sample {:?}",
                clock.sample_non_decreasing()
            );
            eprintln!("ingress namespace:");
            dump_probe_state(&ingress, local_address);
            eprintln!("mesh namespace:");
            dump_probe_state(&first, local_address);
            panic!("local backend did not accept the post-cutoff probe: {error}");
        }
    };
    drop((probe, accepted));
    let mut empty = projection.clone();
    empty.publications[0].project_connections = 0;
    let refused_ports = platform.prepare(&empty, current, &[]).await.unwrap();
    assert!(refused_ports.gates.is_empty());
    refused(exact()).await;

    projection.clock += 10;
    projection.grant_deadline += 10;
    for backend in &mut projection.publications[0].backends {
        backend.valid_until += 10;
    }

    // Restore authority briefly so an explicit withdrawal must close a live stream.
    projection.revision += 1;
    let (current, prepared) =
        wait_for_listener(&platform, &projection, horizon, route, local_backend.permit).await;
    engine
        .reconcile_prepared(current, projection.clone(), prepared)
        .await
        .unwrap();
    let (mut active, _active_peer) = exchange(public_address, &local_listen).await;
    projection.revision += 1;
    projection.publications.clear();
    projection.withdrawals.push(retirement);
    let (_, sent) = clock.sample_non_decreasing().unwrap();
    let closed = engine
        .restrict(current.boot, sent.0, projection.clone())
        .await
        .unwrap();
    assert_eq!(closed.closed, [retirement]);
    assert!(matches!(
        tokio::time::timeout(WAIT, active.read(&mut [0]))
            .await
            .unwrap(),
        Ok(0) | Err(_)
    ));

    // Holding the old namespace open leaves kernel state for the restarted worker to clear.
    drop(platform);
    let restarted = LinuxPlatform::open(host.clone()).unwrap();
    assert_eq!(restarted.state.lock().unwrap().journal.rows.len(), 1);
    restarted
        .prepare_blocking(&projection, horizon(), &[])
        .unwrap();
    assert!(restarted.state.lock().unwrap().journal.rows.is_empty());
    assert!(veths(&ingress).is_empty());

    // Keep a second attachment in the journal and fence it before replaying
    // cleanup. This uses the controller's actual network fence path.
    let mut fenced = projection;
    fenced.revision += 1;
    fenced.withdrawals.clear();
    let mut publication = empty.publications.pop().unwrap();
    publication.generation += 1;
    publication.assignment_id = Uuid::from_u128(17);
    publication.project_connections = 2;
    for backend in &mut publication.backends {
        backend.valid_until += 10;
    }
    let fenced_row = Row::from(&publication).unwrap();

    // A cold attachment can take longer than the packet gate's three-second
    // snapshot window. Prepare it under the lease, then use a fresh snapshot
    // for admission without extending that lease.
    fenced.preparations.push(IngressPreparation {
        listener: fenced_row.retirement,
        assignment_id: publication.assignment_id,
        source: publication.source,
        source_slice_generation: publication.source_slice_generation,
    });
    let preparation = horizon();
    let prepared = restarted.prepare(&fenced, preparation, &[]).await.unwrap();
    assert!(prepared.ports.is_empty());
    assert!(
        restarted
            .state
            .lock()
            .unwrap()
            .live
            .get(&key(fenced_row.retirement))
            .is_some_and(|live| live.activated),
        "restarted worker could not prepare the new attachment"
    );

    fenced.revision += 1;
    fenced.preparations.clear();
    fenced.publications.push(publication);
    let admission = Horizon {
        lease_deadline_nanos: preparation.lease_deadline_nanos,
        ..horizon()
    };
    let prepared = restarted.prepare(&fenced, admission, &[]).await.unwrap();
    assert!(
        prepared.address_in_use.is_empty(),
        "withdrawn listener still occupies its public address"
    );
    assert!(
        prepared.gates.contains_key(&(route, local_backend.permit)),
        "restarted worker did not install the local backend gate"
    );
    assert_eq!(prepared.ports.len(), 1);
    assert_eq!(
        prepared.ports[0].listener.local_addr().unwrap(),
        public_address
    );
    drop(prepared);
    {
        let mut networks = host.networks().unwrap();
        let Networks { controller, floors } = &mut *networks;
        assert_eq!(
            controller
                .execute(
                    NonZeroU64::new(200).unwrap(),
                    network::Command::Fence(project, fenced_row.assignment),
                    None,
                    floors,
                )
                .unwrap(),
            network::Outcome::Fenced,
        );
        assert!(!controller
            .cleanup_slice(project, first_slice, Some(source), floors)
            .unwrap());
    }
    restarted.retire_blocking(fenced_row.retirement).unwrap();
    assert!(restarted.state.lock().unwrap().journal.rows.is_empty());

    let mut networks = host.networks().unwrap();
    let Networks { controller, floors } = &mut *networks;
    controller
        .attach_ingress(next, source, &replacement, floors)
        .unwrap();
}

struct FixtureHost {
    networks_offline: std::sync::atomic::AtomicBool,
    fail_next_network_access: std::sync::atomic::AtomicBool,
    queue: Queue,
    networks: Mutex<Networks>,
    remote: routed::Installed,
    local: Mutex<Vec<LocalReplica>>,
}

fn passing(
    network: network::Network,
    permit: Version,
    handle: network::AttachmentHandle,
) -> LocalReplica {
    LocalReplica {
        network,
        permit,
        handle,
        consumer_refused: false,
        local_until: Some(Instant(u64::MAX)),
    }
}

impl IngressHost for FixtureHost {
    fn queue(&self) -> &Queue {
        &self.queue
    }

    fn networks(&self) -> io::Result<std::sync::MutexGuard<'_, Networks>> {
        if self
            .networks_offline
            .load(std::sync::atomic::Ordering::SeqCst)
            || self
                .fail_next_network_access
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(unavailable());
        }
        self.networks.lock().map_err(|_| unavailable())
    }

    fn installed_prefixes(&self) -> &routed::Installed {
        &self.remote
    }

    fn local_backends(&self, observed_at: Instant) -> io::Result<LocalBackends> {
        let replicas = self.local.lock().map_err(|_| unavailable())?;
        Ok(observed_backends(replicas.iter().copied(), observed_at))
    }

    fn activate_ingress(&self, row: Row) -> io::Result<()> {
        self.networks()?
            .controller
            .routed_boundary(row.subnet)
            .map_err(network_error)?;
        Ok(())
    }
}

fn veths(namespace: &network::NetNamespace) -> Vec<(String, String)> {
    let data = ip(namespace, &["-j", "link", "show", "type", "veth"]);
    serde_json::from_slice::<Vec<Value>>(&data)
        .unwrap()
        .into_iter()
        .map(|link| {
            (
                link["ifname"].as_str().unwrap().to_owned(),
                link["ifalias"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn assert_ipv4_only(namespace: &network::NetNamespace, port: &str) {
    let links: Vec<Value> =
        serde_json::from_slice(&ip(namespace, &["-j", "link", "show", "dev", port])).unwrap();
    assert!(
        matches!(links.as_slice(), [link] if link["ifname"] == port),
        "{port}: {links:?}"
    );
    let addresses: Vec<Value> =
        serde_json::from_slice(&ip(namespace, &["-j", "-6", "addr", "show", "dev", port])).unwrap();
    assert!(
        addresses
            .iter()
            .all(|entry| entry["addr_info"].as_array().is_none_or(Vec::is_empty)),
        "{port} has an IPv6 address: {addresses:?}"
    );
    let routes: Vec<Value> =
        serde_json::from_slice(&ip(namespace, &["-j", "-6", "route", "show", "dev", port]))
            .unwrap();
    assert!(routes.is_empty(), "{routes:?}");
}

async fn sleep_until(clock: &BootClock, nanos: u64) {
    let (_, now) = clock.sample_non_decreasing().unwrap();
    tokio::time::sleep(
        Duration::from_nanos(nanos.saturating_sub(now.0)) + Duration::from_millis(30),
    )
    .await;
}

// The project bridge lives in the host namespace, outside each listener's
// packet gate. Inspect only the port sets in this fixture's namespace.
fn bridge_live_sets(host: &network::NetNamespace) -> Vec<serde_json::Value> {
    enter(host, || {
        let bytes = run("/usr/sbin/nft", &["-j", "list", "ruleset"]);
        let rules: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        rules["nftables"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row.get("set"))
            .filter(|set| set["family"] == "bridge" && set["name"] == "live")
            .cloned()
            .collect()
    })
}

async fn copy_response(client: &mut tokio::net::TcpStream, backend: &mut tokio::net::TcpStream) {
    let payload: Vec<_> = (0..=u8::MAX).cycle().take(16384).collect();
    let mut received = vec![0; payload.len()];
    tokio::time::timeout(WAIT, async {
        tokio::try_join!(
            backend.write_all(&payload),
            client.read_exact(&mut received)
        )
        .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(received, payload);
}

const REVOKED: Uuid = Uuid::from_u128(2);
const SETTLE: Duration = Duration::from_secs(5);

type Gated = BTreeMap<(Object, Version), GateWindow>;

/// Hands the driver the real Linux adapter and reports each preparation's
/// revision with the packet gates it returned, or `None` on an error.
struct Recorded {
    platform: LinuxPlatform,
    prepared: mpsc::UnboundedSender<(Version, Option<Gated>)>,
}

impl Platform for Recorded {
    fn connector(&self) -> Arc<dyn Connector> {
        self.platform.connector()
    }

    fn prepare<'a>(
        &'a self,
        projection: &'a IngressProjection,
        horizon: Horizon,
        already_bound: &'a [BoundAddress],
    ) -> Pin<Box<dyn Future<Output = io::Result<PreparedPorts>> + Send + 'a>> {
        Box::pin(async move {
            let prepared = self
                .platform
                .prepare(projection, horizon, already_bound)
                .await;
            let gates = prepared
                .as_ref()
                .ok()
                .map(|prepared| prepared.gates.clone());
            let _ = self.prepared.send((projection.revision, gates));
            prepared
        })
    }

    fn withdrawn(
        &self,
        retirement: IngressRetirement,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>> {
        self.platform.withdrawn(retirement)
    }
}

/// The mesh worker's revision state machine and in-memory data plane, on
/// the host's boot clock. Each use first moves its clock to the live
/// boot-clock reading, so its grant deadline is a real kernel-clock time.
struct LiveMesh<'a> {
    machine: RefCell<Machine<'a>>,
    time: &'a Cell<Duration>,
    clock: &'a BootClock,
    subject: SubjectId,
}

impl<'a> LiveMesh<'a> {
    fn now(&self) -> RefMut<'_, Machine<'a>> {
        let (_, now) = self.clock.sample_non_decreasing().unwrap();
        self.time.set(Duration::from_nanos(now.0));
        self.machine.borrow_mut()
    }

    /// Answer a fresh challenge with the plan committed at `revision`, then
    /// publish that plan's project prefixes where the refresh thread reads
    /// them. Nothing else changes the published prefixes.
    fn deliver(
        &self,
        revision: u64,
        routes: &[(Uuid, canaveral_mesh::ProjectPrefix)],
        published: &Mutex<routed::Prefixes>,
    ) -> crate::node_enrolment::mesh::Grant {
        let mut machine = self.now();
        let nonce = machine.challenge();
        machine
            .receive(routed_peer_plan(self.subject, revision, nonce, routes))
            .unwrap();
        *published.lock().unwrap() = machine.project_prefixes();
        machine
            .grant()
            .expect("a delivered plan opens the mesh grant")
    }
}

async fn step<T>(events: &mut mpsc::UnboundedReceiver<T>, name: &str) -> T {
    tokio::time::timeout(Duration::from_secs(30), events.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {name}"))
        .unwrap_or_else(|| panic!("driver closed the channel before {name}"))
}

type Requests = mpsc::UnboundedReceiver<(
    ControlRequest,
    oneshot::Sender<Result<ControlReply, Failure>>,
)>;

fn describe(request: &ControlRequest) -> String {
    match request {
        ControlRequest::Snapshot {
            observations: IngressObservations(states),
            ..
        } => format!("a snapshot request observing {states:?}"),
        ControlRequest::Withdrawn { withdrawal, .. } => {
            format!("a withdrawal acknowledgement for {withdrawal:?}")
        }
        ControlRequest::Certificate { listener, .. } => {
            format!("a certificate request for {listener:?}")
        }
    }
}

/// Like `step`, but the driver's next control request arriving first fails
/// at once with `skipped`, the reason the driver dropped the reply early.
/// The driver only retries silently, so a bare timeout names no cause.
async fn after_reply<T>(
    events: &mut mpsc::UnboundedReceiver<T>,
    requests: &mut Requests,
    name: &str,
    skipped: &str,
) -> T {
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::select! {
            biased;
            event = events.recv() => event
                .unwrap_or_else(|| panic!("driver closed the channel before {name}")),
            request = requests.recv() => {
                let (request, _) = request
                    .unwrap_or_else(|| panic!("driver closed the requests before {name}"));
                panic!(
                    "the driver sent {} before {name}: {skipped}",
                    describe(&request)
                )
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {name} with no further control request"))
}

/// The driver probes the mesh only after the reactor accepted the reply's
/// restriction, which refuses a revision it has seen and a malformed policy,
/// and only while the descriptor limit admits the projected capacity.
const NOT_RESTRICTED: &str = "the reactor refused to restrict the reply \
    (a repeated or older projection revision, or a policy it rejects), \
    or the descriptor limit refused its capacity";
/// The driver prepares gates only for a lease horizon that covers the grant.
const NO_HORIZON: &str = "the reply's mesh revision, boot or send time \
    did not cover the probed mesh grant";

fn observed(request: &ControlRequest) -> BTreeMap<IngressRuntimeState, Vec<Version>> {
    let ControlRequest::Snapshot {
        observations: IngressObservations(states),
        ..
    } = request
    else {
        panic!("expected a snapshot request");
    };
    states.clone()
}

fn listening(generations: &[Version]) -> BTreeMap<IngressRuntimeState, Vec<Version>> {
    BTreeMap::from([(IngressRuntimeState::Listening, generations.to_vec())])
}

/// Connect through `address` and return the client, the backend end it
/// reached and that backend's index, after the tag crossed both ways.
async fn admit(
    address: SocketAddr,
    backends: [&tokio::net::TcpListener; 3],
    tag: &[u8],
) -> (tokio::net::TcpStream, tokio::net::TcpStream, usize) {
    let mut client = tokio::time::timeout(WAIT, tokio::net::TcpStream::connect(address))
        .await
        .unwrap()
        .unwrap();
    client.write_all(tag).await.unwrap();
    let (mut server, index) = tokio::time::timeout(WAIT, async {
        tokio::select! {
            accepted = backends[0].accept() => (accepted.unwrap().0, 0),
            accepted = backends[1].accept() => (accepted.unwrap().0, 1),
            accepted = backends[2].accept() => (accepted.unwrap().0, 2),
        }
    })
    .await
    .expect("no backend received the admitted connection");
    let mut received = vec![0; tag.len()];
    tokio::time::timeout(WAIT, server.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, tag);
    server.write_all(tag).await.unwrap();
    tokio::time::timeout(WAIT, client.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, tag);
    (client, server, index)
}

async fn relays(
    client: &mut tokio::net::TcpStream,
    server: &mut tokio::net::TcpStream,
    namespace: &network::NetNamespace,
    backend: Ipv4Addr,
) {
    let tag = b"before the deadline";
    let send = async |direction: &str,
                      sender: &mut tokio::net::TcpStream,
                      receiver: &mut tokio::net::TcpStream| {
        let mut received = vec![0; tag.len()];
        if let Err(error) = sender.write_all(tag).await {
            dump_probe_state(namespace, backend);
            panic!("write {direction} via {backend} failed: {error}");
        }
        let read = tokio::time::timeout(WAIT, receiver.read_exact(&mut received)).await;
        if !matches!(read, Ok(Ok(_))) {
            dump_probe_state(namespace, backend);
            panic!("relay {direction} via {backend} stopped before the mesh deadline: {read:?}");
        }
        assert_eq!(&received, tag);
    };
    send("client to backend", client, server).await;
    send("backend to client", server, client).await;
}

async fn closed(stream: &mut tokio::net::TcpStream) {
    let result = tokio::time::timeout(SETTLE, stream.read(&mut [0]))
        .await
        .expect("a stream kept forwarding past the mesh deadline");
    assert!(matches!(result, Ok(0) | Err(_)), "stream kept forwarding");
}

/// The reactor closes a listener within one watch interval of its window.
async fn public_closed(address: SocketAddr) {
    tokio::time::timeout(SETTLE, async {
        while tokio::net::TcpStream::connect(address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a public listener stayed open");
}

async fn until(within: Duration, condition: impl Fn() -> bool, what: &str) {
    tokio::time::timeout(within, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out: {what}"));
}

async fn silent(backend: &tokio::net::TcpListener) {
    assert!(
        tokio::time::timeout(Duration::from_millis(300), backend.accept())
            .await
            .is_err(),
        "a closed route reached a backend"
    );
}

/// Proof 9 on the Linux adapter. The production ingress driver runs on the
/// host boot clock against `LinuxPlatform`, which installs real nftables
/// gates in isolated namespaces and dials backends across a veth "mesh"
/// link. The mesh grant comes from the worker's revision state machine. The
/// test holds back, fails or delivers control and mesh replies. Waiting out
/// the 20 second mesh lease takes about half a minute of real time.
#[tokio::test]
#[ignore = "requires isolated Linux network namespaces, nftables and conntrack"]
async fn routed_ingress_expires_a_missed_revocation_and_reopens_only_retained_backends() {
    revocation_trial(false).await;
}

#[tokio::test]
#[ignore = "requires an isolated Linux KVM guest, a disposable TAP and pinned boot media"]
async fn routed_ingress_cuts_a_live_kvm_stream_before_reopening_other_backends() {
    revocation_trial(true).await;
}

async fn revocation_trial(with_vm: bool) {
    assert_eq!(std::env::var("CNV_INGRESS_FIXTURE").as_deref(), Ok("1"));
    let defaults = IngressLimits::default();
    assert!(
        canaverald::ingress::descriptor_budget_allows(
            rustix::process::getrlimit(rustix::process::Resource::Nofile).current,
            defaults.node_listeners,
            defaults.node_connections,
        ),
        "the driver refuses the default ingress limits under this open file limit"
    );
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_test_writer()
        .try_init();
    let first = network::NetNamespace::ingress().unwrap();
    let second = network::NetNamespace::ingress().unwrap();
    connect_mesh(&first, &second);
    let mut journal = tempfile::Builder::new();
    journal.permissions(fs::Permissions::from_mode(0o700));
    let local_state = journal.tempdir().unwrap();
    let remote_state = journal.tempdir().unwrap();
    let mut local = controller(&first, &local_state.path().canonicalize().unwrap());
    let mut remote = controller(&second, &remote_state.path().canonicalize().unwrap());
    let floors = network_floors();
    let project = make_network(1);
    let first_slice = subnet([10, 128, 0, 0]);
    let second_slice = subnet([10, 128, 0, 64]);
    local.ensure_ingress(project, first_slice, &floors).unwrap();
    remote
        .ensure_ingress(project, second_slice, &floors)
        .unwrap();
    let local_address = Ipv4Addr::new(10, 128, 0, 3);
    let remote_address = Ipv4Addr::new(10, 128, 0, 66);
    let (remote_guest, _) = attach(&mut remote, project, remote_address, 13);
    let mut vm = with_vm.then(|| vm::Probe::launch(&mut remote, project));
    if let Some(probe) = &mut vm {
        probe.wait_for_boot(&remote_guest).await;
    }
    let (local_guest, local_handle) = attach(&mut local, project, local_address, 11);
    // Route `retained` has a backend on this host and one on the remote host.
    // Route `revoked` has its only backend on the remote host, whose mesh key
    // control revokes while this host is cut off.
    let local_listen = listener(&local_guest, local_address);
    let shared_listen = listener(&remote_guest, remote_address);
    let remote_only_listen = listener(&remote_guest, remote_address);
    let backends = [&local_listen, &shared_listen, &remote_only_listen];
    run(
        "/usr/sbin/ip",
        &["addr", "add", "192.0.2.27/32", "dev", "lo"],
    );
    let reserved = [(); 3].map(|()| bind_public("192.0.2.27:0".parse().unwrap()).unwrap());
    let [retained_public, revoked_public, vm_public] = reserved
        .each_ref()
        .map(|listener| listener.local_addr().unwrap());
    drop(reserved);
    let node = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 1,
    };
    let revoked_host = NodeActor {
        node_id: REVOKED,
        incarnation: 1,
    };
    let subject = SubjectId {
        installation_id: Uuid::from_u128(1),
        node_id: node.node_id,
        incarnation: node.incarnation,
    };
    let route = |id| Object {
        collection: Collection::Permanent {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from(project.project),
            },
            resource_kind: PermanentKind::Route,
        },
        id: Uuid::from_u128(id),
    };
    let (retained, revoked) = (route(15), route(16));
    let vm_route = route(17);
    let (retained_source, revoked_source) =
        (Ipv4Addr::new(10, 128, 0, 2), Ipv4Addr::new(10, 128, 0, 5));
    let backend =
        |permit, node, listen: &tokio::net::TcpListener, slice: network::Subnet, valid_until| {
            let SocketAddr::V4(address) = listen.local_addr().unwrap() else {
                unreachable!()
            };
            IngressBackend {
                permit,
                node,
                slice_generation: 1,
                slice_base: slice.base,
                address: *address.ip(),
                port: address.port(),
                valid_until,
            }
        };
    let local_backend = backend(1, node, &local_listen, first_slice, 1);
    let shared_backend = backend(2, revoked_host, &shared_listen, second_slice, 1);
    let remote_only_backend = backend(3, revoked_host, &remote_only_listen, second_slice, 1);
    let publication =
        |route, generation, address: SocketAddr, source, backends| IngressPublication {
            route,
            generation,
            port: address.port(),
            addresses: vec![address.ip()],
            assignment_id: Uuid::from_u128(20 + u128::from(generation)),
            source,
            source_slice_generation: 1,
            project_connections: 4,
            backends,
        };
    // Every snapshot below still lists the revoked host's permits, the worst
    // case for a control projection that has not dropped them.
    let projection = |revision, clock: u64| {
        let valid = |backend: IngressBackend| IngressBackend {
            valid_until: clock + 35,
            ..backend
        };
        let mut projection = IngressProjection {
            version: INGRESS_PROJECTION_VERSION,
            node,
            revision,
            clock,
            grant_deadline: clock + 35,
            limits: IngressLimits::default(),
            preparations: Vec::new(),
            withdrawals: Vec::new(),
            hostname_challenges: Vec::new(),
            hostname_http: Vec::new(),
            hostname_https: Vec::new(),
            publications: vec![
                publication(
                    retained,
                    1,
                    retained_public,
                    retained_source,
                    vec![valid(local_backend), valid(shared_backend)],
                ),
                publication(
                    revoked,
                    2,
                    revoked_public,
                    revoked_source,
                    vec![valid(remote_only_backend)],
                ),
            ],
        };
        if with_vm {
            projection.publications.push(publication(
                vm_route,
                3,
                vm_public,
                Ipv4Addr::new(10, 128, 0, 6),
                vec![valid(IngressBackend {
                    permit: 4,
                    address: vm::ADDRESS,
                    port: vm::PORT,
                    ..remote_only_backend
                })],
            ));
        }
        projection
    };
    // Control issues every snapshot at a new revision on its own clock,
    // and the reactor refuses a revision it has restricted or applied. Its
    // control clock must also advance within the snapshot age, so this one
    // ticks with real seconds from 10.
    let issued_revision = Cell::new(0);
    let control_started = std::time::Instant::now();
    let issue = || {
        issued_revision.set(issued_revision.get() + 1);
        projection(
            issued_revision.get(),
            10 + control_started.elapsed().as_secs(),
        )
    };
    let snapshot = |nonce, mesh_revision, projection| {
        Ok(ControlReply {
            nonce,
            recipient: subject,
            controller: node,
            projection: Some(Box::new(projection)),
            mesh_revision: Some(mesh_revision),
            certificate: None,
        })
    };

    let state = crate::node_enrolment::private_scratch();
    let host = Arc::new(FixtureHost {
        networks_offline: Default::default(),
        fail_next_network_access: Default::default(),
        queue: Queue::test_queue(state.path().join("queue"), subject),
        networks: Mutex::new(Networks {
            controller: local,
            floors: floors.clone(),
        }),
        remote: Arc::new(threads::Fresh::new(threads::MESH_PREFIX_FRESHNESS)),
        local: Mutex::new(vec![passing(project, local_backend.permit, local_handle)]),
    });
    let platform = LinuxPlatform::open(host.clone()).unwrap();
    let namespace = |listener: IngressRetirement| {
        platform.state.lock().unwrap().live[&key(listener)]
            .namespace
            .clone()
    };
    let clock = BootClock::open().unwrap();
    let (boot, now) = clock.sample_non_decreasing().unwrap();
    let mesh_state = tempfile::tempdir().unwrap();
    let time = Cell::new(Duration::from_nanos(now.0));
    let mesh = LiveMesh {
        machine: RefCell::new(Machine::fresh_on_boot(
            mesh_state.path(),
            subject,
            &time,
            boot,
        )),
        time: &time,
        clock: &clock,
        subject,
    };

    // Mesh revision 10 gives this host a path and a project route to the
    // remote host. The refresh thread reads the delivered plan's prefixes
    // as it reads the mesh report on a routed host.
    let prefix = canaveral_mesh::ProjectPrefix::try_from(second_slice.base).unwrap();
    let routes = [(REVOKED, prefix)];
    let published = Arc::new(Mutex::new(routed::Prefixes::new()));
    mesh.deliver(10, &routes, &published);
    let refresh = || {
        let published = published.clone();
        threads::refreshing(&threads::MESH_PREFIXES, host.remote.clone(), move || {
            published.lock().unwrap().clone()
        })
        .unwrap()
    };
    let reachable = || host.remote_prefixes().contains(&(revoked_host, prefix));
    // A stalled refresh stops remote reachability within one second.
    let stalled = refresh();
    until(
        WAIT,
        &reachable,
        "the refresh thread never published the remote prefix",
    )
    .await;
    drop(stalled);
    assert!(reachable(), "the last refresh expired early");
    tokio::time::sleep(threads::MESH_PREFIX_FRESHNESS).await;
    assert!(host.remote_prefixes().is_empty());
    let _refresh = refresh();
    until(
        WAIT,
        &reachable,
        "the refresh thread never published the remote prefix",
    )
    .await;

    let (prepared_tx, mut prepared) = mpsc::unbounded_channel();
    let (requests_tx, mut requests) = mpsc::unbounded_channel::<(
        ControlRequest,
        oneshot::Sender<Result<ControlReply, Failure>>,
    )>();
    let (probes_tx, mut probes) = mpsc::unbounded_channel();
    let driving = drive(
        &host.queue.root,
        subject,
        Some(Arc::new(Recorded {
            platform: platform.clone(),
            prepared: prepared_tx,
        })),
        |controller| {
            assert_eq!(controller, node.node_id);
            let grant = mesh.now().grant();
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
        // Positive control. The mesh worker renews before each snapshot, as
        // its own loop does, until every listener and gate holds.
        // The first preparation builds the source attachments, about a
        // second each, which can leave the last gate less than the one
        // second of admission the kernel gate requires. It then installs on
        // the next snapshot, which reuses those attachments.
        let mut all = BTreeSet::from([(retained, 1), (retained, 2), (revoked, 3)]);
        let generations: &[Version] = if with_vm {
            all.insert((vm_route, 4));
            &[1, 2, 3]
        } else {
            &[1, 2]
        };
        let started = std::time::Instant::now();
        let (mut request, mut respond) = step(&mut requests, "the first snapshot request").await;
        let mut answered;
        let (deadline, earliest_gate) = loop {
            mesh.deliver(10, &routes, &published);
            let issued = issue();
            let expected = issued.revision;
            answered = clock.sample_non_decreasing().unwrap().1 .0;
            assert!(respond.send(snapshot(request.nonce(), 10, issued)).is_ok());
            let grant = after_reply(&mut probes, &mut requests, "a probe", NOT_RESTRICTED)
                .await
                .expect("the renewed mesh grant");
            assert_eq!(grant.revision, Some(10));
            let (revision, gates) =
                after_reply(&mut prepared, &mut requests, "a preparation", NO_HORIZON).await;
            assert_eq!(revision, expected);
            (request, respond) = step(&mut requests, "the next snapshot request").await;
            // A successful preparation can also return gates retained from
            // an earlier snapshot. Check the actual installed windows before
            // choosing the grant against which to time the positive control.
            let deadline = u64::try_from(grant.deadline.as_nanos()).unwrap();
            eprintln!("ingress preparation {revision} on the boot clock: reply {answered}, mesh deadline {deadline}, gates {gates:?}");
            if let Some(windows) = &gates {
                for window in windows.values() {
                    assert!(window.flow_until <= deadline, "gate outlives mesh grant");
                    assert!(
                        window.accept_until
                            <= answered + u64::try_from(MAX_SNAPSHOT_AGE.as_nanos()).unwrap()
                    );
                }
                if windows.keys().eq(all.iter()) && observed(&request) == listening(generations) {
                    let earliest = windows.values().map(|gate| gate.flow_until).min().unwrap();
                    if deadline - earliest < 1_010_000_000 {
                        break (deadline, earliest);
                    }
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "ingress never admitted all routes: {gates:?}, {:?}",
                observed(&request)
            );
        };
        // This request is held: control is cut off from here on, while it
        // commits the revocation at index 12. No mesh renewal is answered.
        // The snapshot control issued for it, committed at index 11, takes
        // the next revision and the control clock of this moment.
        let held = issue();
        let mut vm_stream = if let Some(vm) = &vm {
            Some(vm.admit(vm_public, &clock, deadline).await)
        } else {
            None
        };
        let mut streams = Vec::new();
        for (address, tag) in [
            (retained_public, b"retained seq 1"),
            (retained_public, b"retained seq 2"),
            (revoked_public, b"revoked  seq 1"),
        ] {
            streams.push(admit(address, backends, tag).await);
        }
        let mut reached: Vec<_> = streams.iter().map(|(_, _, index)| *index).collect();
        reached.sort_unstable();
        assert_eq!(reached, [0, 1, 2]);
        // Kernel flows that bypass the reactor and pass the packet gate.
        let retained_listener = IngressRetirement {
            route: retained,
            generation: 1,
        };
        let revoked_listener = IngressRetirement {
            route: revoked,
            generation: 2,
        };
        let probe = |listener, source, listen: &tokio::net::TcpListener, backend| {
            target(
                namespace(listener),
                source,
                listen.local_addr().unwrap(),
                backend,
            )
        };
        let mut kernel = Vec::new();
        for (listener, source, listen, backend) in [
            (
                retained_listener,
                retained_source,
                &local_listen,
                local_backend,
            ),
            (
                revoked_listener,
                revoked_source,
                &remote_only_listen,
                remote_only_backend,
            ),
        ] {
            let client = direct(probe(listener, source, listen, backend));
            let (server, _) = tokio::time::timeout(WAIT, listen.accept())
                .await
                .unwrap()
                .unwrap();
            kernel.push((client, server));
        }
        for (client, server) in &mut kernel {
            copy_response(client, server).await;
        }

        // New admission ends at the snapshot age, in the reactor and in the
        // kernel gate, without any message.
        // The snapshot was sent before it was answered, so its admission has
        // ended by then. Probing earlier would hand the reactor live flows.
        sleep_until(
            &clock,
            answered + u64::try_from(MAX_SNAPSHOT_AGE.as_nanos()).unwrap(),
        )
        .await;
        public_closed(retained_public).await;
        public_closed(revoked_public).await;
        if with_vm {
            public_closed(vm_public).await;
            let refused = clock.sample_non_decreasing().unwrap().1 .0;
            assert!(refused < deadline);
            eprintln!("KVM ingress new admission closed by {refused} host boot ns");
        }
        for (listener, source, listen, backend) in [
            (
                retained_listener,
                retained_source,
                &local_listen,
                local_backend,
            ),
            (
                retained_listener,
                retained_source,
                &shared_listen,
                shared_backend,
            ),
            (
                revoked_listener,
                revoked_source,
                &remote_only_listen,
                remote_only_backend,
            ),
        ] {
            refused(probe(listener, source, listen, backend)).await;
        }

        // The attachment's host bridge reserves 2 s for tool dispatch and
        // floors the remaining timeout to seconds (network::linux::policy).
        // Probe after admission closes, before even that earlier cutoff.
        // Leave 10 ms for conversion to milliseconds, as for the gate above.
        // A retained gate can be older than the final mesh grant. Each
        // attachment lasts at least to its gate's flow cutoff.
        let bridge_bound = earliest_gate - 3_010_000_000;
        let host_links = veths(&first);
        let ingress_ports = [retained_listener, revoked_listener].map(|listener| {
            let links = veths(&namespace(listener));
            assert_eq!(links.len(), 1);
            let alias = &links[0].1;
            assert!(!alias.is_empty());
            let mut matching = host_links.iter().filter(|(_, other)| other == alias);
            let (name, _) = matching.next().expect("ingress port on the project bridge");
            assert!(matching.next().is_none(), "ambiguous ingress veth alias");
            name.as_str()
        });
        assert_ne!(ingress_ports[0], ingress_ports[1]);
        sleep_until(&clock, earliest_gate - 5_000_000_000).await;
        let sampled = clock.sample_non_decreasing().unwrap().1 .0;
        let ports = bridge_live_sets(&first);
        eprintln!("bridge ports before the established stream probes at {sampled}: {ports:?}");
        let mut probe_end = bridge_bound;
        for name in ingress_ports {
            // nft JSON gives the remaining timeout in whole seconds.
            // Count down from before the read and finish within both bounds.
            let entry = ports
                .iter()
                .filter_map(|set| set["elem"].as_array())
                .flatten()
                .find(|row| row["elem"]["val"] == name)
                .unwrap_or_else(|| panic!("bridge port {name} has no live element"));
            let seconds = entry["elem"]["expires"].as_u64().expect("port expires");
            assert!(seconds > 0, "bridge port {name} is expiring");
            probe_end = probe_end.min(sampled + seconds * 1_000_000_000);
        }
        let check_window = |what: &str, index| {
            let now = clock.sample_non_decreasing().unwrap().1 .0;
            eprintln!("{what} backend {index}: boot {now}, first packet gate {earliest_gate}, mesh deadline {deadline}");
            assert!(
                now < earliest_gate && now < probe_end,
                "positive probe missed the gate or the live bridge window at {probe_end}"
            );
        };
        for (index, (client, server)) in kernel.iter_mut().enumerate() {
            check_window("kernel", index);
            copy_response(client, server).await;
        }
        for (client, server, index) in &mut streams {
            check_window("reactor", *index);
            let listener = if *index == 2 {
                revoked_listener
            } else {
                retained_listener
            };
            let address = if *index == 0 {
                local_address
            } else {
                remote_address
            };
            relays(client, server, &namespace(listener), address).await;
        }
        if let Some((probe, stream)) = vm.as_ref().zip(vm_stream.as_mut()) {
            probe.exchange(stream, &clock, deadline, 2).await;
        }
        check_window("completed", streams.len());
        // Diagnostic only. Whether the bridge timeout has already fired
        // depends on the dispatch delay. No expiry claim relies on this read.
        sleep_until(&clock, deadline - 1_500_000_000).await;
        let ports = bridge_live_sets(&first);
        eprintln!("bridge ports inside the dispatch reserve: {ports:?}");
        // The public client leg does not cross the project bridge. Earlier
        // payloads were drained. It must still be open, with nothing to read.
        for (client, _, _) in &streams {
            assert!(
                matches!(client.try_read(&mut [0]), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
                "reactor closed or sent unexpected data before its installed cutoff"
            );
        }
        assert!(mesh.now().admits(REVOKED));
        let renewal = mesh.now().challenge();

        // The local deadline closes every stream without any message. The
        // gate expires with the reactor's window and can drop its FIN to a
        // backend, so a backend end must only stop receiving.
        sleep_until(&clock, deadline).await;
        if let Some((probe, stream)) = vm.as_ref().zip(vm_stream.as_mut()) {
            probe
                .expired(stream, &remote_guest, vm_public, &clock, deadline)
                .await;
        }
        for (client, server, _) in &mut streams {
            closed(client).await;
            assert!(
                !matches!(
                    tokio::time::timeout(Duration::from_millis(350), server.read(&mut [0])).await,
                    Ok(Ok(bytes)) if bytes > 0
                ),
                "a backend received payload after the mesh deadline"
            );
        }
        for (client, server) in &mut kernel {
            let _ = server.write_all(b"past cutoff").await;
            assert!(
                !matches!(
                    tokio::time::timeout(Duration::from_millis(350), client.read(&mut [0])).await,
                    Ok(Ok(bytes)) if bytes > 0
                ),
                "kernel forwarded payload after the mesh deadline"
            );
        }
        assert!(mesh.now().grant().is_none());
        assert!(!mesh.now().admits(REVOKED));
        assert!(matches!(
            mesh.now()
                .receive(routed_peer_plan(subject, 11, renewal, &routes)),
            Err(Refusal::RenewalAfterExpiry)
        ));
        // No plan has arrived, so the published prefixes still name the
        // revoked host. A real mesh report would drop them with its gate.
        assert!(reachable());

        // The link returns. A fresh mesh challenge is answered with the
        // committed plan, which drops the revoked host and its route.
        let caught_up = mesh.deliver(12, &[], &published);
        assert_eq!(caught_up.revision, Some(12));
        assert!(!mesh.now().admits(REVOKED));
        until(
            threads::MESH_PREFIX_FRESHNESS,
            || !reachable(),
            "the delivered plan did not withdraw the remote prefix",
        )
        .await;

        // The ingress snapshot committed at index 11 was held back. It
        // arrives after the mesh grant and must not reopen forwarding.
        assert!(respond.send(Err(Failure::Network)).is_ok());
        let (request, respond) = step(&mut requests, "the request for the held snapshot").await;
        assert!(respond.send(snapshot(request.nonce(), 11, held)).is_ok());
        let current = after_reply(
            &mut probes,
            &mut requests,
            "the probe for the held snapshot",
            NOT_RESTRICTED,
        )
        .await
        .unwrap();
        assert_eq!(current.revision, Some(12));
        let (mut request, mut respond) =
            step(&mut requests, "the barrier after the held snapshot").await;
        assert!(matches!(
            prepared.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(observed(&request).is_empty());
        if let Some(probe) = &vm {
            probe
                .excluded(&remote_guest, vm_public, &clock, "stale")
                .await;
        }
        assert!(tokio::net::TcpStream::connect(retained_public)
            .await
            .is_err());
        assert!(tokio::net::TcpStream::connect(revoked_public)
            .await
            .is_err());
        // Probe all three for the same interval. The next request is
        // already ageing while the fixture checks these listeners.
        tokio::join!(
            silent(backends[0]),
            silent(backends[1]),
            silent(backends[2])
        );

        // Complete catch-up reopens only what current access allows.
        let only = BTreeSet::from([(retained, 1)]);
        let started = std::time::Instant::now();
        loop {
            mesh.deliver(12, &[], &published);
            let issued = issue();
            let expected = issued.revision;
            assert!(respond.send(snapshot(request.nonce(), 12, issued)).is_ok());
            assert_eq!(
                after_reply(
                    &mut probes,
                    &mut requests,
                    "a probe after catch-up",
                    NOT_RESTRICTED,
                )
                .await
                .unwrap()
                .revision,
                Some(12)
            );
            let (revision, gates) = after_reply(
                &mut prepared,
                &mut requests,
                "a preparation after catch-up",
                NO_HORIZON,
            )
            .await;
            assert_eq!(revision, expected);
            assert!(
                gates
                    .as_ref()
                    .is_none_or(|gates| gates.keys().all(|gate| only.contains(gate))),
                "catch-up gated a revoked backend: {gates:?}"
            );
            (request, respond) = step(&mut requests, "a barrier after catch-up").await;
            let now = clock.sample_non_decreasing().unwrap().1 .0;
            let retained_window = gates.as_ref().and_then(|gates| gates.get(&(retained, 1)));
            eprintln!("retained backend after catch-up at boot {now}: {retained_window:?}");
            if gates
                .as_ref()
                .is_some_and(|gates| gates.keys().eq(only.iter()))
                // Observations describe the last reconciliation. A
                // listener can have closed before this request arrives.
                && retained_window.is_some_and(|window| now < window.accept_until)
                && observed(&request) == listening(&[1])
            {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "catch-up never reopened the retained route: {gates:?}, {:?}",
                observed(&request)
            );
        }
        for (sequence, tag) in [b"caught up seq 1", b"caught up seq 2", b"caught up seq 3"]
            .into_iter()
            .enumerate()
        {
            eprintln!(
                "post-catch-up admission {} at boot {}",
                sequence + 1,
                clock.sample_non_decreasing().unwrap().1 .0
            );
            let (_, _, index) = admit(retained_public, backends, tag).await;
            assert_eq!(index, 0, "a new connection reached the revoked host");
        }
        assert!(tokio::net::TcpStream::connect(revoked_public)
            .await
            .is_err());
        refused(probe(
            retained_listener,
            retained_source,
            &shared_listen,
            shared_backend,
        ))
        .await;
        silent(&shared_listen).await;
        silent(&remote_only_listen).await;
        if let Some(probe) = &vm {
            probe
                .excluded(&remote_guest, vm_public, &clock, "current")
                .await;
        }
    };
    tokio::select! {
        _ = driving => panic!("ingress driver exited"),
        _ = verify => {}
    }
    if let Some(vm) = vm {
        vm.finish().await;
    }
}
