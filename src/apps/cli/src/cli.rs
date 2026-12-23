use crate::local;
use canaveral_sdk::{
    generate_credential, setup_account_id,
    stored::{
        read_ca_certificate, read_credential, Profile, ProfileName, ProfileStore, SessionStore,
        StoreError,
    },
    ApiOrigin, Body, Call, CanaveralClient, ClientOptions, ConfigError, CredentialKind,
    Credentials, Error, ErrorCode, ListOptions, Secret, UncertainReason, Url,
};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use std::{
    fmt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[path = "cluster/cluster.rs"]
mod cluster;
#[path = "storage/database.rs"]
mod database;
#[path = "compute/ephemeral.rs"]
mod ephemeral;
#[path = "networking/ingress_client.rs"]
mod ingress_client;
#[path = "cluster/installation.rs"]
mod installation;
#[path = "mcp/mod.rs"]
mod mcp;
mod output;
#[path = "compute/permanent.rs"]
mod permanent;
#[path = "cluster/recovery_key.rs"]
mod recovery_key;
#[path = "access/resources.rs"]
mod resources;
#[path = "storage/volume.rs"]
mod volume;

#[derive(Clone, Copy, ValueEnum)]
pub enum Output {
    Text,
    Json,
}

#[derive(Parser)]
#[command(name = "canaveral", version, about, arg_required_else_help = true)]
pub struct Args {
    #[arg(long, global = true, value_enum, default_value = "text")]
    pub output: Output,
    #[arg(
        long,
        global = true,
        env = "CANAVERAL_CORE_API",
        help = "API origin [default: the profile's origin, or http://127.0.0.1:8080]"
    )]
    api: Option<Url>,
    #[arg(long, global = true, env = "CANAVERAL_CORE_SESSION_FILE")]
    session_file: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        env = "CANAVERAL_CORE_PROFILE",
        conflicts_with = "session_file",
        help = "Use the sign-in, origin and CA of this profile. login creates it"
    )]
    profile: Option<String>,
    #[arg(
        long,
        global = true,
        env = "CANAVERAL_CORE_CA_CERT",
        help = "Trust this PEM CA for HTTPS"
    )]
    ca_cert: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Reuse the ID only with the same method, path and intent"
    )]
    operation_id: Option<Uuid>,
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    #[command(about = "Serve project-scoped MCP tools over stdio")]
    Mcp(mcp::Options),
    Node {
        #[command(subcommand)]
        command: cluster::Node,
    },
    NodeDefaults {
        #[command(subcommand)]
        command: cluster::Defaults,
    },
    JoinToken {
        #[command(subcommand)]
        command: cluster::Token,
    },
    Setup {
        #[arg(long)]
        credential_file: Option<PathBuf>,
        #[arg(long, conflicts_with = "accept")]
        password_file: Option<PathBuf>,
        #[arg(long, required_unless_present = "accept", conflicts_with = "accept")]
        display_name: Option<String>,
        #[arg(long, help = "Join under the account in the session file")]
        accept: bool,
        #[arg(
            long,
            conflicts_with = "accept",
            help = "Where an operator's setup writes the new installation recovery key"
        )]
        recovery_key_file: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with_all = ["accept", "recovery_key_file"],
            help = "Register this Ed25519 public key (base64url) as the installation recovery \
                    key instead of generating one, when the key was generated on another \
                    operator machine"
        )]
        recovery_public_key: Option<String>,
    },
    #[command(about = "Manage the offline installation recovery key")]
    RecoveryKey {
        #[command(subcommand)]
        command: recovery_key::RecoveryKey,
    },
    Login {
        account_id: Uuid,
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
    Logout,
    Whoami,
    /// Change the signed-in account.
    Account {
        #[command(subcommand)]
        command: installation::Account,
    },
    /// Read or rename the installation.
    Installation {
        #[command(subcommand)]
        command: installation::Installation,
    },
    /// Explain where a workload of the given size would be placed.
    Placement(installation::Placement),
    /// Count the waiting ephemeral requests of the installation.
    Queue,
    /// Request, follow and give back ephemeral environments in a project.
    Environment {
        #[arg(long)]
        organisation: Uuid,
        #[arg(long)]
        project: Uuid,
        #[command(subcommand)]
        command: ephemeral::Environment,
    },
    Status,
    #[command(about = "Print the API contract that the daemon serves, as JSON")]
    Openapi,
    Org {
        #[command(subcommand)]
        command: resources::Org,
    },
    Member {
        #[arg(long)]
        organisation: Uuid,
        #[arg(long)]
        project: Option<Uuid>,
        #[command(subcommand)]
        command: resources::Member,
    },
    Project {
        #[arg(long)]
        organisation: Uuid,
        #[command(subcommand)]
        command: resources::Project,
    },
    /// Manage project databases and their service connections.
    Database {
        #[arg(long)]
        organisation: Uuid,
        #[arg(long)]
        project: Uuid,
        #[command(subcommand)]
        command: database::Command,
    },
    Volume {
        #[arg(long)]
        organisation: Uuid,
        #[arg(long)]
        project: Uuid,
        #[command(subcommand)]
        command: volume::Command,
    },
    Ingress {
        #[command(subcommand)]
        command: ingress_client::Command,
    },
    Service {
        #[command(flatten)]
        scope: ingress_client::Scope,
        #[command(subcommand)]
        command: ingress_client::Service,
    },
    Permanent {
        #[arg(long)]
        organisation: Uuid,
        #[arg(long)]
        project: Uuid,
        #[arg(value_enum)]
        kind: permanent::Kind,
        #[command(subcommand)]
        command: permanent::Command,
    },
    Key {
        #[arg(long)]
        organisation: Uuid,
        #[arg(long)]
        project: Uuid,
        #[command(subcommand)]
        command: resources::Key,
    },
}

/// A refusal as the API reported it, or as the CLI reports one that it found
/// before it sent the request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub code: ErrorCode,
    /// The HTTP status of the refusal.
    pub status: u16,
    /// The problem's title, as the API sent it.
    pub title: String,
    /// JSON Pointer to the invalid field.
    pub field: Option<String>,
}

impl Refusal {
    fn local(code: ErrorCode, status: u16, title: &str) -> Self {
        Self {
            code,
            status,
            title: title.to_owned(),
            field: None,
        }
    }

    /// The problem that `canaveral auth` reports without a stored session.
    pub fn unauthenticated() -> Self {
        Self::local(ErrorCode::Unauthenticated, 401, "Authentication required")
    }

    fn invalid_credentials() -> Self {
        Self::local(ErrorCode::InvalidCredentials, 401, "Invalid credentials")
    }

    fn json(&self) -> Value {
        let mut problem = json!({
            "type": format!("urn:canaveral:problem:{}", self.code),
            "title": self.title,
            "status": self.status,
            "code": self.code.as_str(),
        });
        if let Some(field) = &self.field {
            problem["field"] = json!(field);
        }
        problem
    }

    /// The problem that the API reports for a body it cannot read, which the
    /// CLI also reports for an input that it refuses before sending it.
    fn invalid_request() -> Self {
        Self::local(ErrorCode::InvalidRequest, 400, "Invalid request")
    }
}

/// Reads `value` into a generated SDK type, or `None` when it does not
/// decode or has a field that the type does not declare. A field that the
/// type leaves out when it is absent may be `null`.
fn decode_known<T: serde::de::DeserializeOwned + serde::Serialize>(value: &Value) -> Option<T> {
    fn known(input: &Value, typed: &Value) -> bool {
        match (input, typed) {
            (Value::Object(input), Value::Object(typed)) => {
                input.iter().all(|(key, value)| match typed.get(key) {
                    Some(typed) => known(value, typed),
                    None => value.is_null(),
                })
            }
            (Value::Array(input), Value::Array(typed)) => input
                .iter()
                .zip(typed)
                .all(|(value, typed)| known(value, typed)),
            _ => true,
        }
    }
    let decoded = serde_json::from_value(value.clone()).ok()?;
    let typed = serde_json::to_value(&decoded).ok()?;
    known(value, &typed).then_some(decoded)
}

impl fmt::Display for Refusal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} ({})", self.title, self.code)
    }
}

#[derive(Debug)]
pub enum Failure {
    Api(Refusal),
    LastProjectAdmin(Refusal),
    CurrentVersion {
        refusal: Refusal,
        version: u64,
    },
    ControlLeader(std::net::SocketAddr),
    Local(&'static str),
    Network,
    /// The API answered a mutation with 408 or a 5xx, so the change may have
    /// been applied.
    Uncertain {
        operation_id: Option<Uuid>,
        status: Option<u16>,
        refusal: Option<Refusal>,
    },
}

impl Failure {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Local(_) => 2,
            Self::Network | Self::ControlLeader(_) => 7,
            Self::Uncertain { .. } => 8,
            Self::Api(refusal)
            | Self::LastProjectAdmin(refusal)
            | Self::CurrentVersion { refusal, .. } => match refusal.status {
                401 | 403 => 3,
                404 | 410 => 4,
                409 | 412 | 428 => 5,
                429 => 6,
                500..=599 => 7,
                _ => 2,
            },
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Self::Api(refusal) | Self::LastProjectAdmin(refusal) => refusal.json(),
            Self::CurrentVersion { refusal, version } => {
                let mut problem = refusal.json();
                problem["etag"] = json!(format!("\"{version}\""));
                problem
            }
            Self::ControlLeader(address) => {
                json!({"code": "control_leader_required", "leader": address})
            }
            Self::Network => json!({"code": "network_error", "title": self.to_string()}),
            Self::Uncertain {
                operation_id,
                status,
                refusal,
            } => json!({
                "code": "outcome_unknown", "title": self.to_string(), "operationId": operation_id,
                "status": status, "apiCode": refusal.as_ref().map(|refusal| refusal.code.as_str()),
            }),
            _ => json!({"code": "local_error", "title": self.to_string()}),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(refusal) => refusal.fmt(out),
            Self::LastProjectAdmin(refusal) => write!(
                out,
                "A project needs at least one admin ({}). Make someone else an admin first.",
                refusal.code
            ),
            Self::CurrentVersion { refusal, version } => {
                write!(out, "{refusal}. Current ETag: \"{version}\"")
            }
            Self::ControlLeader(address) => write!(
                out,
                "Retry on control leader {address} (control_leader_required)"
            ),
            Self::Local(message) => out.write_str(message),
            Self::Network => out.write_str("could not complete request to Canaveral"),
            Self::Uncertain {
                operation_id,
                status,
                refusal,
            } => {
                match (refusal, status) {
                    (Some(refusal), _) => write!(out, "Canaveral answered {refusal}")?,
                    (None, Some(status)) => write!(out, "Canaveral answered with status {status}")?,
                    (None, None) => out.write_str("Canaveral did not answer")?,
                }
                out.write_str(" before it confirmed the change, so the change may have been applied (outcome_unknown). ")?;
                match operation_id {
                    Some(id) => write!(
                        out,
                        "Repeat the same command with --operation-id {id} within 24 hours: Canaveral then applies it at most once and reports the outcome."
                    ),
                    None => out.write_str("Read the current state before you repeat it."),
                }
            }
        }
    }
}

impl From<ConfigError> for Failure {
    fn from(error: ConfigError) -> Self {
        Self::Local(match error {
            ConfigError::InvalidOrigin => {
                "API address must be an HTTPS origin or a loopback HTTP origin"
            }
            ConfigError::CaCertificateRequired => "HTTPS requires --ca-cert",
            ConfigError::InvalidCaCertificate => "invalid HTTPS CA certificate",
            ConfigError::Unavailable => return Self::Network,
        })
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Local(match error {
            StoreError::NotSignedIn => return Self::Api(Refusal::unauthenticated()),
            StoreError::UnreadableSession => "could not read user-only session file",
            StoreError::InvalidSession => "invalid session file",
            StoreError::WrongOrigin => "session file is invalid for this API origin",
            StoreError::UnwritableSession => "could not write user-only session file",
            StoreError::UnremovableSession => "could not remove session file",
            StoreError::NoHome => "HOME is unset",
            StoreError::UnreadableCredential => "could not read user-only credential file",
            StoreError::UnreadableCaCertificate => "could not read HTTPS CA certificate",
            StoreError::UnsafeDirectory => {
                "another user can change the directory of the session or profile"
            }
            StoreError::Busy => "another Canaveral program is changing the sign-in; try again",
            StoreError::InvalidProfileName => {
                "a profile name is 1 to 64 lowercase letters, digits, - or _"
            }
            StoreError::UnreadableProfile => "could not read user-only profile",
            StoreError::UnwritableProfile => "could not write user-only profile",
        })
    }
}

/// The API's refusal, if this version knows its stable code.
fn refusal(error: &Error) -> Option<Refusal> {
    let reply = error.api_error()?;
    let code = reply.problem.code.clone();
    if matches!(code, ErrorCode::Unknown(_)) {
        return None;
    }
    Some(Refusal {
        status: error.status().unwrap_or(reply.status),
        title: reply
            .problem
            .title
            .clone()
            .unwrap_or_else(|| code.to_string()),
        field: reply.problem.field.clone(),
        code,
    })
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        if let Error::UncertainMutation(uncertain) = &error {
            if matches!(
                uncertain.reason,
                UncertainReason::Server | UncertainReason::Timeout
            ) {
                return Self::Uncertain {
                    // Sign-in, setup and sign-out cannot be repeated with their ID.
                    operation_id: uncertain.operation_id.filter(|_| uncertain.can_retry()),
                    status: uncertain.cause.status(),
                    refusal: refusal(&error),
                };
            }
        }
        let (Some(refusal), Some(reply)) = (refusal(&error), error.api_error()) else {
            return Self::Network;
        };
        match (reply.status, reply.version, reply.leader) {
            (412, Some(version), _) => Self::CurrentVersion { refusal, version },
            (_, _, Some(leader)) if refusal.code == ErrorCode::ControlLeaderRequired => {
                Self::ControlLeader(leader)
            }
            _ => Self::Api(refusal),
        }
    }
}

const LOCAL_API: &str = "http://127.0.0.1:8080";

fn local_api() -> Url {
    LOCAL_API.parse().expect("a URL")
}

/// `saved` is the CA certificate of a profile, which `--ca-cert` overrides.
fn connect(
    url: Url,
    ca_cert: Option<&Path>,
    saved: Option<Vec<u8>>,
    adjust: fn(&mut ClientOptions),
) -> Result<CanaveralClient, Failure> {
    let mut options = ClientOptions::new(ApiOrigin::new(url)?, Credentials::anonymous());
    if options.origin.is_https() {
        options.ca_certificate = Some(match (ca_cert, saved) {
            (Some(path), _) => read_ca_certificate(path)?,
            (None, Some(pem)) => pem,
            (None, None) => return Err(ConfigError::CaCertificateRequired.into()),
        });
    }
    adjust(&mut options);
    Ok(CanaveralClient::new(options)?)
}

struct Api {
    client: CanaveralClient,
    store: SessionStore,
    operation_id: Option<Uuid>,
}

/// The profile that a command signs in to.
struct Signing {
    profiles: ProfileStore,
    name: ProfileName,
    ca_certificate: Option<Vec<u8>>,
}

impl Api {
    fn open(
        url: Url,
        store: SessionStore,
        operation_id: Option<Uuid>,
        ca_cert: Option<&Path>,
        saved: Option<Vec<u8>>,
    ) -> Result<Self, Failure> {
        // The person who runs a command decides whether to repeat it.
        let client = connect(url, ca_cert, saved, |options| {
            options.read_retries = 0;
            options.mutation_retries = 0;
        })?;
        Ok(Self {
            client,
            store,
            operation_id,
        })
    }

    fn session(&self) -> Result<Credentials, Failure> {
        Ok(self.store.load(self.client.origin())?)
    }

    /// Send a call with the stored session.
    async fn send<R: 'static>(&self, call: Call<R>) -> Result<Value, Failure> {
        self.send_signed_out(call.credentials(self.session()?))
            .await
    }

    async fn send_signed_out<R: 'static>(&self, call: Call<R>) -> Result<Value, Failure> {
        // The command prints the JSON as the API sent it.
        let call = call.untyped();
        let call = match self.operation_id {
            Some(id) => call.operation_id(id),
            None => call,
        };
        let response = call.await?;
        let mut value = match response.data {
            Value::Null if response.status == 204 => return Ok(json!({})),
            Value::Null => return Err(Failure::Network),
            value => value,
        };
        // Organisation versions are transport metadata. Make them available to
        // CLI callers, which supply the version when they edit an organisation.
        if let (Some(version), Some(object)) = (response.version, value.as_object_mut()) {
            object.entry("version").or_insert(json!(version));
        }
        Ok(value)
    }
}

fn secret(file: Option<&Path>, prompt: &str) -> Result<Secret, Failure> {
    match file {
        Some(file) => Ok(read_credential(file)?),
        None => rpassword::prompt_password(prompt)
            .map(Secret::new)
            .map_err(|_| local("could not read secret from terminal")),
    }
}

fn token(kind: CredentialKind) -> Result<Secret, Failure> {
    generate_credential(kind).map_err(|_| local("could not generate credentials"))
}

pub async fn run(args: Args) -> Result<Option<Value>, Failure> {
    if let Operation::Mcp(options) = args.command {
        let url = args.api.unwrap_or_else(local_api);
        let api = connect(url, args.ca_cert.as_deref(), None, mcp::limits)?;
        mcp::run(api, options).await?;
        return Ok(None);
    }
    if let Operation::RecoveryKey { command } = &args.command {
        if let Some(result) = command.run_offline() {
            return result.map(Some);
        }
    }
    let (store, url, signing) = match (args.session_file, args.profile) {
        (Some(file), _) => (SessionStore::new(file), args.api, None),
        (None, named) => {
            let profiles = ProfileStore::shared()?;
            let name = match &named {
                Some(name) => ProfileName::new(name)?,
                None => ProfileName::default_profile(),
            };
            // Only a named profile supplies its origin and certificate, so a
            // person who names none keeps the defaults of earlier versions.
            let saved = match named {
                Some(_) => profiles.get(&name)?,
                None => None,
            };
            let url = args
                .api
                .or_else(|| saved.as_ref()?.origin.to_string().parse().ok());
            let signing = Signing {
                ca_certificate: saved.and_then(|profile| profile.ca_certificate),
                profiles,
                name,
            };
            (signing.profiles.session(&signing.name), url, Some(signing))
        }
    };
    let saved = signing
        .as_ref()
        .and_then(|signing| signing.ca_certificate.clone());
    let url = url.unwrap_or_else(local_api);
    let api = Api::open(
        url,
        store,
        args.operation_id,
        args.ca_cert.as_deref(),
        saved,
    )?;
    let client = &api.client;
    let result = match args.command {
        Operation::Mcp(_) => unreachable!(),
        Operation::Node { command } => command.run(&api).await?,
        Operation::NodeDefaults { command } => command.run(&api).await?,
        Operation::JoinToken { command } => command.run(&api).await?,
        Operation::Setup {
            credential_file,
            password_file,
            display_name,
            accept,
            recovery_key_file,
            recovery_public_key,
        } => {
            let new_key = match recovery_public_key {
                Some(text) => recovery_key::NewKey::Public(recovery_key::parse_public_key(&text)?),
                None => recovery_key::NewKey::File(recovery_key_file.clone()),
            };
            if recovery_key_file
                .as_ref()
                .is_some_and(|path| path.symlink_metadata().is_ok())
            {
                return Err(local(
                    "the recovery key file already exists; choose another path",
                ));
            }
            let credential = secret(credential_file.as_deref(), "Setup credential: ")?;
            let account_id = setup_account_id(credential.expose())
                .map_err(|_| Failure::Api(Refusal::invalid_credentials()))?;
            let result = if accept {
                let body = json!({"token": credential.expose()});
                api.send(client.redeem_setup(Body::raw(body))).await
            } else {
                let password = secret(password_file.as_deref(), "New password: ")?;
                let body = json!({
                    "token": credential.expose(), "displayName": display_name,
                    "password": password.expose(),
                });
                let result = api
                    .send_signed_out(client.redeem_setup(Body::raw(body)))
                    .await;
                if matches!(
                    result,
                    Err(Failure::Network
                        | Failure::Api(Refusal {
                            code: ErrorCode::Unavailable,
                            ..
                        })
                        | Failure::Uncertain { .. })
                ) {
                    eprintln!("Setup status is uncertain. Login ID: {account_id}");
                }
                match result {
                    Ok(account) if account.get("operator") == Some(&Value::Bool(true)) => Ok(
                        operator_recovery_key(&api, account, account_id, &password, new_key).await,
                    ),
                    other => other,
                }
            };
            result?
        }
        Operation::Login {
            account_id,
            password_file,
        } => {
            let password = secret(password_file.as_deref(), "Password: ")?;
            let body = json!({
                "accountId": account_id, "password": password.expose(), "delivery": "bearer",
            });
            let result = api
                .send_signed_out(client.sign_in(Uuid::new_v4(), Body::raw(body)))
                .await?;
            let token = result
                .get("token")
                .and_then(Value::as_str)
                .filter(|token| CredentialKind::Session.check(token).is_ok())
                .ok_or(Failure::Network)?;
            if let Some(signing) = &signing {
                // The certificate that this sign-in trusted, for the next one.
                let ca_certificate = match (&args.ca_cert, client.origin().is_https()) {
                    (Some(path), true) => Some(read_ca_certificate(path)?),
                    (None, true) => signing.ca_certificate.clone(),
                    (_, false) => None,
                };
                signing.profiles.save(&Profile {
                    name: signing.name.clone(),
                    origin: client.origin().clone(),
                    account: Some(account_id),
                    ca_certificate,
                })?;
            }
            api.store.save(client.origin(), token)?;
            result.get("session").cloned().ok_or(Failure::Network)?
        }
        Operation::Logout => {
            let session = match api.session() {
                Err(Failure::Api(Refusal {
                    code: ErrorCode::Unauthenticated,
                    ..
                })) => return Ok(Some(json!({}))),
                session => session?,
            };
            let sign_out = client.sign_out().credentials(session.clone());
            match api.send_signed_out(sign_out).await {
                Ok(_)
                | Err(Failure::Api(Refusal {
                    code: ErrorCode::Unauthenticated,
                    ..
                })) => {
                    // Another program may have signed in again meanwhile.
                    api.store.forget(&session)?;
                    json!({})
                }
                Err(error) => return Err(error),
            }
        }
        Operation::RecoveryKey { command } => command.run(&api).await?,
        Operation::Whoami => api.send(client.get_me()).await?,
        Operation::Account { command } => command.run(&api).await?,
        Operation::Installation { command } => command.run(&api).await?,
        Operation::Placement(placement) => placement.run(&api).await?,
        Operation::Queue => api.send(client.get_ephemeral_queue()).await?,
        Operation::Environment {
            organisation,
            project,
            command,
        } => command.run(&api, organisation, project).await?,
        Operation::Openapi => api.send(client.get_open_api()).await?,
        Operation::Status => {
            let installation = api.send(client.get_installation()).await?;
            let nodes = api.send(client.list_nodes(ListOptions::default())).await?;
            let diagnostics = api.send(client.get_installation_diagnostics()).await?;
            json!({"installation": installation, "nodes": nodes["items"], "diagnostics": diagnostics})
        }
        Operation::Org { command } => command.run(&api).await?,
        Operation::Member {
            organisation,
            project,
            command,
        } => command.run(&api, organisation, project).await?,
        Operation::Project {
            organisation,
            command,
        } => command.run(&api, organisation).await?,
        Operation::Database {
            organisation,
            project,
            command,
        } => command.run(&api, organisation, project).await?,
        Operation::Volume {
            organisation,
            project,
            command,
        } => command.run(&api, organisation, project).await?,
        Operation::Ingress { command } => command.run(&api).await?,
        Operation::Service { scope, command } => command.run(&api, scope).await?,
        Operation::Permanent {
            organisation,
            project,
            kind,
            command,
        } => command.run(&api, organisation, project, kind).await?,
        Operation::Key {
            organisation,
            project,
            command,
        } => command.run(&api, organisation, project).await?,
    };
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn subcommand_inventory() {
        fn collect(command: &clap::Command, prefix: &str, paths: &mut Vec<String>) {
            for subcommand in command.get_subcommands() {
                let name = subcommand.get_name();
                let path = if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix} {name}")
                };
                collect(subcommand, &path, paths);
                paths.push(path);
            }
        }

        let command = super::Args::command();
        let mut paths = Vec::new();
        collect(&command, "", &mut paths);
        println!("CORE_CLI_SUBCOMMANDS={}", serde_json::json!(paths));
        let flags: Vec<_> = command
            .get_arguments()
            .filter_map(|arg| {
                arg.get_long()
                    .filter(|name| *name == "state-format-version")
            })
            .map(|name| format!("--{name}"))
            .chain(
                ["install", "uninstall"]
                    .into_iter()
                    .filter_map(|name| command.find_subcommand(name))
                    .flat_map(|subcommand| {
                        subcommand
                            .get_arguments()
                            .filter(|arg| !arg.is_global_set())
                            .filter_map(|arg| arg.get_long())
                            .map(|flag| format!("{} --{flag}", subcommand.get_name()))
                    }),
            )
            .collect();
        println!("CORE_INSTALLER_CLI_FLAGS={}", serde_json::json!(flags));
    }
}

/// A CLI that talks to an API in memory, signed in.
#[cfg(test)]
fn fake_api(fake: &canaveral_sdk::testing::FakeApi, directory: &Path) -> Api {
    let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
    let mut options = ClientOptions::new(origin, Credentials::anonymous());
    options.read_retries = 0;
    options.mutation_retries = 0;
    let api = Api {
        client: fake.client_with(options),
        store: SessionStore::new(directory.join("session.json")),
        operation_id: None,
    };
    let token = generate_credential(CredentialKind::Session).unwrap();
    api.store.save(api.client.origin(), token.expose()).unwrap();
    api
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[tokio::test]
    async fn a_mutation_answered_with_a_server_error_has_an_unknown_outcome() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let create = || {
            api.send(
                api.client
                    .create_organisation(Uuid::new_v4(), Body::raw(json!({}))),
            )
        };

        fake.reply(
            "createOrganisation",
            FakeResponse::problem(503, "unavailable"),
        );
        let failure = create().await.unwrap_err();
        let id = fake.requests()[0].operation_id.unwrap();
        assert_eq!(failure.exit_code(), 8);
        let problem = failure.json();
        assert_eq!(problem["code"], "outcome_unknown");
        assert_eq!(problem["operationId"], json!(id));
        assert_eq!(problem["apiCode"], "unavailable");
        assert_eq!(problem["status"], 503);
        assert!(failure
            .to_string()
            .contains(&format!("--operation-id {id}")));

        // A proxy's answer without a problem, and a timeout.
        fake.reply(
            "createOrganisation",
            FakeResponse::new(502, json!("bad gateway")),
        );
        let failure = create().await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["apiCode"].clone()),
            (8, Value::Null)
        );
        fake.reply(
            "createOrganisation",
            FakeResponse::problem(408, "request_timeout"),
        );
        assert_eq!(create().await.unwrap_err().exit_code(), 8);

        // A refusal changed nothing, and a read has no outcome to report.
        fake.reply(
            "createOrganisation",
            FakeResponse::problem(409, "already_exists"),
        );
        let failure = create().await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["code"].clone()),
            (5, json!("already_exists"))
        );
        fake.reply("getMe", FakeResponse::problem(503, "unavailable"));
        let failure = api.send(api.client.get_me()).await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["code"].clone()),
            (7, json!("unavailable"))
        );

        // Sign-out is never repeated, so there is no ID to repeat it with.
        fake.reply("signOut", FakeResponse::problem(500, "internal"));
        let failure = api.send(api.client.sign_out()).await.unwrap_err();
        assert_eq!(failure.exit_code(), 8);
        assert_eq!(failure.json()["operationId"], Value::Null);
        assert!(failure
            .to_string()
            .ends_with("Read the current state before you repeat it."));
    }
}

#[cfg(test)]
mod input_tests {
    use super::decode_known;
    use canaveral_sdk::types::{IngressLimits, VolumeSpec};
    use serde_json::json;

    #[test]
    fn inputs_decode_into_generated_types_and_refuse_unknown_fields() {
        let node = "00000000-0000-0000-0000-000000000001";
        let spec = json!({"sizeBytes": 1024, "placement": {"kind": "local", "nodeId": node}});
        let decoded: VolumeSpec = decode_known(&spec).unwrap();
        assert_eq!(json!(decoded), spec);
        // A field the type does not declare is refused, also inside a union.
        let mut unknown = spec.clone();
        unknown["placement"]["future"] = json!(1);
        assert!(decode_known::<VolumeSpec>(&unknown).is_none());
        unknown = spec.clone();
        unknown["future"] = json!(1);
        assert!(decode_known::<VolumeSpec>(&unknown).is_none());
        assert!(decode_known::<VolumeSpec>(&json!({"sizeBytes": 1024})).is_none());
        // An optional field may be left out or be null.
        let limits = json!({"projectRoutes": 1, "projectConnections": 1, "nodeListeners": 1,
            "nodeConnections": 1, "nodeRefreshesPerFiveSeconds": 1});
        assert!(decode_known::<IngressLimits>(&limits).is_some());
        let mut null = limits.clone();
        null["connectionIdleSeconds"] = json!(null);
        assert!(decode_known::<IngressLimits>(&null).is_some());
    }
}

/// After a new operator's setup, generate the installation recovery key on
/// this machine and register its public key with a short-lived session
/// (D124). Setup has already succeeded, so a failure here only warns.
async fn operator_recovery_key(
    api: &Api,
    mut account: Value,
    account_id: Uuid,
    password: &Secret,
    new_key: recovery_key::NewKey,
) -> Value {
    let given = match &new_key {
        recovery_key::NewKey::Public(public_key) => Some(*public_key),
        recovery_key::NewKey::File(_) => None,
    };
    let body = json!({
        "accountId": account_id, "password": password.expose(), "delivery": "bearer",
    });
    let session = api
        .send_signed_out(api.client.sign_in(Uuid::new_v4(), Body::raw(body)))
        .await
        .and_then(|reply| {
            reply
                .get("token")
                .and_then(Value::as_str)
                .and_then(|token| Credentials::bearer(token.to_owned()).ok())
                .ok_or(Failure::Network)
        });
    let registered = match &session {
        Ok(credentials) => recovery_key::create(api, credentials, new_key).await,
        Err(_) => Err(Failure::Network),
    };
    if let Ok(credentials) = session {
        // The session existed only to register the key.
        let _ = api
            .send_signed_out(api.client.sign_out().credentials(credentials))
            .await;
    }
    match registered {
        Ok(recovery) => account["recoveryKey"] = recovery,
        Err(failure) => eprintln!(
            "{}",
            recovery_key::setup_unregistered_notice(&failure, given.as_ref())
        ),
    }
    account
}
