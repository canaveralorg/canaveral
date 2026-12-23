//! The only module that reaches the API, and the only one that names the SDK's
//! client, calls, credentials and session file. Everything else asks this
//! module, and gets plain data and [`canaveral_sdk::Error`] back.

mod changes;
#[path = "../storage/api/databases.rs"]
mod databases;
#[path = "../compute/api/ephemeral.rs"]
mod ephemeral;
#[path = "../networking/api/ingress.rs"]
mod ingress;
pub mod live;
mod mutations;
#[path = "../cluster/api/nodes.rs"]
mod nodes;
#[path = "../compute/api/permanent.rs"]
mod permanent;
#[path = "../access/api/profiles.rs"]
mod profiles;
#[path = "../access/api/sign_in.rs"]
mod sign_in;

use std::{ffi::OsString, fmt, path::PathBuf, sync::Arc, time::Duration};

use canaveral_sdk::{
    stored::{read_ca_certificate, Profile, ProfileName, ProfileStore, SessionStore, StoreError},
    types::Id,
    ApiOrigin, CanaveralClient, ClientOptions, ConfigError, Credentials, Error, ErrorCode, Url,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};

pub use changes::{
    accept_invitation, add_member, change_access_role, change_member_role, create_key,
    create_organisation, create_project, delete_project, edit_me, grant_access,
    issue_first_owner_setup, issue_setup, remove_access, remove_member, rename_installation,
    rename_project, revoke_key,
};
pub use databases::{bind_database, create_database};
pub use ephemeral::{cancel_ephemeral, release_ephemeral, renew_ephemeral};
pub use ingress::{
    claim_hostname, publish, verify_hostname, withdraw_hostname, withdraw_publication,
};
pub use live::{Live, WithSpec};
pub use mutations::{MutationId, MutationState, Mutations};
pub use nodes::{
    create_join_token, edit_node, manage_control, remove_node, revoke_join_token, rotate_identity,
    set_node_defaults, Membership,
};
pub use permanent::{
    create_from_json, create_route, create_vm, delete, edit_from_json, edit_route, edit_vm, manage,
    spec_text, Kind, Place,
};

use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        session::{self as model, Attempt, ProfileRow, SignedOut},
    },
};

/// The address the command line tool uses when none is set.
const DEFAULT_API: &str = "http://127.0.0.1:8080";

/// How often an open Console looks for a sign-in or sign-out by another
/// program.
const POLL: Duration = Duration::from_secs(1);

/// The settings of the command line tool that choose the installation and the
/// session. Every one is optional.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// `CANAVERAL_CORE_API`: the installation's address.
    pub api: Option<OsString>,
    /// `CANAVERAL_CORE_CA_CERT`: the certificate authority to trust.
    pub ca_certificate: Option<PathBuf>,
    /// `CANAVERAL_CORE_SESSION_FILE`: a lone session file, without a profile.
    pub session_file: Option<PathBuf>,
    /// `CANAVERAL_CORE_PROFILE`: the profile to use, `default` if unset.
    pub profile: Option<OsString>,
    /// Where the profiles are kept. `None` is the folder that the command
    /// line tool shares; tests use a folder of their own.
    pub profiles_root: Option<PathBuf>,
}

/// Makes the client for an address, a certificate authority and credentials.
/// The application uses [`CanaveralClient::new`]; a test can hand out clients
/// of a fake API.
pub type Clients = Arc<dyn Fn(ClientOptions) -> Result<CanaveralClient, ConfigError> + Send + Sync>;

/// Where the installation is, and where the session is kept.
#[derive(Clone)]
pub struct Connection {
    source: Source,
    clients: Clients,
}

impl fmt::Debug for Connection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Connection").finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum Source {
    /// Settings, resolved when the session starts.
    Settings(Settings),
    Given {
        client: CanaveralClient,
        store: SessionStore,
        profile: Option<(ProfileStore, ProfileName)>,
    },
}

/// What opening a connection found.
struct Opening {
    /// The profiles in use, and the profile.
    profile: Option<(ProfileStore, ProfileName)>,
    /// The number of changes to the profiles when they were read. `None`
    /// when it could not be read.
    generation: Option<u64>,
    opened: Result<Opened, Wording>,
}

struct Opened {
    client: CanaveralClient,
    store: SessionStore,
    /// The installation's address, as it is shown.
    address: String,
    /// The certificate authority that the client trusts, when it was read
    /// from a file or a profile.
    ca_certificate: Option<Vec<u8>>,
}

impl Connection {
    /// The installation and session of the command line tool:
    /// `CANAVERAL_CORE_API`, `CANAVERAL_CORE_CA_CERT`,
    /// `CANAVERAL_CORE_SESSION_FILE` and `CANAVERAL_CORE_PROFILE`, with their
    /// defaults.
    pub fn from_environment() -> Self {
        Self::from_settings(Settings {
            api: std::env::var_os("CANAVERAL_CORE_API"),
            ca_certificate: std::env::var_os("CANAVERAL_CORE_CA_CERT").map(PathBuf::from),
            session_file: std::env::var_os("CANAVERAL_CORE_SESSION_FILE").map(PathBuf::from),
            profile: std::env::var_os("CANAVERAL_CORE_PROFILE"),
            profiles_root: None,
        })
    }

    pub fn from_settings(settings: Settings) -> Self {
        Self::with_source(Source::Settings(settings))
    }

    /// A client and a lone session file of your own, such as a fake API's in
    /// tests. There are no profile changes to poll.
    pub fn new(client: CanaveralClient, store: SessionStore) -> Self {
        Self::with_source(Source::Given {
            client,
            store,
            profile: None,
        })
    }

    /// A client of your own and the session of a profile, whose changes the
    /// Console follows.
    pub fn profile(client: CanaveralClient, profiles: ProfileStore, name: ProfileName) -> Self {
        Self::with_source(Source::Given {
            client,
            store: profiles.session(&name),
            profile: Some((profiles, name)),
        })
    }

    fn with_source(source: Source) -> Self {
        Self {
            source,
            clients: Arc::new(CanaveralClient::new),
        }
    }

    /// Makes the clients for the profiles that the person switches to, and
    /// for the settings, with `clients` instead of [`CanaveralClient::new`].
    pub fn with_clients(
        mut self,
        clients: impl Fn(ClientOptions) -> Result<CanaveralClient, ConfigError> + Send + Sync + 'static,
    ) -> Self {
        self.clients = Arc::new(clients);
        self
    }

    /// The saved profile `name`, with its own address, certificate authority
    /// and session. The settings no longer apply: the person chose.
    fn switch_to(&self, profiles: &ProfileStore, name: &ProfileName) -> Self {
        Self {
            source: Source::Settings(Settings {
                profile: Some(name.as_str().into()),
                profiles_root: Some(profiles.root().to_owned()),
                ..Settings::default()
            }),
            clients: self.clients.clone(),
        }
    }

    /// The address as it is shown, before it is checked.
    fn address(&self) -> String {
        match &self.source {
            Source::Settings(settings) => settings
                .api
                .as_ref()
                .map_or(DEFAULT_API.into(), |api| api.to_string_lossy().into_owned()),
            Source::Given { client, .. } => client.origin().to_string(),
        }
    }

    /// Builds the client and finds the session. This reads files, so it runs
    /// off the UI thread.
    fn open(self) -> Opening {
        let clients = self.clients;
        let settings = match self.source {
            Source::Given {
                client,
                store,
                profile,
            } => {
                let generation = generation(profile.as_ref());
                let address = client.origin().to_string();
                return Opening {
                    profile,
                    generation,
                    opened: Ok(Opened {
                        client,
                        store,
                        address,
                        ca_certificate: None,
                    }),
                };
            }
            Source::Settings(settings) => settings,
        };
        let failed = |wording| Opening {
            profile: None,
            generation: None,
            opened: Err(wording),
        };
        let Settings {
            api,
            ca_certificate,
            session_file,
            profile,
            profiles_root,
        } = settings;
        if session_file.is_some() && profile.is_some() {
            return failed(errors::SESSION_FILE_AND_PROFILE);
        }
        if let Some(path) = session_file {
            return Opening {
                profile: None,
                generation: None,
                opened: open_client(&clients, api, ca_certificate, None).map(
                    |(client, address, ca_certificate)| Opened {
                        client,
                        store: SessionStore::new(path),
                        address,
                        ca_certificate,
                    },
                ),
            };
        }
        let name = match profile {
            None => ProfileName::default_profile(),
            Some(name) => match name.to_str().map(ProfileName::new) {
                Some(Ok(name)) => name,
                _ => return failed(store_wording(StoreError::InvalidProfileName)),
            },
        };
        let profiles = match profiles_root {
            Some(root) => ProfileStore::new(root),
            None => match ProfileStore::shared() {
                Ok(profiles) => profiles,
                Err(error) => return failed(store_wording(error)),
            },
        };
        let profile = Some((profiles, name));
        // Read before the profile, so that a change after it is noticed.
        let generation = generation(profile.as_ref());
        let opened = (|| {
            let (profiles, name) = profile.as_ref().expect("a profile");
            let saved = profiles.get(name).map_err(store_wording)?;
            let (client, address, ca_certificate) =
                open_client(&clients, api, ca_certificate, saved)?;
            Ok(Opened {
                client,
                store: profiles.session(name),
                address,
                ca_certificate,
            })
        })();
        Opening {
            profile,
            generation,
            opened,
        }
    }
}

/// The client for the settings and the saved profile, if any, with the address
/// to show and the certificate authority it trusts. The settings come first,
/// then the profile, then the defaults.
fn open_client(
    clients: &Clients,
    api: Option<OsString>,
    ca_certificate: Option<PathBuf>,
    saved: Option<Profile>,
) -> Result<(CanaveralClient, String, Option<Vec<u8>>), Wording> {
    let address = match (api, &saved) {
        (Some(api), _) => api.to_string_lossy().into_owned(),
        (None, Some(saved)) => saved.origin.to_string(),
        (None, None) => DEFAULT_API.into(),
    };
    let url: Url = address
        .parse()
        .map_err(|_| errors::config(canaveral_sdk::ConfigError::InvalidOrigin))?;
    let origin = ApiOrigin::new(url).map_err(errors::config)?;
    let mut options = client_options(origin, Credentials::anonymous());
    if options.origin.is_https() {
        options.ca_certificate = Some(match (ca_certificate, saved) {
            (Some(path), _) => read_ca_certificate(&path).map_err(store_wording)?,
            (
                None,
                Some(Profile {
                    ca_certificate: Some(pem),
                    ..
                }),
            ) => pem,
            _ => {
                return Err(errors::config(
                    canaveral_sdk::ConfigError::CaCertificateRequired,
                ))
            }
        });
    }
    let trusted = options.ca_certificate.clone();
    let client = clients(options).map_err(errors::config)?;
    Ok((client, address, trusted))
}

/// The options of every client of the Console.
fn client_options(origin: ApiOrigin, credentials: Credentials) -> ClientOptions {
    let mut options = ClientOptions::new(origin, credentials);
    // The live read lifecycle schedules retries and displays failures.
    options.read_retries = 0;
    options
}

fn generation(profile: Option<&(ProfileStore, ProfileName)>) -> Option<u64> {
    profile.and_then(|(profiles, _)| profiles.generation().ok())
}

fn store_wording(error: StoreError) -> Wording {
    errors::store(error).expect("a problem with the file")
}

/// The session as a GPUI entity, which every screen observes.
pub struct Session {
    state: model::Session,
    address: String,
    connection: Connection,
    /// The profile in use; `None` for a lone session file.
    profile: Option<ProfileName>,
    /// The number of changes to the profiles at the latest reading.
    generation: Option<u64>,
    /// The authenticated client, retained during a recoverable connection loss.
    client: Option<CanaveralClient>,
    /// Separates reads across sign-ins and recovered connections.
    epoch: u64,
    /// Reads who is signed in again, or waits before the next check.
    refreshing: Option<Task<()>>,
    refresh: live::Refresh,
    /// The session's credentials, while signed in.
    credentials: Option<Credentials>,
    /// The client without credentials and the session file, once the address
    /// could be used: what signing in needs.
    signing: Option<Signing>,
    /// The profiles in use. `None` for a lone session file.
    profiles: Option<ProfileStore>,
    /// The saved profiles, at the latest reading.
    rows: Vec<ProfileRow>,
    /// What the person started on the Connection screen.
    attempt: Attempt,
    /// Sends it. Dropping the session ends it.
    working: Option<Task<()>>,
    /// The account that the person set up in this run, until they sign out or
    /// switch profiles.
    new_account: Option<Id>,
    connecting: Option<Task<()>>,
    /// Looks for changes by other programs while profiles are in use.
    /// Dropping the session ends it.
    poll: Option<Task<()>>,
}

struct SessionGlobal(Entity<Session>);

impl Global for SessionGlobal {}

/// Starts the runtime, the session and the store of changes.
pub fn init(connection: Connection, cx: &mut App) {
    bridge::init(cx);
    let session = cx.new(|cx| {
        let mut session = Session {
            state: model::Session::Connecting,
            address: connection.address(),
            connection,
            profile: None,
            generation: None,
            client: None,
            epoch: 0,
            refreshing: None,
            refresh: live::Refresh::default(),
            credentials: None,
            signing: None,
            profiles: None,
            rows: Vec::new(),
            attempt: Attempt::Idle,
            working: None,
            new_account: None,
            connecting: None,
            poll: None,
        };
        session.connect(cx);
        session
    });
    cx.set_global(SessionGlobal(session));
    mutations::init(cx);
}

impl Session {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<SessionGlobal>().0.clone()
    }

    pub fn state(&self) -> &model::Session {
        &self.state
    }

    /// The installation's address, as the person set it or the profile
    /// recorded it.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The name of the profile in use, once it is known. `None` for a lone
    /// session file.
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_ref().map(ProfileName::as_str)
    }

    /// What the person started on the Connection screen, and how it went.
    pub fn attempt(&self) -> &Attempt {
        &self.attempt
    }

    /// The saved profiles, by name. Empty for a lone session file.
    pub fn profiles(&self) -> &[ProfileRow] {
        &self.rows
    }

    /// Whether the Console uses profiles, which the person can then choose,
    /// add and remove.
    pub fn uses_profiles(&self) -> bool {
        self.profiles.is_some()
    }

    /// The ID of the account that the person set up in this run.
    pub fn new_account(&self) -> Option<String> {
        self.new_account.map(|id| id.to_string())
    }

    /// Reads the shared session and asks the API whose it is. The command line
    /// tool or the Console itself may have saved it.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.client = None;
        self.credentials = None;
        self.refreshing = None;
        self.refresh = live::Refresh::default();
        self.set(model::Session::Connecting, cx);
        let connection = self.connection.clone();
        let opened = bridge::run_blocking(cx, move || {
            let opening = connection.open();
            let current = opening.profile.as_ref().map(|(_, name)| name.clone());
            let rows = opening
                .profile
                .as_ref()
                .map(|(profiles, _)| profiles::rows(profiles, current.as_ref()));
            let loaded = opening.opened.map(|opened| {
                let credentials = opened.store.load(opened.client.origin());
                (opened, credentials)
            });
            (opening.profile, opening.generation, rows, loaded)
        });
        self.connecting = Some(cx.spawn(async move |this, cx| {
            let (profile, generation, rows, loaded) = opened.await;
            let loaded = this.update(cx, |this, cx| {
                this.generation = generation;
                this.signing = None;
                if let Some(rows) = rows {
                    this.rows = rows;
                }
                if let Some((profiles, name)) = profile {
                    this.profile = Some(name);
                    if this.poll.is_none() {
                        this.poll = Some(poll(profiles.clone(), cx));
                    }
                    this.profiles = Some(profiles);
                }
                let (opened, credentials) = match loaded {
                    Ok(loaded) => loaded,
                    Err(wording) => {
                        this.set(model::Session::SignedOut(SignedOut::Unusable(wording)), cx);
                        return None;
                    }
                };
                this.address = opened.address;
                let client = opened.client.clone();
                this.signing = Some(Signing {
                    client: opened.client,
                    store: opened.store,
                    ca_certificate: opened.ca_certificate,
                });
                match credentials {
                    Ok(credentials) => {
                        Some((client.with_credentials(credentials.clone()), credentials))
                    }
                    Err(error) => {
                        let state =
                            model::Session::SignedOut(match (error, errors::store(error)) {
                                (StoreError::WrongOrigin, _) => SignedOut::OtherInstallation,
                                (_, Some(wording)) => SignedOut::Unusable(wording),
                                (_, None) => SignedOut::NotSignedIn,
                            });
                        this.set(state, cx);
                        None
                    }
                }
            });
            let Ok(Some((client, credentials))) = loaded else {
                return;
            };
            let call = client.get_me();
            let answer = cx
                .update(|cx| bridge::run(cx, async move { call.await?.value() }))
                .await;
            let _ = this.update(cx, |this, cx| match answer {
                Ok(me) => {
                    this.client = Some(client);
                    this.epoch += 1;
                    this.credentials = Some(credentials);
                    this.set(model::Session::SignedIn(me.value), cx);
                    this.schedule_me(live::REFRESH_INTERVAL, cx);
                }
                Err(error) => this.failed(&error, cx),
            });
        }));
    }

    /// Records what a failed request says about the session. Only an expired
    /// session ends it: a screen shows its own failures.
    pub fn report(&mut self, error: &Error, cx: &mut Context<Self>) {
        if self.client.is_some() && expired(error) {
            self.failed(error, cx);
        }
    }

    /// The active session generation, available while the account is confirmed.
    pub fn epoch(&self) -> Option<u64> {
        self.state.me().map(|_| self.epoch)
    }

    /// Asks the API again who is signed in, including after a local change
    /// to the account or its memberships.
    pub fn refresh_me(&mut self, cx: &mut Context<Self>) {
        if self.refresh.can_reload() {
            self.read_me(cx);
        }
    }

    fn schedule_me(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.refreshing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| this.read_me(cx));
        }));
    }

    fn read_me(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let call = client.get_me();
        let epoch = self.epoch;
        let answer = bridge::run(
            cx,
            async move { Ok::<_, Error>(call.await?.value()?.value) },
        );
        self.refreshing = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.client.is_none() || this.epoch != epoch {
                    return;
                }
                let delay = this.refresh.next(&answer);
                match answer {
                    Ok(me) => {
                        let state = model::Session::SignedIn(me);
                        if this.state.me().is_none() {
                            this.epoch += 1;
                        }
                        if this.state != state {
                            this.set(state, cx);
                        }
                    }
                    Err(error) if delay.is_some() => {
                        let state = model::Session::ConnectionLost(errors::describe(&error));
                        if this.state != state {
                            this.set(state, cx);
                        }
                    }
                    Err(error) => this.failed(&error, cx),
                }
                if let Some(delay) = delay {
                    this.schedule_me(delay, cx);
                }
            });
        }));
    }

    fn failed(&mut self, error: &Error, cx: &mut Context<Self>) {
        self.client = None;
        self.credentials = None;
        self.refreshing = None;
        let state = if expired(error) {
            model::Session::Expired
        } else {
            model::Session::ConnectionLost(errors::describe(error))
        };
        self.set(state, cx);
    }

    fn set(&mut self, state: model::Session, cx: &mut Context<Self>) {
        if state != model::Session::Connecting {
            self.connecting = None;
        }
        self.state = state;
        cx.notify();
    }
}

/// What signing in needs: a client without credentials, the session file to
/// save to, and the certificate authority that the client trusts.
#[derive(Clone)]
struct Signing {
    client: CanaveralClient,
    store: SessionStore,
    ca_certificate: Option<Vec<u8>>,
}

/// Reads the number of changes to the profiles once a second, and connects
/// again when another program has changed them, such as `canaveral login` or
/// `canaveral logout` in a terminal.
fn poll(profiles: ProfileStore, cx: &mut Context<Session>) -> Task<()> {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(POLL).await;
        let profiles = profiles.clone();
        let read = cx.update(|cx| bridge::run_blocking(cx, move || profiles.generation().ok()));
        let generation = read.await;
        let changed = this.update(cx, |this, cx| {
            if this.generation != generation && this.state != model::Session::Connecting {
                this.connect(cx);
            }
        });
        if changed.is_err() {
            return;
        }
    })
}

/// The session is no longer valid.
fn expired(error: &Error) -> bool {
    matches!(
        error.code(),
        Some(ErrorCode::Unauthenticated | ErrorCode::InvalidCredentials)
    ) || error.status() == Some(401)
}
