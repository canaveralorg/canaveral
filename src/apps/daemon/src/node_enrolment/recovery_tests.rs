use super::*;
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
    let control = tempfile::tempdir().unwrap();
    let member = tempfile::tempdir().unwrap();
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
async fn epochless_offer_is_admitted_only_before_recovery() {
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
    assert!(super::refuse_old_epoch(1, &request).is_none());
    let reply = super::refuse_old_epoch(2, &request).unwrap();
    assert!(matches!(reply, Reply::OldEpochV1));
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        include_str!("control/old-epoch-v1.json").trim_end()
    );
}

#[tokio::test]
async fn stale_epoch_host_heartbeat_is_refused_before_renewal() {
    use canaveral_supervisor::renewal::Message;

    let fixture = super::renewal_tests::heartbeat_tls().await;
    let mut heartbeat = fixture.heartbeat;
    let request = |heartbeat| Request::Heartbeat {
        envelope: STANDARD.encode(Message::Request(heartbeat).encode().unwrap()),
        attempt: None,
    };
    let stale = request(heartbeat);
    assert!(super::refuse_old_epoch(1, &stale).is_none());
    assert!(matches!(
        super::refuse_old_epoch(2, &stale),
        Some(Reply::RenewalRefused {
            reason: renewal::Refused::OldEpoch,
            not_submitted: true,
            ..
        })
    ));
    heartbeat.execution.placement.epoch = 2;
    assert!(super::refuse_old_epoch(2, &request(heartbeat)).is_none());
}
