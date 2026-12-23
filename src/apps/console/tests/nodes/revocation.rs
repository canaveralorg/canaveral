use std::{
    fs::{self, File},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use canaveral_console::{
    api::{self, Session},
    model::{live::LiveState, session},
    screens::nodes::NodesScreen,
};
use canaveral_sdk::{
    stored::SessionStore, ApiOrigin, CanaveralClient, ClientOptions, ErrorCode, ListOptions,
};
use gpui_kit::{AppContext as _, TestAppContext};
use serde_json::Value;

const NODE_NAME: &str = "Session test node";

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Daemon {
    fn start(work: &Path) -> (Self, SocketAddr) {
        let binary = PathBuf::from(
            std::env::var_os("CANAVERAL_CONSOLE_TEST_DAEMON")
                .expect("daemon-integration requires CANAVERAL_CONSOLE_TEST_DAEMON"),
        );
        assert!(
            binary.is_absolute() && binary.is_file(),
            "expected an absolute path to the built canaverald"
        );
        fs::write(work.join("config.json"), "{}").unwrap();
        let log = work.join("daemon.log");
        let mut daemon = Self(
            Command::new(binary)
                .current_dir(work)
                .env_clear()
                // User-mode paths are computed before the explicit paths are applied.
                .env(
                    "HOME",
                    std::env::var_os("HOME").expect("the daemon requires HOME"),
                )
                .args([
                    "--output",
                    "json",
                    "serve",
                    "--bind",
                    "127.0.0.1:0",
                    "--config",
                    "config.json",
                    "--state-dir",
                    "state",
                    "--runtime-dir",
                    "run",
                    "--control",
                    "true",
                    "--host",
                    "false",
                    "--node-name",
                    NODE_NAME,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(File::create(&log).unwrap())
                .spawn()
                .expect("start the test daemon"),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = daemon.0.try_wait().unwrap() {
                panic!("test daemon exited before reporting its listener ({status})");
            }
            for record in fs::read_to_string(&log)
                .unwrap()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            {
                let fields = &record["fields"];
                if fields["message"] == "control role listening" {
                    let address: SocketAddr = fields["address"].as_str().unwrap().parse().unwrap();
                    assert!(address.ip().is_loopback());
                    return (daemon, address);
                }
            }
            assert!(
                Instant::now() < deadline,
                "test daemon did not report its listener"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[gpui_kit::test]
async fn a_real_session_revocation_clears_the_nodes_screen(cx: &mut TestAppContext) {
    let work = tempfile::tempdir().unwrap();
    let (daemon, address) = Daemon::start(work.path());
    let api_url = format!("http://{address}");
    let session_file = work.path().join("session.json");
    let connection = api::Connection::from_settings(api::Settings {
        api: Some(api_url.clone().into()),
        session_file: Some(session_file.clone()),
        ..api::Settings::default()
    });
    cx.executor().allow_parking();
    cx.update(|cx| api::init(connection, cx));
    super::common::settle(cx);
    let token = fs::read_to_string(work.path().join("state/operator-setup.token")).unwrap();
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| {
            session.set_up(
                token,
                "Fixture operator".into(),
                "Local Console integration fixture password".into(),
                cx,
            );
        });
    });
    super::common::settle(cx);
    let state = super::common::state(cx);
    assert!(
        state.me().is_some_and(|me| me.account.operator),
        "{state:?}"
    );

    let screen = cx.update(|cx| cx.new(|cx| NodesScreen::new(Rc::new(|_, _, _| {}), cx)));
    super::common::settle(cx);
    let nodes = cx.update(|cx| {
        screen
            .read(cx)
            .nodes()
            .expect("signed-in operator's loader")
            .clone()
    });
    let origin = ApiOrigin::new(api_url.parse().unwrap()).unwrap();
    let credentials = SessionStore::new(session_file)
        .load(&origin)
        .expect("load the fixture session");
    let server = CanaveralClient::new(ClientOptions::new(origin, credentials)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let server_nodes = runtime.block_on(async {
        server
            .list_nodes(ListOptions::default())
            .await
            .expect("read the daemon's node list")
            .value()
            .unwrap()
            .value
            .items
    });
    assert_eq!(server_nodes.len(), 1);
    assert_eq!(server_nodes[0].name, NODE_NAME);
    cx.update(|cx| assert_eq!(nodes.read(cx).state(), &LiveState::Loaded(server_nodes)));

    // Revoke through a separate SDK client, leaving the Console's session file alone.
    runtime.block_on(async {
        server
            .sign_out()
            .await
            .expect("revoke the fixture session at the daemon");
        let refusal = server
            .list_nodes(ListOptions::default())
            .await
            .expect_err("the revoked session must lose access");
        assert_eq!(refusal.code(), Some(&ErrorCode::Unauthenticated));
    });
    assert!(matches!(
        super::common::state(cx),
        session::Session::SignedIn(_)
    ));
    cx.executor().advance_clock(Duration::from_secs(15));
    super::common::settle(cx);
    assert_eq!(super::common::state(cx), session::Session::Expired);
    cx.update(|cx| {
        assert_eq!(nodes.read(cx).state(), &LiveState::SignedOut);
        assert!(screen.read(cx).nodes().is_none_or(|current| current
            .read(cx)
            .state()
            .loaded()
            .is_none()));
    });

    drop(daemon);
    let connection = TcpStream::connect_timeout(&address, Duration::from_secs(1));
    assert_eq!(
        connection.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    work.close()
        .expect("remove the daemon's temporary state and session");
}
