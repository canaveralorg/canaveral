use crate::local;
use canaveral_domain::ErrorCode;
use canaveral_sdk::{
    generate_credential, setup_account_id,
    stored::{read_ca_certificate, read_credential, SessionStore, StoreError},
    ApiOrigin, Call, CanaveralClient, ClientOptions, ConfigError, CredentialKind, Credentials,
    Error, ListOptions, Secret, Url,
};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use std::{
    fmt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod cluster;
mod ingress_client;
#[path = "mcp/mod.rs"]
mod mcp;
mod output;
mod permanent;
mod resources;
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
        default_value = "http://127.0.0.1:8080"
    )]
    api: Url,
    #[arg(long, global = true, env = "CANAVERAL_CORE_SESSION_FILE")]
    session_file: Option<PathBuf>,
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
    },
    Login {
        account_id: Uuid,
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
    Logout,
    Whoami,
    Status,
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

#[derive(Debug)]
pub enum Failure {
    Api(ErrorCode),
    CurrentVersion { code: ErrorCode, version: u64 },
    ControlLeader(std::net::SocketAddr),
    Local(&'static str),
    Network,
}

impl Failure {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Local(_) => 2,
            Self::Network | Self::ControlLeader(_) => 7,
            Self::Api(code) | Self::CurrentVersion { code, .. } => match code.status() {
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
            Self::Api(code) => json!(canaveral_domain::Problem::from(*code)),
            Self::CurrentVersion { code, version } => {
                let mut problem = json!(canaveral_domain::Problem::from(*code));
                problem["etag"] = json!(format!("\"{version}\""));
                problem
            }
            Self::ControlLeader(address) => {
                json!({"code": "control_leader_required", "leader": address})
            }
            Self::Network => json!({"code": "network_error", "title": self.to_string()}),
            _ => json!({"code": "local_error", "title": self.to_string()}),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(code) => write!(out, "{} ({})", code.title(), code.code()),
            Self::CurrentVersion { code, version } => write!(
                out,
                "{} ({}). Current ETag: \"{version}\"",
                code.title(),
                code.code()
            ),
            Self::ControlLeader(address) => write!(
                out,
                "Retry on control leader {address} (control_leader_required)"
            ),
            Self::Local(message) => out.write_str(message),
            Self::Network => out.write_str("could not complete request to Canaveral"),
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
            StoreError::NotSignedIn => return Self::Api(ErrorCode::Unauthenticated),
            StoreError::UnreadableSession => "could not read user-only session file",
            StoreError::InvalidSession => "invalid session file",
            StoreError::WrongOrigin => "session file is invalid for this API origin",
            StoreError::UnwritableSession => "could not write user-only session file",
            StoreError::UnremovableSession => "could not remove session file",
            StoreError::NoHome => "HOME is unset",
            StoreError::UnreadableCredential => "could not read user-only credential file",
            StoreError::UnreadableCaCertificate => "could not read HTTPS CA certificate",
        })
    }
}

/// The API's stable code, if this version knows it.
fn refusal(error: &Error) -> Option<ErrorCode> {
    serde_json::from_value(json!(error.code()?.as_str())).ok()
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let (Some(code), Some(reply)) = (refusal(&error), error.api_error()) else {
            return Self::Network;
        };
        match (reply.status, reply.version, reply.leader) {
            (412, Some(version), _) => Self::CurrentVersion { code, version },
            (_, _, Some(leader)) if code == ErrorCode::ControlLeaderRequired => {
                Self::ControlLeader(leader)
            }
            _ => Self::Api(code),
        }
    }
}

fn connect(
    url: Url,
    ca_cert: Option<&Path>,
    adjust: fn(&mut ClientOptions),
) -> Result<CanaveralClient, Failure> {
    let mut options = ClientOptions::new(ApiOrigin::new(url)?, Credentials::anonymous());
    if options.origin.is_https() {
        let path = ca_cert.ok_or(ConfigError::CaCertificateRequired)?;
        options.ca_certificate = Some(read_ca_certificate(path)?);
    }
    adjust(&mut options);
    Ok(CanaveralClient::new(options)?)
}

struct Api {
    client: CanaveralClient,
    store: SessionStore,
    operation_id: Option<Uuid>,
}

impl Api {
    fn open(
        url: Url,
        store: SessionStore,
        operation_id: Option<Uuid>,
        ca_cert: Option<&Path>,
    ) -> Result<Self, Failure> {
        // The person who runs a command decides whether to repeat it.
        let client = connect(url, ca_cert, |options| {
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
    async fn send(&self, call: Call) -> Result<Value, Failure> {
        self.send_signed_out(call.credentials(self.session()?))
            .await
    }

    async fn send_signed_out(&self, call: Call) -> Result<Value, Failure> {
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
        let api = connect(args.api, args.ca_cert.as_deref(), mcp::limits)?;
        mcp::run(api, options).await?;
        return Ok(None);
    }
    let store = match args.session_file {
        Some(file) => SessionStore::new(file),
        None => SessionStore::shared()?,
    };
    let api = Api::open(args.api, store, args.operation_id, args.ca_cert.as_deref())?;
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
        } => {
            let credential = secret(credential_file.as_deref(), "Setup credential: ")?;
            let account_id = setup_account_id(credential.expose())
                .map_err(|_| Failure::Api(ErrorCode::InvalidCredentials))?;
            let result = if accept {
                let body = json!({"token": credential.expose()});
                api.send(client.redeem_setup(body)).await
            } else {
                let password = secret(password_file.as_deref(), "New password: ")?;
                let body = json!({
                    "token": credential.expose(), "displayName": display_name,
                    "password": password.expose(),
                });
                let result = api.send_signed_out(client.redeem_setup(body)).await;
                if matches!(
                    result,
                    Err(Failure::Network | Failure::Api(ErrorCode::Unavailable))
                ) {
                    eprintln!("Setup status is uncertain. Login ID: {account_id}");
                }
                result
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
                .send_signed_out(client.sign_in(Uuid::new_v4(), body))
                .await?;
            let token = result
                .get("token")
                .and_then(Value::as_str)
                .filter(|token| CredentialKind::Session.check(token).is_ok())
                .ok_or(Failure::Network)?;
            api.store.save(client.origin(), token)?;
            result.get("session").cloned().ok_or(Failure::Network)?
        }
        Operation::Logout => match api.send(client.sign_out()).await {
            Ok(_) | Err(Failure::Api(ErrorCode::Unauthenticated)) => {
                api.store.remove()?;
                json!({})
            }
            Err(error) => return Err(error),
        },
        Operation::Whoami => api.send(client.get_me()).await?,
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
