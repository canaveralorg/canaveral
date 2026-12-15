//! The only module that reaches the API, and the only one that names the SDK's
//! client, calls, credentials and session file. Everything else asks this
//! module, and gets plain data and [`canaveral_sdk::Error`] back.

mod mutations;

use std::{collections::HashMap, ffi::OsString, path::PathBuf};

use canaveral_sdk::{
    collect_pages,
    stored::{read_ca_certificate, SessionStore, StoreError},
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

/// Where the installation is, and where the session is kept.
#[derive(Clone)]
pub struct Connection(Source);

#[derive(Clone)]
enum Source {
    /// The settings of the command line tool, read when the session starts.
    Environment {
        api: Option<OsString>,
        ca_certificate: Option<PathBuf>,
        session_file: Option<PathBuf>,
    },
    Given {
        client: CanaveralClient,
        store: SessionStore,
    },
}

impl Connection {
    /// The installation and session of the command line tool:
    /// `CANAVERAL_CORE_API`, `CANAVERAL_CORE_CA_CERT` and
    /// `CANAVERAL_CORE_SESSION_FILE`, with its defaults.
    pub fn from_environment() -> Self {
        Self(Source::Environment {
            api: std::env::var_os("CANAVERAL_CORE_API"),
            ca_certificate: std::env::var_os("CANAVERAL_CORE_CA_CERT").map(PathBuf::from),
            session_file: std::env::var_os("CANAVERAL_CORE_SESSION_FILE").map(PathBuf::from),
        })
    }

    /// A client and a session file of your own, such as a fake API's in tests.
    pub fn new(client: CanaveralClient, store: SessionStore) -> Self {
        Self(Source::Given { client, store })
    }

    /// The address as it is shown, before it is checked.
    fn address(&self) -> String {
        match &self.0 {
            Source::Environment { api, .. } => api
                .as_ref()
                .map_or(DEFAULT_API.into(), |api| api.to_string_lossy().into_owned()),
            Source::Given { client, .. } => client.origin().to_string(),
        }
    }

    /// Builds the client and finds the session file. This reads files, so it
    /// runs off the UI thread.
    fn open(self) -> Result<(CanaveralClient, SessionStore), Wording> {
        let (api, ca_certificate, session_file) = match self.0 {
            Source::Given { client, store } => return Ok((client, store)),
            Source::Environment {
                api,
                ca_certificate,
                session_file,
            } => (api, ca_certificate, session_file),
        };
        let api = api.map_or(DEFAULT_API.into(), |api| api.to_string_lossy().into_owned());
        let url: Url = api
            .parse()
            .map_err(|_| errors::config(canaveral_sdk::ConfigError::InvalidOrigin))?;
        let origin = ApiOrigin::new(url).map_err(errors::config)?;
        let mut options = ClientOptions::new(origin, Credentials::anonymous());
        // The Console waits for a person, who decides whether to try again.
        options.read_retries = 0;
        if options.origin.is_https() {
            let path = ca_certificate
                .ok_or(canaveral_sdk::ConfigError::CaCertificateRequired)
                .map_err(errors::config)?;
            options.ca_certificate = Some(read_ca_certificate(&path).map_err(store_wording)?);
        }
        let client = CanaveralClient::new(options).map_err(errors::config)?;
        let store = match session_file {
            Some(path) => SessionStore::new(path),
            None => SessionStore::shared().map_err(store_wording)?,
        };
        Ok((client, store))
    }
}

fn store_wording(error: StoreError) -> Wording {
    errors::store(error).expect("a problem with the file")
}

/// The session as a GPUI entity, which every screen observes.
pub struct Session {
    state: model::Session,
    address: String,
    connection: Connection,
    /// The client with the session's credentials, while signed in.
    client: Option<CanaveralClient>,
    connecting: Option<Task<()>>,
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
            client: None,
            connecting: None,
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

    /// The installation's address, as the person set it.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Reads the session that the command line tool saved and asks the API
    /// whose it is. Nothing is written: signing in is the tool's job for now.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.client = None;
        self.set(model::Session::Connecting, cx);
        let connection = self.connection.clone();
        let opened = bridge::run_blocking(cx, move || {
            let (client, store) = connection.open()?;
            let credentials = store.load(client.origin());
            Ok::<_, Wording>((client, credentials))
        });
        self.connecting = Some(cx.spawn(async move |this, cx| {
            let (client, credentials) = match opened.await {
                Ok(opened) => opened,
                Err(wording) => {
                    let state = model::Session::SignedOut(SignedOut::Unusable(wording));
                    let _ = this.update(cx, |this, cx| this.set(state, cx));
                    return;
                }
            };
            let client = match credentials {
                Ok(credentials) => client.with_credentials(credentials),
                Err(error) => {
                    let state = model::Session::SignedOut(match (error, errors::store(error)) {
                        (StoreError::WrongOrigin, _) => SignedOut::OtherInstallation,
                        (_, Some(wording)) => SignedOut::Unusable(wording),
                        (_, None) => SignedOut::NotSignedIn,
                    });
                    let _ = this.update(cx, |this, cx| this.set(state, cx));
                    return;
                }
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

/// The session is no longer valid.
fn expired(error: &Error) -> bool {
    matches!(
        error.code(),
        Some(ErrorCode::Unauthenticated | ErrorCode::InvalidCredentials)
    ) || error.status() == Some(401)
}
