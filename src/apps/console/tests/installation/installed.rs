//! From the repository root, build `cargo build --locked -p canaverald --bin canaverald`.
//! In the Console workspace, set `CANAVERAL_CONSOLE_TEST_DAEMON` to that binary's
//! absolute path and run `cargo test --locked --features daemon-integration --test installation`.

use std::{
    fs::{self, File},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use canaveral_console::{
    api,
    model::{live::LiveState, session::Session},
    screens::installation::InstallationScreen,
};
use canaveral_sdk::{
    stored::SessionStore,
    types::{
        Account, Installation, NamePatch, SessionCreated, SessionPut, SessionPutDelivery,
        SetupRedeem, SetupRedeemNewAccount,
    },
    ApiOrigin, CanaveralClient, ClientOptions, Credentials, Uuid,
};
use gpui_kit::{AppContext as _, Entity, TestAppContext};
use serde_json::Value;

const INSTALLATION_NAME: &str = "Console integration fixture";

/// Reap the daemon before its working directory is removed, even on failure.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Daemon {
    fn start(work: &Path, bind: SocketAddr) -> (Self, SocketAddr) {
        assert!(bind.ip().is_loopback());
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
                // The daemon computes user-mode defaults before applying the explicit paths.
                .env(
                    "HOME",
                    std::env::var_os("HOME").expect("the daemon requires HOME"),
                )
                .args([
                    "--output",
                    "json",
                    "serve",
                    "--bind",
                    &bind.to_string(),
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
                    "--installation-name",
                    INSTALLATION_NAME,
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

async fn seed_operator(
    client: &CanaveralClient,
    work: &Path,
    store: &SessionStore,
) -> Installation {
    let token = fs::read_to_string(work.join("state/operator-setup.token")).unwrap();
    let password = "Local Console integration fixture password";
    let account: Account = client
        .redeem_setup(SetupRedeem::SetupRedeemNewAccount(SetupRedeemNewAccount {
            token,
            password: password.into(),
            display_name: "Fixture operator".into(),
        }))
        .await
        .expect("redeem the test daemon's operator setup credential")
        .decode()
        .unwrap();
    let signed_in = client
        .sign_in(
            Uuid::new_v4(),
            SessionPut {
                account_id: account.id,
                password: password.into(),
                delivery: SessionPutDelivery::Bearer,
            },
        )
        .await
        .expect("sign in the fixture operator")
        .decode()
        .unwrap();
    let SessionCreated::BearerSession(session) = signed_in else {
        panic!("expected a bearer session for the fixture operator");
    };
    store.save(client.origin(), &session.token).unwrap();
    read_installation(&client.with_credentials(Credentials::bearer(session.token).unwrap())).await
}

async fn read_installation(client: &CanaveralClient) -> Installation {
    client
        .get_installation()
        .await
        .expect("read installation directly from the test daemon")
        .decode()
        .unwrap()
}

fn installation_state(
    screen: &Entity<InstallationScreen>,
    cx: &mut TestAppContext,
) -> LiveState<Installation> {
    cx.update(|cx| {
        screen
            .read(cx)
            .installation()
            .expect("Installation screen loader")
            .read(cx)
            .state()
            .clone()
    })
}

fn assert_listener_closed(address: SocketAddr) {
    let connection = TcpStream::connect_timeout(&address, Duration::from_secs(1));
    assert_eq!(
        connection.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
}

#[gpui_kit::test]
async fn loads_installation_and_recovers_after_daemon_restart(cx: &mut TestAppContext) {
    let work = tempfile::tempdir().unwrap();
    let (daemon, address) = Daemon::start(work.path(), ([127, 0, 0, 1], 0).into());
    let api_url = format!("http://{address}");
    let origin = ApiOrigin::new(api_url.parse().unwrap()).unwrap();
    let client =
        CanaveralClient::new(ClientOptions::new(origin.clone(), Credentials::anonymous())).unwrap();
    let session_file = work.path().join("session.json");
    let store = SessionStore::new(session_file.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let expected = runtime.block_on(seed_operator(&client, work.path(), &store));
    assert_eq!(expected.name, INSTALLATION_NAME);

    let connection = api::Connection::from_settings(api::Settings {
        api: Some(api_url.into()),
        session_file: Some(session_file),
        ..api::Settings::default()
    });
    cx.executor().allow_parking();
    cx.update(|cx| api::init(connection, cx));
    super::common::settle(cx);
    let session = super::common::state(cx);
    assert!(
        session.me().is_some_and(|me| me.account.operator),
        "{session:?}"
    );
    let screen = cx.update(|cx| cx.new(InstallationScreen::new));
    super::common::settle(cx);
    assert_eq!(
        installation_state(&screen, cx),
        LiveState::Loaded(expected.clone())
    );

    drop(daemon);
    assert_listener_closed(address);

    // Let the production refresh discover the outage without a real-time sleep.
    let refresh_interval = Duration::from_secs(15);
    cx.executor().advance_clock(refresh_interval);
    super::common::settle(cx);
    let session = super::common::state(cx);
    assert!(matches!(session, Session::ConnectionLost(_)), "{session:?}");
    assert_eq!(installation_state(&screen, cx), LiveState::SignedOut);

    let (daemon, restarted_address) = Daemon::start(work.path(), address);
    assert_eq!(restarted_address, address);
    let credentials = store
        .load(&origin)
        .expect("reuse the saved operator session");
    let server = CanaveralClient::new(ClientOptions::new(origin, credentials)).unwrap();
    let updated = runtime.block_on(async {
        assert_eq!(read_installation(&server).await, expected);
        // Make recovery distinguishable from republishing the last answer.
        server
            .edit_installation(
                expected.version,
                NamePatch {
                    name: "Recovered installation".into(),
                },
            )
            .await
            .expect("write a new revision to the restarted test daemon");
        read_installation(&server).await
    });
    assert_eq!(updated.id, expected.id);
    assert!(updated.version > expected.version);

    cx.executor().advance_clock(refresh_interval);
    super::common::settle(cx);
    let session = super::common::state(cx);
    assert!(matches!(session, Session::SignedIn(_)), "{session:?}");
    assert_eq!(installation_state(&screen, cx), LiveState::Loaded(updated));

    drop(daemon);
    assert_listener_closed(address);
    work.close()
        .expect("remove the daemon's temporary state and session");
}
