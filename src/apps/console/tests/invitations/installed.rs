use std::{
    fs,
    io::{self, BufRead, BufReader},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

use canaveral_console::{api, model::route::Route};
use canaveral_sdk::{
    generate_credential,
    stored::SessionStore,
    types::{
        Account, Id, OrganisationMember, OrganisationMemberPut, OrganisationPut, OrganisationRole,
        SessionCreated, SessionPut, SessionPutDelivery, SetupGrant, SetupRedeem,
        SetupRedeemNewAccount,
    },
    ApiOrigin, CanaveralClient, ClientOptions, CredentialKind, Credentials, Secret, Uuid,
};
use gpui_kit::TestAppContext;
use serde_json::Value;

const PASSWORD: &str = "Local Console integration fixture password";

struct Daemon {
    child: Child,
    output: Option<JoinHandle<()>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(output) = self.output.take() {
            let _ = output.join();
        }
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
        let child = Command::new(binary)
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
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the test daemon");
        let mut daemon = Self {
            child,
            output: None,
        };
        let mut output = BufReader::new(daemon.child.stderr.take().unwrap());
        let (ready, listener) = mpsc::channel();
        daemon.output = Some(thread::spawn(move || {
            for line in (&mut output).lines().map_while(Result::ok) {
                let Ok(record) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let fields = &record["fields"];
                if fields["message"] == "control role listening" {
                    let address: SocketAddr = fields["address"].as_str().unwrap().parse().unwrap();
                    let _ = ready.send(address);
                    break;
                }
            }
            // Only the listener address escapes this pipe.
            let _ = io::copy(&mut output, &mut io::sink());
        }));
        let address = listener
            .recv_timeout(Duration::from_secs(30))
            .expect("test daemon did not report its listener");
        assert!(address.ip().is_loopback());
        (daemon, address)
    }
}

async fn set_up_account(client: &CanaveralClient, setup: &str, name: &str) -> (Id, Secret) {
    let account: Account = client
        .redeem_setup(SetupRedeem::SetupRedeemNewAccount(SetupRedeemNewAccount {
            token: setup.to_owned(),
            password: PASSWORD.into(),
            display_name: name.into(),
        }))
        .await
        .unwrap_or_else(|_| panic!("set up the fixture account"))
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
        .unwrap_or_else(|_| panic!("sign in the fixture account"))
        .decode()
        .unwrap();
    let SessionCreated::BearerSession(session) = response else {
        panic!("expected a bearer session for the fixture account");
    };
    (account.id, Secret::new(session.token))
}

async fn create_organisation(operator: &CanaveralClient, owner: Id, name: &str) -> Id {
    let id = Uuid::new_v4();
    operator
        .create_organisation(
            id,
            OrganisationPut {
                first_owner_id: owner,
                name: name.into(),
                setup: None,
            },
        )
        .await
        .expect("create the fixture organisation");
    id
}

async fn invite_member(operator: &CanaveralClient, organisation: Id) -> (Id, Secret) {
    let invitation = generate_credential(CredentialKind::Setup).unwrap();
    let member_id = Uuid::new_v4();
    let member: OrganisationMember = operator
        .create_organisation_member(
            organisation,
            member_id,
            OrganisationMemberPut {
                role: OrganisationRole::Member,
                setup: SetupGrant {
                    id: Uuid::new_v4(),
                    token: invitation.expose().to_owned(),
                    ttl_seconds: None,
                },
            },
        )
        .await
        .unwrap_or_else(|_| panic!("issue the fixture invitation"))
        .decode()
        .unwrap();
    assert_eq!(member.account_id, None);
    (member_id, invitation)
}

#[gpui_kit::test]
async fn accepting_a_real_invitation_updates_account_membership(cx: &mut TestAppContext) {
    let work = tempfile::tempdir().unwrap();
    let (daemon, address) = Daemon::start(work.path());
    let origin = ApiOrigin::new(format!("http://{address}").parse().unwrap()).unwrap();
    let anonymous =
        CanaveralClient::new(ClientOptions::new(origin.clone(), Credentials::anonymous())).unwrap();
    let session_file = work.path().join("session.json");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (operator, invitee, organisation) = runtime.block_on(async {
        let bootstrap = Secret::new(
            fs::read_to_string(work.path().join("state/operator-setup.token")).unwrap(),
        );
        let (owner, token) =
            set_up_account(&anonymous, bootstrap.expose(), "Fixture operator").await;
        let operator =
            anonymous.with_credentials(Credentials::bearer(token.expose().to_owned()).unwrap());

        let existing = create_organisation(&operator, owner, "Existing organisation").await;
        let (_, setup) = invite_member(&operator, existing).await;
        let (invitee, token) = set_up_account(&anonymous, setup.expose(), "Fixture invitee").await;
        SessionStore::new(session_file.clone())
            .save(&origin, token.expose())
            .unwrap();

        let organisation = create_organisation(&operator, owner, "Target organisation").await;
        (operator, invitee, organisation)
    });

    let connection = api::Connection::from_settings(api::Settings {
        api: Some(origin.to_string().into()),
        session_file: Some(session_file),
        ..api::Settings::default()
    });
    let (window, shell) = super::common::open(cx, connection).await;
    super::common::settle(cx);
    super::common::visit(cx, window, &shell, Route::Account);
    let before = super::common::state(cx);
    let account = before.me().expect("signed-in fixture invitee");
    assert_eq!(account.account.id, invitee);
    assert_eq!(account.memberships.len(), 1);
    assert_ne!(account.memberships[0].organisation_id, organisation);
    assert!(super::common::spoken(cx, window).contains("Existing organisation, Member"));

    let (member_id, invitation) = runtime.block_on(invite_member(&operator, organisation));
    super::open_invitation_dialog(cx, window, &shell, invitation.expose());
    drop(invitation);
    super::common::click(cx, window, "submit");
    assert!(
        !super::common::dialog_open(cx, window),
        "the invitation dialog should close"
    );
    assert!(super::common::spoken(cx, window).contains("Target organisation, Member"));

    let member = runtime.block_on(async {
        operator
            .get_organisation_member(organisation, member_id)
            .await
            .expect("read the resulting membership from the daemon")
            .value()
            .unwrap()
            .value
    });
    assert_eq!(member.account_id, Some(invitee));
    assert_eq!(member.organisation_id, organisation);
    assert_eq!(member.role, OrganisationRole::Member);
    let updated = super::common::state(cx);
    let account = updated.me().expect("the invitee stays signed in");
    assert_eq!(account.account.id, invitee);
    assert!(account.memberships.contains(&member));

    drop(daemon);
    let connection = TcpStream::connect_timeout(&address, Duration::from_secs(1));
    assert_eq!(
        connection.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    work.close()
        .expect("remove the daemon's temporary state and session");
}
