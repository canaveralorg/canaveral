//! The only module that reaches the API, and the only one that names the SDK's
//! client, calls, credentials and session file. Everything else asks this
//! module, and gets plain data and [`canaveral_sdk::Error`] back.

mod mutations;

use std::{collections::HashMap, ffi::OsString, path::PathBuf, time::Duration};

use canaveral_sdk::{
    collect_pages,
    stored::{read_ca_certificate, Profile, ProfileName, ProfileStore, SessionStore, StoreError},
    ApiOrigin, CanaveralClient, ClientOptions, Credentials, Error, ErrorCode, ListOptions, Url,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};

pub use mutations::{MutationId, MutationState, Mutations};

use crate::{
    bridge,
    model::{
        account::{organisation_names, Me},
        errors::{self, Wording},
        session::{self as model, SignedOut},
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

/// Where the installation is, and where the session is kept.
#[derive(Clone)]
pub struct Connection(Source);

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
        Self(Source::Settings(settings))
    }

    /// A client and a lone session file of your own, such as a fake API's in
    /// tests. Nothing is polled.
    pub fn new(client: CanaveralClient, store: SessionStore) -> Self {
        Self(Source::Given {
            client,
            store,
            profile: None,
        })
    }

    /// A client of your own and the session of a profile, whose changes the
    /// Console follows.
    pub fn profile(client: CanaveralClient, profiles: ProfileStore, name: ProfileName) -> Self {
        Self(Source::Given {
            client,
            store: profiles.session(&name),
            profile: Some((profiles, name)),
        })
    }

    /// The address as it is shown, before it is checked.
    fn address(&self) -> String {
        match &self.0 {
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
        let settings = match self.0 {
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
                opened: open_client(api, ca_certificate, None).map(|(client, address)| Opened {
                    client,
                    store: SessionStore::new(path),
                    address,
                }),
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
            let (client, address) = open_client(api, ca_certificate, saved)?;
            Ok(Opened {
                client,
                store: profiles.session(name),
                address,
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
/// to show. The settings come first, then the profile, then the defaults.
fn open_client(
    api: Option<OsString>,
    ca_certificate: Option<PathBuf>,
    saved: Option<Profile>,
) -> Result<(CanaveralClient, String), Wording> {
    let address = match (api, &saved) {
        (Some(api), _) => api.to_string_lossy().into_owned(),
        (None, Some(saved)) => saved.origin.to_string(),
        (None, None) => DEFAULT_API.into(),
    };
    let url: Url = address
        .parse()
        .map_err(|_| errors::config(canaveral_sdk::ConfigError::InvalidOrigin))?;
    let origin = ApiOrigin::new(url).map_err(errors::config)?;
    let mut options = ClientOptions::new(origin, Credentials::anonymous());
    // The Console waits for a person, who decides whether to try again.
    options.read_retries = 0;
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
    let client = CanaveralClient::new(options).map_err(errors::config)?;
    Ok((client, address))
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
    /// The client with the session's credentials, while signed in.
    client: Option<CanaveralClient>,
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

    /// Reads the session that the command line tool saved and asks the API
    /// whose it is. Nothing is written: signing in is the tool's job for now.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.client = None;
        self.set(model::Session::Connecting, cx);
        let connection = self.connection.clone();
        let opened = bridge::run_blocking(cx, move || {
            let opening = connection.open();
            let loaded = opening.opened.map(|opened| {
                let credentials = opened.store.load(opened.client.origin());
                (opened.client, opened.address, credentials)
            });
            (opening.profile, opening.generation, loaded)
        });
        self.connecting = Some(cx.spawn(async move |this, cx| {
            let (profile, generation, loaded) = opened.await;
            let loaded = this.update(cx, |this, cx| {
                this.generation = generation;
                if let Some((profiles, name)) = profile {
                    this.profile = Some(name);
                    if this.poll.is_none() {
                        this.poll = Some(poll(profiles, cx));
                    }
                }
                let (client, address, credentials) = match loaded {
                    Ok(loaded) => loaded,
                    Err(wording) => {
                        this.set(model::Session::SignedOut(SignedOut::Unusable(wording)), cx);
                        return None;
                    }
                };
                this.address = address;
                match credentials {
                    Ok(credentials) => Some(client.with_credentials(credentials)),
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
            let Ok(Some(client)) = loaded else {
                return;
            };
            let call = client.get_me();
            let answer = cx.update(|cx| bridge::run(cx, call.send())).await;
            let _ = this.update(cx, |this, cx| {
                match answer.and_then(|me| me.decode::<Me>()) {
                    Ok(me) => {
                        this.client = Some(client);
                        this.set(model::Session::SignedIn(me), cx);
                    }
                    Err(error) => this.failed(&error, cx),
                }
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

    fn failed(&mut self, error: &Error, cx: &mut Context<Self>) {
        self.client = None;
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

    /// The names of the organisations the account can see, by ID. `None`
    /// while signed out.
    pub fn organisation_names(
        &self,
        cx: &App,
    ) -> Option<Task<Result<HashMap<String, String>, Error>>> {
        let client = self.client.clone()?;
        Some(bridge::run(cx, async move {
            let list = collect_pages(move |cursor| {
                client.list_organisations(ListOptions {
                    cursor,
                    limit: None,
                })
            })
            .await?;
            Ok(organisation_names(&list.items))
        }))
    }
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
