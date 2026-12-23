#![forbid(unsafe_code)]

#[cfg(unix)]
mod config;
#[cfg(any(feature = "installer", all(unix, test)))]
mod install_cli;
#[cfg(unix)]
mod local_cli;
#[cfg(unix)]
mod local_status;
#[cfg(unix)]
mod node_enrolment;
#[cfg(unix)]
mod private_file;
#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
#[path = "../../../core/compute/backends/container/tests/support/registry.rs"]
mod registry_fixture;
#[cfg(unix)]
mod remote_placement;
#[cfg(unix)]
#[allow(dead_code, reason = "Custody is not wired into the daemon yet")]
mod service_secrets;

#[cfg(unix)]
use clap::{CommandFactory, Parser};
#[cfg(unix)]
use local_cli::{Args, Failure, Output};
use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    {
        let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
        if let Some(result) = canaverald::compute::protected::service::run_helper(&arguments) {
            return if result.is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        if let [argument] = arguments.as_slice() {
            if let Some(
                command @ ("--vm-supervisor-service"
                | "--vm-supervisor-worker"
                | "--vm-supervisor-fence"),
            ) = argument.to_str()
            {
                return run_supervisor(command);
            }
        }
    }
    // This installer probe must bypass CLI environment and config parsing.
    if std::env::args_os().skip(1).eq(["--state-format-version"]) {
        println!(
            "schema={} raft={} snapshot={}",
            canaveral_store::STATE_FORMAT_VERSION,
            canaveral_store::RAFT_FORMAT_VERSION,
            canaveral_store::SNAPSHOT_FORMAT,
        );
        return ExitCode::SUCCESS;
    }
    // Like the state format probe, the contract probe reads no config,
    // credentials or state.
    if std::env::args_os().skip(1).eq(["--openapi"]) {
        return print_openapi();
    }
    let args = Args::parse();
    if !args.has_command() {
        Args::command()
            .error(
                clap::error::ErrorKind::MissingSubcommand,
                "a subcommand is required",
            )
            .exit();
    }
    run(args)
}

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn run_supervisor(command: &str) -> ExitCode {
    tracing::subscriber::set_global_default(supervisor_logger(std::io::stderr))
        .expect("install supervisor logger");
    match node_enrolment::supervisor::service_command(command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn supervisor_logger<W>(writer: W) -> impl tracing::Subscriber
where
    W: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .json()
        .with_writer(writer)
        .finish()
}

/// Prints the API contract this build serves and nothing else.
#[cfg(unix)]
fn print_openapi() -> ExitCode {
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    match stdout
        .write_all(canaverald::openapi::OPENAPI_JSON.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("canaverald: could not write the API contract: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Environment switch for an opt-in diagnostic log. The daemon reads it once
/// at start. It is not a configuration file field, so it is never persisted;
/// unset or empty keeps the production filter.
#[cfg(unix)]
const DIAGNOSTIC_LOG: &str = "CANAVERAL_CORE_DIAGNOSTIC_LOG";

/// A named set of modules whose DEBUG lines a rehearsal needs.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagnosticLog {
    /// Service names during an outage rehearsal: held and committed
    /// placement reports, endpoint evidence, local probes, project DNS and
    /// attachment deadlines.
    ServiceNames,
}

#[cfg(unix)]
impl DiagnosticLog {
    /// Each module's DEBUG lines carry permit, container and sequence
    /// numbers, clocks, deadlines and error codes. None carries a request
    /// header or body, a token, a key or container output. The
    /// `diagnostic_debug_lines_name_no_secret` test checks their sources.
    const SERVICE_NAMES: [&str; 4] = [
        "canaverald::node_enrolment::placement",
        "canaverald::node_enrolment::executor::endpoints",
        "canaverald::node_enrolment::executor::probes",
        "canaverald::node_enrolment::executor::worker",
    ];
    /// Submodules of an enabled module that stay at INFO: ingress and the
    /// container driver play no part in service names.
    const SERVICE_NAMES_QUIET: [&str; 2] = [
        "canaverald::node_enrolment::executor::worker::ingress",
        "canaverald::node_enrolment::executor::worker::driver",
    ];

    /// Reads the switch. An unrecognised or non-UTF-8 value is an error, so
    /// the caller keeps the production filter and says so.
    fn from_env(value: Option<&std::ffi::OsStr>) -> Result<Option<Self>, ()> {
        match value.map(std::ffi::OsStr::to_str) {
            None | Some(Some("")) => Ok(None),
            Some(Some("service-names")) => Ok(Some(Self::ServiceNames)),
            Some(_) => Err(()),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::ServiceNames => "service-names",
        }
    }
}

#[cfg(unix)]
/// INFO for the daemon. Raft's own INFO lines narrate every heartbeat and
/// command, about ten a second on a control node, so its crate logs from
/// WARN up. A diagnostic log adds DEBUG for its own modules only; Raft stays
/// at WARN.
fn log_filter(diagnostic: Option<DiagnosticLog>) -> tracing_subscriber::filter::Targets {
    use tracing::Level;
    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(Level::INFO)
        .with_target("openraft", Level::WARN);
    match diagnostic {
        None => filter,
        Some(DiagnosticLog::ServiceNames) => {
            let filter = DiagnosticLog::SERVICE_NAMES
                .into_iter()
                .fold(filter, |filter, target| {
                    filter.with_target(target, Level::DEBUG)
                });
            DiagnosticLog::SERVICE_NAMES_QUIET
                .into_iter()
                .fold(filter, |filter, target| {
                    filter.with_target(target, Level::INFO)
                })
        }
    }
}

#[cfg(unix)]
fn daemon_logger<W>(writer: W, diagnostic: Option<DiagnosticLog>) -> impl tracing::Subscriber
where
    W: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt;
    let ceiling = match diagnostic {
        None => tracing::Level::INFO,
        Some(_) => tracing::Level::DEBUG,
    };
    tracing_subscriber::fmt()
        .json()
        .with_writer(writer)
        .with_max_level(ceiling)
        .finish()
        .with(log_filter(diagnostic))
}

#[cfg(unix)]
#[tokio::main]
async fn run(args: Args) -> ExitCode {
    let diagnostic = DiagnosticLog::from_env(std::env::var_os(DIAGNOSTIC_LOG).as_deref());
    let subscriber = daemon_logger(std::io::stderr, diagnostic.ok().flatten());
    tracing::subscriber::set_global_default(subscriber).expect("install daemon logger");
    match diagnostic {
        Ok(None) => {}
        Ok(Some(mode)) => tracing::info!(
            condition = "daemon_diagnostic_log_enabled",
            mode = mode.name(),
            "diagnostic DEBUG logging is on for the named modules"
        ),
        Err(()) => tracing::warn!(
            condition = "daemon_diagnostic_log_unrecognised",
            accepted = "service-names",
            "diagnostic log setting ignored; the production filter applies"
        ),
    }
    let output = args.output;
    match local_cli::run(args).await {
        Ok(Some(value)) => {
            match output {
                Output::Json => println!("{value}"),
                Output::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&value).expect("JSON value")
                ),
            }
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(failure) => {
            if matches!(output, Output::Json) {
                eprintln!("{}", failure.json());
            } else {
                eprintln!("{failure}");
            }
            ExitCode::from(failure.exit_code())
        }
    }
}

#[cfg(unix)]
fn local(message: &'static str) -> Failure {
    Failure::Local(message)
}

#[cfg(all(not(unix), feature = "installer"))]
fn main() -> ExitCode {
    use clap::Parser;
    #[derive(Parser)]
    #[command(version)]
    struct Args {
        #[arg(long, global = true, value_enum, default_value = "text")]
        output: Output,
        #[command(subcommand)]
        command: install_cli::ServiceCommand,
    }
    #[derive(Clone, clap::ValueEnum)]
    enum Output {
        Text,
        Json,
    }

    let args = Args::parse();
    match args.command.run() {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            match args.output {
                Output::Text => eprintln!("{error}"),
                Output::Json => eprintln!(
                    "{}",
                    serde_json::json!({"code": "local_error", "title": error.to_string()})
                ),
            }
            ExitCode::from(2)
        }
    }
}

#[cfg(all(not(unix), not(feature = "installer")))]
fn main() -> ExitCode {
    eprintln!("the Canaveral daemon requires Unix");
    ExitCode::from(2)
}

#[cfg(all(unix, test))]
mod tests {
    use tracing::Level;

    use super::DiagnosticLog;
    use std::{
        ffi::OsStr,
        sync::{Arc, Mutex},
    };

    #[test]
    fn raft_logs_from_warn_and_the_daemon_from_info() {
        let filter = super::log_filter(None);
        assert!(!filter.would_enable("openraft::core::raft_core", &Level::INFO));
        assert!(!filter.would_enable("openraft", &Level::INFO));
        assert!(filter.would_enable("openraft::raft", &Level::WARN));
        assert!(filter.would_enable("openraft::raft", &Level::ERROR));
        assert!(filter.would_enable("canaverald::node_enrolment::executor", &Level::INFO));
        assert!(filter.would_enable("canaveral_store", &Level::INFO));
        assert!(!filter.would_enable("canaverald::api", &Level::DEBUG));
        for target in DiagnosticLog::SERVICE_NAMES {
            assert!(!filter.would_enable(target, &Level::DEBUG), "{target}");
        }
    }

    #[test]
    fn the_diagnostic_switch_accepts_only_service_names() {
        assert_eq!(DiagnosticLog::from_env(None), Ok(None));
        assert_eq!(DiagnosticLog::from_env(Some(OsStr::new(""))), Ok(None));
        assert_eq!(
            DiagnosticLog::from_env(Some(OsStr::new("service-names"))),
            Ok(Some(DiagnosticLog::ServiceNames))
        );
        assert_eq!(DiagnosticLog::ServiceNames.name(), "service-names");
        for refused in ["debug", "Service-Names", "service-names ", "trace", "1"] {
            assert_eq!(DiagnosticLog::from_env(Some(OsStr::new(refused))), Err(()));
        }
        use std::os::unix::ffi::OsStrExt;
        let invalid = OsStr::from_bytes(b"service-names\xff");
        assert_eq!(DiagnosticLog::from_env(Some(invalid)), Err(()));
    }

    #[test]
    fn service_names_adds_debug_for_its_modules_only() {
        let filter = super::log_filter(Some(DiagnosticLog::ServiceNames));
        for target in DiagnosticLog::SERVICE_NAMES {
            assert!(filter.would_enable(target, &Level::DEBUG), "{target}");
            assert!(!filter.would_enable(target, &Level::TRACE), "{target}");
        }
        assert!(filter.would_enable(
            "canaverald::node_enrolment::executor::worker::routed",
            &Level::DEBUG
        ));
        for quiet in DiagnosticLog::SERVICE_NAMES_QUIET {
            assert!(!filter.would_enable(quiet, &Level::DEBUG), "{quiet}");
            assert!(filter.would_enable(quiet, &Level::INFO), "{quiet}");
        }
        for unchanged in [
            "canaverald::api",
            "canaverald::auth",
            "canaverald::transport",
            "canaverald::node_enrolment::executor",
            "canaverald::node_enrolment::executor::output",
            "canaverald::node_enrolment::executor::project_endpoints",
            "canaverald::node_enrolment::mesh",
            "canaverald::node_enrolment::renewal",
            "canaverald::acme",
            "canaveral_store",
        ] {
            assert!(
                !filter.would_enable(unchanged, &Level::DEBUG),
                "{unchanged}"
            );
            assert!(filter.would_enable(unchanged, &Level::INFO), "{unchanged}");
        }
        assert!(!filter.would_enable("openraft::core::raft_core", &Level::INFO));
        assert!(!filter.would_enable("openraft::core::raft_core", &Level::DEBUG));
        assert!(filter.would_enable("openraft::raft", &Level::WARN));
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn emitted(diagnostic: Option<DiagnosticLog>) -> Vec<String> {
        let captured = Captured::default();
        let writer = captured.clone();
        let logger = super::daemon_logger(move || writer.clone(), diagnostic);
        tracing::subscriber::with_default(logger, || {
            tracing::debug!(target: "canaverald::node_enrolment::placement", "placement debug");
            tracing::debug!(target: "canaverald::node_enrolment::executor::worker", "worker debug");
            tracing::debug!(target: "canaverald::node_enrolment::executor::worker::ingress", "ingress debug");
            tracing::debug!(target: "canaverald::api", "api debug");
            tracing::info!(target: "openraft::core::raft_core", "raft heartbeat");
            tracing::info!(target: "canaverald::api", "api info");
        });
        let bytes = captured.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| {
                let record: serde_json::Value = serde_json::from_str(line).unwrap();
                record["fields"]["message"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn the_daemon_logger_writes_service_names_debug_only_when_switched_on() {
        assert_eq!(emitted(None), ["api info"]);
        assert_eq!(
            emitted(Some(DiagnosticLog::ServiceNames)),
            ["placement debug", "worker debug", "api info"]
        );
    }

    /// The enabled modules' DEBUG and TRACE call sites name no secret, header,
    /// body, token, key or container output. A new line that does fails here.
    #[test]
    fn diagnostic_debug_lines_name_no_secret() {
        let sources = [
            ("placement", include_str!("node_enrolment/placement.rs")),
            (
                "endpoints",
                include_str!("node_enrolment/executor/endpoints.rs"),
            ),
            ("probes", include_str!("node_enrolment/executor/probes.rs")),
            ("worker", include_str!("node_enrolment/executor/worker.rs")),
            (
                "routed",
                include_str!("node_enrolment/executor/worker/routed.rs"),
            ),
        ];
        let forbidden = [
            "token",
            "secret",
            "password",
            "credential",
            "private",
            "key",
            "header",
            "authorization",
            "cookie",
            "body",
            "output",
            "stdout",
            "stderr",
            "certificate",
            "pem",
        ];
        let mut sites = 0;
        for (module, source) in sources {
            for (start, _) in source
                .match_indices("debug!(")
                .chain(source.match_indices("trace!("))
            {
                let call = &source[start..];
                let end = call.find(");").expect("closed log macro");
                let call = call[..end].to_ascii_lowercase();
                for word in forbidden {
                    assert!(!call.contains(word), "{module}: `{word}` in {call}");
                }
                sites += 1;
            }
        }
        assert!(sites >= 10, "found only {sites} DEBUG call sites");
    }
}
