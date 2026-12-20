use super::*;
use crate::node_enrolment::private_scratch;
use clap::Parser;
use std::{os::unix::process::ExitStatusExt, path::PathBuf, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

const CHILD_TEST: &str = "node_enrolment::control::recovery_tests::enrolment_boundary_child";
const LIMIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn enrolment_boundary_child() {
    let Some(directory) = std::env::var_os("CANAVERAL_TEST_ENROLMENT_DIRECTORY").map(PathBuf::from)
    else {
        return;
    };
    match std::env::var("CANAVERAL_TEST_ENROLMENT_ROLE")
        .unwrap()
        .as_str()
    {
        "control" => {
            let store = Arc::new(
                SqliteStore::open(
                    directory.join("store.sqlite3"),
                    canaveral_store::OpenOptions::default(),
                )
                .await
                .unwrap(),
            );
            let bind = std::env::var("CANAVERAL_TEST_ENROLMENT_ENDPOINT").unwrap();
            let socket = TcpListener::bind(bind).await.unwrap();
            println!("ENROLMENT_LISTENING {}", socket.local_addr().unwrap());
            let (_stop, receiver) = tokio::sync::watch::channel(());
            listen(
                Listener {
                    socket: Some(socket),
                    ..Listener::new(None)
                },
                store,
                &directory,
                true,
                600,
                None,
                receiver,
            )
            .await;
        }
        mode @ ("join" | "active") => {
            let args = crate::local_cli::Args::try_parse_from([
                "canaverald",
                "join",
                "--state-dir",
                directory.to_str().unwrap(),
                "--offer-file",
                directory.join("offer").to_str().unwrap(),
            ])
            .unwrap();
            let result = crate::local_cli::run(args).await;
            if mode == "active" {
                assert!(matches!(
                    result,
                    Err(Failure::Local(
                        "state directory already belongs to an installation"
                    ))
                ));
            } else {
                assert!(result.is_ok(), "join failed");
            }
        }
        _ => panic!("unknown recovery fixture role"),
    }
}

struct Process {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Process {
    fn start(role: &str, directory: &Path, boundary: &str, endpoint: SocketAddr) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--nocapture"])
            .env("CANAVERAL_TEST_ENROLMENT_ROLE", role)
            .env("CANAVERAL_TEST_ENROLMENT_DIRECTORY", directory)
            .env("CANAVERAL_TEST_ENROLMENT_BOUNDARY", boundary)
            .env("CANAVERAL_TEST_ENROLMENT_ENDPOINT", endpoint.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self { child, lines }
    }

    async fn marker(&mut self, prefix: &str) -> String {
        timeout(LIMIT, async {
            while let Some(line) = self.lines.next_line().await.unwrap() {
                if let Some(value) = line.strip_prefix(prefix) {
                    return value.to_owned();
                }
            }
            panic!("child exited before marker {prefix}");
        })
        .await
        .expect("child missed enrolment checkpoint")
    }

    async fn kill(mut self) {
        self.child.start_kill().unwrap();
        assert_eq!(
            timeout(LIMIT, self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .signal(),
            Some(libc::SIGKILL)
        );
    }

    async fn finish(mut self) {
        assert!(timeout(LIMIT, self.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
    }
}

#[tokio::test]
async fn enrolment_survives_sigkill_at_every_durable_boundary() {
    let control = private_scratch();
    let member = private_scratch();
    let member_state = member.path().join("state");
    private_file::private_state_dir(&member_state).unwrap();
    let db = control.path().join("store.sqlite3");
    let (store, operator) = super::tests::fixture(control.path(), &db).await;
    let token = CredentialKind::Join.generate().unwrap();
    propose(
        &*store,
        None,
        operator,
        Mutation::CreateJoinToken {
            id: Uuid::new_v4(),
            verifier: CredentialKind::Join.verifier(&token).unwrap(),
            ttl_seconds: None,
            name: None,
            roles: None,
        },
        Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(b"boundary fixture"),
        }),
    )
    .await
    .unwrap();
    let ca = control_identity(&store, control.path(), true, None)
        .await
        .unwrap()
        .unwrap();
    let installation_id = store.identity().installation_id;
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();

    let mut server = Process::start(
        "control",
        control.path(),
        "consumed",
        "127.0.0.1:0".parse().unwrap(),
    );
    let endpoint: SocketAddr = server.marker("ENROLMENT_LISTENING ").await.parse().unwrap();
    assert!(endpoint.ip().is_loopback());
    let offer = Offer {
        epoch: None,
        installation_id,
        endpoints: vec![endpoint],
        authorities: vec![ca.certificate],
        token,
    };
    private_file::write_durable(
        &member_state.join("offer"),
        offer.encode().unwrap().as_bytes(),
        false,
    )
    .unwrap();

    let mut client = Process::start("join", &member_state, "pending", endpoint);
    assert_eq!(client.marker("ENROLMENT_BOUNDARY ").await, "pending");
    client.kill().await;
    let client = Process::start("join", &member_state, "", endpoint);
    assert_eq!(server.marker("ENROLMENT_BOUNDARY ").await, "consumed");
    client.kill().await;
    server.kill().await;

    let mut server = Process::start("control", control.path(), "activated", endpoint);
    assert_eq!(
        server.marker("ENROLMENT_LISTENING ").await,
        endpoint.to_string()
    );
    let client = Process::start("join", &member_state, "", endpoint);
    assert_eq!(server.marker("ENROLMENT_BOUNDARY ").await, "activated");
    client.kill().await;
    server.kill().await;

    let mut server = Process::start("control", control.path(), "", endpoint);
    assert_eq!(
        server.marker("ENROLMENT_LISTENING ").await,
        endpoint.to_string()
    );
    let mut client = Process::start("join", &member_state, "certificate", endpoint);
    assert_eq!(client.marker("ENROLMENT_BOUNDARY ").await, "certificate");
    client.kill().await;
    Process::start("active", &member_state, "", endpoint)
        .finish()
        .await;
    server.kill().await;

    let store = SqliteStore::open(&db, canaveral_store::OpenOptions::default())
        .await
        .unwrap();
    let recorded = cluster(&store).await.unwrap();
    assert_eq!(recorded.nodes.len(), 2);
    let joined = recorded
        .nodes
        .iter()
        .find(|node| node.id != store.identity().node_id)
        .unwrap();
    assert_eq!(joined.cluster.state, NodeState::Active);
    assert_eq!(joined.cluster.incarnation, 1);
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn epochless_offer_counts_as_initial_epoch() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../core/api/fixtures/join-string-v1.json"
    ))
    .unwrap();
    let offer = Offer::decode(fixture["encoded"].as_str().unwrap()).unwrap();
    assert_eq!(offer.epoch, None);
    let directory = tempfile::tempdir().unwrap();
    let request = Request::Enrol {
        epoch: offer.epoch,
        installation_id: offer.installation_id,
        operation_id: Uuid::new_v4(),
        node_id: Uuid::new_v4(),
        previous_incarnation: None,
        name: "test".into(),
        inventory: canaverald::inventory(directory.path(), true).await.unwrap(),
        mesh_public_key: String::new(),
        token: offer.token,
        csr: String::new(),
        proof: String::new(),
    };
    let epoch = request_epoch(&request).unwrap();
    assert_eq!(epoch, EPOCH);
    assert!(refuse_old_epoch(1, epoch, &request).is_none());
    let reply = refuse_old_epoch(2, epoch, &request).unwrap();
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        include_str!("control/old-epoch-v1.json").trim_end()
    );
}

async fn reopen_at_epoch_two(store: Arc<SqliteStore>, path: &Path) -> SqliteStore {
    use canaveral_domain::persistence::{Record, RecordKey};

    let mut marker = store.marker();
    marker.epoch = 2;
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();

    // Install the same rows as a recovery seed, before activation is wired.
    {
        let mut db = rusqlite::Connection::open(path).unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("UPDATE identity SET epoch = 2", []).unwrap();
        tx.execute(
            "INSERT INTO records (key, data) VALUES (?1, ?2)",
            rusqlite::params![
                serde_json::to_vec(&RecordKey::InstallationEpoch).unwrap(),
                serde_json::to_vec(&Record::InstallationEpoch(marker.epoch)).unwrap()
            ],
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let store = SqliteStore::open(path, marker).await.unwrap();
    assert_eq!(store.marker().epoch, 2);
    store
}

async fn join_token(store: &SqliteStore, operator: Actor) -> (Uuid, String) {
    let id = Uuid::new_v4();
    let token = CredentialKind::Join.generate().unwrap();
    propose(
        store,
        None,
        operator,
        Mutation::CreateJoinToken {
            id,
            verifier: CredentialKind::Join.verifier(&token).unwrap(),
            ttl_seconds: None,
            name: None,
            roles: None,
        },
        Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(b"epoch admission fixture"),
        }),
    )
    .await
    .unwrap();
    (id, token)
}

fn signed_enrolment(
    store: &SqliteStore,
    inventory: NodeInventory,
    token: String,
    signing: &KeyPair,
    epoch: Option<u64>,
) -> Request {
    let node_id = Uuid::new_v4();
    let mut request = Request::Enrol {
        epoch,
        installation_id: store.identity().installation_id,
        operation_id: Uuid::new_v4(),
        node_id,
        previous_incarnation: None,
        name: "Epoch admission fixture".into(),
        inventory,
        mesh_public_key: STANDARD.encode([1; 32]),
        token,
        csr: STANDARD.encode(csr(signing, node_id).unwrap()),
        proof: String::new(),
    };
    request.sign(&[0; 32], signing).unwrap();
    request
}

#[tokio::test]
async fn stale_and_epochless_enrolment_leave_join_tokens_unused() {
    use canaveral_domain::{Collection, JoinTokenState, Object, Subject};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let (store, operator) = super::tests::fixture(directory.path(), &path).await;
    let ca = control_identity(&store, directory.path(), true, None)
        .await
        .unwrap()
        .unwrap();
    let inventory = canaverald::inventory(directory.path(), true).await.unwrap();
    let mut attempts = Vec::new();
    for epoch in [Some(1), None] {
        let (id, token) = join_token(&store, operator).await;
        attempts.push((
            id,
            signed_enrolment(&store, inventory.clone(), token, &key().unwrap(), epoch),
        ));
    }
    let store = reopen_at_epoch_two(store, &path).await;
    for (id, request) in attempts {
        let result = enrol(&store, &ca, None, [0; 32], request, 600, false).await;
        let view = store
            .read(Query {
                actor: operator,
                at: now(),
                kind: QueryKind::Get(Subject::Object(Object {
                    collection: Collection::JoinTokens,
                    id,
                })),
            })
            .await
            .unwrap()
            .unwrap();
        let View::Resource(Resource::JoinToken(token)) = view.value else {
            panic!("expected join token");
        };
        assert_eq!(token.state, JoinTokenState::Available);
        assert!(token.used_by.is_none());
        assert!(matches!(
            result,
            Err(Failure::Local("node certificate operation failed"))
        ));
    }
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn recovered_control_port_refuses_stale_and_epochless_requests() {
    use canaveral_supervisor::renewal::Message;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let (store, operator) = super::tests::fixture(directory.path(), &path).await;
    let ca = control_identity(&store, directory.path(), true, None)
        .await
        .unwrap()
        .unwrap();
    let inventory = canaverald::inventory(directory.path(), true).await.unwrap();
    let (_, token) = join_token(&store, operator).await;
    let signing = key().unwrap();
    let issued = enrol(
        &store,
        &ca,
        None,
        [0; 32],
        signed_enrolment(&store, inventory.clone(), token, &signing, None),
        600,
        false,
    )
    .await
    .unwrap();
    let store = Arc::new(reopen_at_epoch_two(store, &path).await);
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = socket.local_addr().unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(());
    let lane = Arc::new(renewal::Lane::new(OrdinaryRenewal::FixedEpoch));
    let transport = tokio::spawn({
        let store = store.clone();
        let path = directory.path().to_owned();
        let lane = lane.clone();
        async move {
            listen(
                Listener {
                    socket: Some(socket),
                    test_renewal_lane: Some(lane),
                    ..Listener::new(None)
                },
                store,
                &path,
                true,
                600,
                None,
                receiver,
            )
            .await;
        }
    });
    let send = async |request| {
        let mut stream = timeout(LIMIT, async {
            loop {
                match super::super::member::connect(
                    &[endpoint],
                    std::slice::from_ref(&ca.certificate),
                    Some((&signing, &issued)),
                )
                .await
                {
                    Ok(stream) => break stream,
                    Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
        })
        .await
        .expect("recovered control listener did not accept the member");
        write_frame(&mut stream, &request, REQUEST_LIMIT)
            .await
            .unwrap();
        timeout(LIMIT, read_frame::<Reply>(&mut stream, REPLY_LIMIT))
            .await
            .unwrap()
            .unwrap()
    };

    let heartbeat = super::renewal_tests::heartbeat_tls().await.heartbeat;
    assert_eq!(heartbeat.execution.placement.epoch, 1);
    let reply = send(Request::Heartbeat {
        envelope: STANDARD.encode(Message::Request(heartbeat).encode().unwrap()),
        attempt: None,
    })
    .await;
    assert!(
        matches!(
            reply,
            Reply::RenewalRefused {
                reason: renewal::Refused::OldEpoch,
                not_submitted: true,
                leader: None,
            }
        ),
        "{}",
        serde_json::to_value(&reply).unwrap()
    );
    {
        let receipt = lane.last_heartbeat_receipt.lock().unwrap();
        let receipt = receipt.as_ref().unwrap();
        assert_eq!(receipt["stage"], "epoch_admission");
        assert_eq!(receipt["cause"], "old_epoch");
    }
    for request in [
        Request::PromiseV1 {
            request: promise::Request::Roster,
        },
        Request::MeshV2 {
            request: mesh::Request {
                nonce: Uuid::new_v4(),
                public_key: [1; 32],
                endpoint,
                publish_new_key: false,
                previous_public: None,
                floor: None,
                applied: None,
            },
        },
        Request::PlacementV1 {
            request: placement::Request::Poll {
                nonce: Uuid::new_v4(),
                after: None,
            },
        },
        Request::Report {
            inventory,
            renew: false,
            confirmed: None,
        },
    ] {
        let reply = send(request).await;
        assert!(
            matches!(reply, Reply::OldEpochV1),
            "{}",
            serde_json::to_value(&reply).unwrap()
        );
    }
    let reply = send(Request::Heartbeat {
        envelope: "not a heartbeat".into(),
        attempt: None,
    })
    .await;
    assert!(
        matches!(
            reply,
            Reply::RenewalRefused {
                reason: renewal::Refused::InvalidRequest,
                ..
            }
        ),
        "{}",
        serde_json::to_value(&reply).unwrap()
    );

    stop.send(()).unwrap();
    transport.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

/// Each request kind is admitted at exactly the local epoch. An older claim
/// keeps the structured refusal, and zero or a newer claim gets the refusal
/// its handler gives an invalid request, in the initial and a later epoch.
#[tokio::test]
async fn control_admission_matches_the_local_epoch_exactly() {
    use canaveral_supervisor::renewal::Message;

    let mut heartbeat = super::renewal_tests::heartbeat_tls().await.heartbeat;
    let directory = tempfile::tempdir().unwrap();
    let inventory = canaverald::inventory(directory.path(), true).await.unwrap();
    let enrol = |epoch| Request::Enrol {
        epoch,
        installation_id: Uuid::nil(),
        operation_id: Uuid::nil(),
        node_id: Uuid::nil(),
        previous_incarnation: None,
        name: String::new(),
        inventory: inventory.clone(),
        mesh_public_key: String::new(),
        token: String::new(),
        csr: String::new(),
        proof: String::new(),
    };
    let report = Request::Report {
        inventory: inventory.clone(),
        renew: false,
        confirmed: None,
    };
    let mut beat = |epoch| {
        heartbeat.execution.placement.epoch = epoch;
        Request::Heartbeat {
            envelope: STANDARD.encode(Message::Request(heartbeat).encode().unwrap()),
            attempt: None,
        }
    };
    let old = || Some((Reply::OldEpochV1, "old_epoch"));
    let rejected = |cause| {
        Some((
            Reply::Rejected {
                code: ErrorCode::InvalidCredentials,
            },
            cause,
        ))
    };
    let refused = |reason, not_submitted, cause| {
        Some((
            Reply::RenewalRefused {
                reason,
                not_submitted,
                leader: None,
            },
            cause,
        ))
    };
    let invalid_beat = || refused(renewal::Refused::InvalidRequest, false, "invalid_request");
    let newer_beat = || refused(renewal::Refused::UnsupportedEpoch, true, "newer_epoch");
    let cases = [
        // An epochless offer and every unversioned request count as epoch 1.
        (EPOCH, enrol(None), None),
        (EPOCH, report.clone(), None),
        (EPOCH, enrol(Some(EPOCH)), None),
        (EPOCH, enrol(Some(0)), rejected("invalid_request")),
        (EPOCH, enrol(Some(2)), rejected("newer_epoch")),
        (EPOCH, enrol(Some(u64::MAX)), rejected("newer_epoch")),
        (EPOCH, beat(EPOCH), None),
        (EPOCH, beat(0), invalid_beat()),
        (EPOCH, beat(2), newer_beat()),
        (2, enrol(None), old()),
        (2, report, old()),
        (2, enrol(Some(EPOCH)), old()),
        (2, enrol(Some(2)), None),
        (2, enrol(Some(0)), rejected("invalid_request")),
        (2, enrol(Some(3)), rejected("newer_epoch")),
        (2, beat(2), None),
        (2, beat(0), invalid_beat()),
        (2, beat(3), newer_beat()),
        (
            2,
            beat(EPOCH),
            refused(renewal::Refused::OldEpoch, true, "old_epoch"),
        ),
    ];
    let json = |refusal: Option<(Reply, &str)>| {
        refusal.map(|(reply, cause)| (serde_json::to_value(reply).unwrap(), cause.to_owned()))
    };
    for (local, request, expected) in cases {
        let tag = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json(epoch_refusal(local, &request)),
            json(expected),
            "local epoch {local}: {tag}"
        );
    }
}

/// Over the control port of a store in the initial epoch, an enrolment that
/// names epoch zero or a newer epoch is refused before its handler runs and
/// leaves its join token unused. Epochless and current-epoch enrolments join.
#[tokio::test]
async fn control_port_enrols_only_at_the_local_epoch() {
    use canaveral_domain::{Collection, JoinTokenState, Object, Subject};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let (store, operator) = super::tests::fixture(directory.path(), &path).await;
    let ca = control_identity(&store, directory.path(), true, None)
        .await
        .unwrap()
        .unwrap();
    let inventory = canaverald::inventory(directory.path(), true).await.unwrap();
    let mut attempts = Vec::new();
    let epochs = [Some(0), Some(EPOCH + 1), Some(u64::MAX), None, Some(EPOCH)];
    for (mesh, epoch) in (1u8..).zip(epochs) {
        let (id, token) = join_token(&store, operator).await;
        let signing = key().unwrap();
        let mut request = signed_enrolment(&store, inventory.clone(), token, &signing, epoch);
        // Each node that joins needs a mesh key of its own.
        if let Request::Enrol {
            mesh_public_key, ..
        } = &mut request
        {
            *mesh_public_key = STANDARD.encode([mesh; 32]);
        }
        attempts.push((epoch, id, request, signing));
    }
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = socket.local_addr().unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(());
    let transport = tokio::spawn({
        let store = store.clone();
        let path = directory.path().to_owned();
        async move {
            listen(
                Listener {
                    socket: Some(socket),
                    ..Listener::new(None)
                },
                store,
                &path,
                true,
                600,
                None,
                receiver,
            )
            .await;
        }
    });

    for (epoch, id, mut request, signing) in attempts {
        let mut stream = timeout(LIMIT, async {
            loop {
                match super::super::member::connect(
                    &[endpoint],
                    std::slice::from_ref(&ca.certificate),
                    None,
                )
                .await
                {
                    Ok(stream) => break stream,
                    Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
        })
        .await
        .expect("control listener did not accept the joining node");
        let exporter = stream
            .get_ref()
            .1
            .export_keying_material([0; 32], EXPORTER, None)
            .unwrap();
        request.sign(&exporter, &signing).unwrap();
        write_frame(&mut stream, &request, REQUEST_LIMIT)
            .await
            .unwrap();
        let reply = timeout(LIMIT, read_frame::<Reply>(&mut stream, REPLY_LIMIT))
            .await
            .unwrap()
            .unwrap();
        let current = epoch.unwrap_or(EPOCH) == EPOCH;
        if current {
            assert!(
                matches!(
                    reply,
                    Reply::Accepted {
                        certificate: Some(_),
                        ..
                    }
                ),
                "epoch {epoch:?}: {}",
                serde_json::to_value(&reply).unwrap()
            );
        } else {
            assert!(
                matches!(
                    reply,
                    Reply::Rejected {
                        code: ErrorCode::InvalidCredentials
                    }
                ),
                "epoch {epoch:?}: {}",
                serde_json::to_value(&reply).unwrap()
            );
        }
        let view = store
            .read(Query {
                actor: operator,
                at: now(),
                kind: QueryKind::Get(Subject::Object(Object {
                    collection: Collection::JoinTokens,
                    id,
                })),
            })
            .await
            .unwrap()
            .unwrap();
        let View::Resource(Resource::JoinToken(token)) = view.value else {
            panic!("expected join token");
        };
        assert_eq!(
            token.state == JoinTokenState::Available,
            !current,
            "epoch {epoch:?}"
        );
        assert_eq!(token.used_by.is_none(), !current, "epoch {epoch:?}");
    }
    assert_eq!(cluster(&store).await.unwrap().nodes.len(), 3);

    stop.send(()).unwrap();
    transport.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}
