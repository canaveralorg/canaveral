use std::{
    fs::{self, File},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use canaveral_console::{
    api::{self, Session},
    model::{live::LiveState, session},
};
use canaveral_sdk::{
    stored::{Profile, ProfileName, ProfileStore, StoreError},
    types::{
        Account, OrganisationListItem, OrganisationPut, SessionCreated, SessionPut,
        SessionPutDelivery, SetupRedeem, SetupRedeemNewAccount,
    },
    ApiOrigin, CanaveralClient, ClientOptions, Credentials, ErrorCode, ListOptions, Uuid,
};
use gpui_kit::TestAppContext;
use serde_json::Value;

const PASSWORD: &str = "Local Console integration fixture password";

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
        fs::create_dir(work).unwrap();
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
                    "--output=json",
                    "serve",
                    "--bind=127.0.0.1:0",
                    "--config=config.json",
                    "--state-dir=state",
                    "--runtime-dir=run",
                    "--control=true",
                    "--host=false",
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

struct Installation {
    profile: Profile,
    session_token: String,
    organisations: Vec<OrganisationListItem>,
}

async fn seed(work: &Path, address: SocketAddr, name: ProfileName, label: &str) -> Installation {
    let origin = ApiOrigin::new(format!("http://{address}").parse().unwrap()).unwrap();
    let client =
        CanaveralClient::new(ClientOptions::new(origin.clone(), Credentials::anonymous())).unwrap();
    let setup_token = fs::read_to_string(work.join("state/operator-setup.token")).unwrap();
    let account: Account = client
        .redeem_setup(SetupRedeem::SetupRedeemNewAccount(SetupRedeemNewAccount {
            token: setup_token,
            password: PASSWORD.into(),
            display_name: format!("{label} operator"),
        }))
        .await
        .expect("set up the fixture operator")
        .decode()
        .unwrap();
    let response: SessionCreated = client
        .sign_in(
            Uuid::new_v4(),
            SessionPut {
                account_id: account.id,
                password: PASSWORD.into(),
                delivery: SessionPutDelivery::Bearer,
            },
        )
        .await
        .expect("sign in the fixture operator")
        .decode()
        .unwrap();
    let SessionCreated::BearerSession(session) = response else {
        panic!("expected a bearer session for the fixture operator");
    };
    let client = client.with_credentials(Credentials::bearer(session.token.clone()).unwrap());
    client
        .create_organisation(
            Uuid::new_v4(),
            OrganisationPut {
                first_owner_id: account.id,
                name: format!("{label} organisation"),
                setup: None,
            },
        )
        .await
        .expect("create the fixture organisation");
    let organisations = client
        .list_organisations(ListOptions::default())
        .await
        .expect("read the daemon's organisation list")
        .value()
        .unwrap()
        .value
        .items;
    assert_eq!(organisations.len(), 1);
    Installation {
        profile: Profile {
            name,
            origin,
            account: Some(account.id),
            ca_certificate: None,
        },
        session_token: session.token,
        organisations,
    }
}

#[gpui_kit::test]
async fn switches_real_installations_and_signs_out(cx: &mut TestAppContext) {
    let work = tempfile::tempdir().unwrap();
    let first_work = work.path().join("first");
    let second_work = work.path().join("second");
    let (first_daemon, first_address) = Daemon::start(&first_work);
    let (second_daemon, second_address) = Daemon::start(&second_work);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let first = runtime.block_on(seed(
        &first_work,
        first_address,
        ProfileName::default_profile(),
        "First",
    ));
    let second = runtime.block_on(seed(
        &second_work,
        second_address,
        ProfileName::new("other").unwrap(),
        "Second",
    ));
    assert_ne!(first.profile.account, second.profile.account);
    assert_ne!(first.organisations, second.organisations);

    let profiles_root = work.path().join("profiles");
    let profiles = ProfileStore::new(profiles_root.clone());
    profiles.save(&first.profile).unwrap();
    profiles.save(&second.profile).unwrap();
    let second_store = profiles.session(&second.profile.name);
    second_store
        .save(&second.profile.origin, &second.session_token)
        .unwrap();
    let connection = api::Connection::from_settings(api::Settings {
        profiles_root: Some(profiles_root),
        ..api::Settings::default()
    });
    cx.executor().allow_parking();
    cx.update(|cx| api::init(connection, cx));
    super::common::settle(cx);
    let signed_out = session::Session::SignedOut(session::SignedOut::NotSignedIn);
    assert_eq!(super::common::state(cx), signed_out);

    let organisations = cx.update(api::live::organisations);
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| {
            session.sign_in(first.profile.account.unwrap(), PASSWORD.into(), cx);
        });
    });
    super::common::settle(cx);
    let account = super::common::state(cx);
    assert_eq!(account.me().map(|me| me.account.id), first.profile.account);
    cx.update(|cx| {
        assert_eq!(
            organisations.read(cx).state(),
            &LiveState::Loaded(first.organisations)
        )
    });

    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| {
            session.choose_profile(second.profile.name.as_str(), cx);
        });
    });
    assert_eq!(super::common::state(cx), session::Session::Connecting);
    cx.update(|cx| assert_eq!(organisations.read(cx).state(), &LiveState::SignedOut));
    super::common::settle(cx);
    let account = super::common::state(cx);
    assert_eq!(account.me().map(|me| me.account.id), second.profile.account);
    assert_eq!(
        super::current(cx).as_deref(),
        Some(second.profile.name.as_str())
    );
    cx.update(|cx| {
        assert_eq!(
            organisations.read(cx).state(),
            &LiveState::Loaded(second.organisations)
        )
    });

    cx.update(|cx| Session::global(cx).update(cx, Session::sign_out));
    super::common::settle(cx);
    assert_eq!(super::common::state(cx), signed_out);
    cx.update(|cx| assert_eq!(organisations.read(cx).state(), &LiveState::SignedOut));
    assert!(matches!(
        second_store.load(&second.profile.origin),
        Err(StoreError::NotSignedIn)
    ));
    let first_credentials = profiles
        .session(&first.profile.name)
        .load(&first.profile.origin)
        .expect("the first profile retains its own session");
    runtime.block_on(async {
        let second_client = CanaveralClient::new(ClientOptions::new(
            second.profile.origin,
            Credentials::bearer(second.session_token).unwrap(),
        ))
        .unwrap();
        let refusal = second_client
            .get_me()
            .await
            .expect_err("the second daemon must deny the signed-out session");
        assert_eq!(refusal.code(), Some(&ErrorCode::Unauthenticated));

        let first_client =
            CanaveralClient::new(ClientOptions::new(first.profile.origin, first_credentials))
                .unwrap();
        first_client
            .get_me()
            .await
            .expect("the first installation session stays valid");
    });

    drop((first_daemon, second_daemon));
    for address in [first_address, second_address] {
        let connection = TcpStream::connect_timeout(&address, Duration::from_secs(1));
        assert_eq!(
            connection.unwrap_err().kind(),
            std::io::ErrorKind::ConnectionRefused
        );
    }
    work.close()
        .expect("remove the two temporary installations and their profiles");
}
