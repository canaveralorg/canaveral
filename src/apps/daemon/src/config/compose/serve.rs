//! The daemon's composition root.
//!
//! `Serve::run` resolves the settings without I/O, composes the components in
//! startup order and then runs them until shutdown.

use super::{
    drive_clock, enrol_bootstrap_host, open_store, ordinary_renewal, Paths, Settings, Signals,
};
use crate::{
    local,
    local_cli::{Failure, Output},
    local_status::{self, Monitor},
    node_enrolment, private_file,
};
use canaveral_domain::{ErrorCode, LossTimingProfile};
use canaveral_store::{replication::MAX_COMMAND_BYTES, SnapshotLimits, SqliteStore};
use canaverald::{
    control_features::OrdinaryRenewal, initialise_durable_with_loss_policy, serve_ports, ApiPorts,
    Bootstrap, BoundListener, CapabilityPorts, Diagnostics, Limits, ListenConfig, LossBootstrap,
};
use std::{
    env,
    fs::File,
    io::Read,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// Every serve setting after flags, file and platform defaults are merged.
pub(super) struct ResolvedServe {
    installed_join: bool,
    snapshot_limits: SnapshotLimits,
    acme_directory: canaverald::acme::Directory,
    acme_enabled: bool,
    acme_wrapping_key_file: PathBuf,
    control: bool,
    ordinary_renewal: OrdinaryRenewal,
    protected_host_failover: Option<bool>,
    renewal_freshness: Duration,
    loss_timing_profile: Option<PathBuf>,
    loss_timing_lab: bool,
    /// Read the measured-lab timing profile from the fixed guest path.
    lab_loss_timing_profile: bool,
    api_advertise: Option<SocketAddr>,
    host: bool,
    state: PathBuf,
    runtime: PathBuf,
    mesh: node_enrolment::mesh::Config,
    replication_bind: Option<SocketAddr>,
    renewal: u64,
    registry_imports: Option<PathBuf>,
    listen: ListenConfig,
    /// The control-role listener checks. They only apply once the daemon
    /// knows it is not a separate host member, so startup reports them at
    /// that point, after the API listener is bound.
    enrolment: Result<Enrolment, Failure>,
    installation_name: String,
    node_name: String,
}

struct Enrolment {
    address: Option<SocketAddr>,
    advertise: Option<SocketAddr>,
    certificate_seconds: u64,
}

impl ResolvedServe {
    /// Merges the flags over the configuration file and the platform paths
    /// and checks that the result is consistent. No I/O.
    pub(super) fn resolve(flags: Settings, file: Settings, paths: Paths) -> Result<Self, Failure> {
        let snapshot_limits = flags.snapshot_limits(&file);
        let acme_directory = flags.acme_directory(&file)?;
        let acme_enabled = flags
            .acme_accept_terms
            .or(file.acme_accept_terms)
            .unwrap_or(false);
        let control = flags.control.or(file.control).unwrap_or(true);
        let ordinary_renewal =
            ordinary_renewal(flags.ordinary_renewal.or(file.ordinary_renewal), control)?;
        let protected_host_failover = flags
            .protected_host_failover
            .or(file.protected_host_failover);
        let renewal_freshness = flags
            .renewal_freshness_seconds
            .or(file.renewal_freshness_seconds)
            .map_or(
                canaveral_store::replication::DEFAULT_RENEWAL_FRESHNESS,
                Duration::from_secs,
            );
        if renewal_freshness.is_zero()
            || renewal_freshness >= Duration::from_nanos(canaveral_domain::LEASE_DURATION_NS)
        {
            return Err(local(
                "renewal_freshness_seconds must be positive and below the lease duration",
            ));
        }
        if control {
            canaverald::control_proof::check_signing_encoding()
                .map_err(|_| local("control checkpoint encoding does not match the store"))?;
        }
        let api_advertise = flags.api_advertise.or(file.api_advertise);
        if api_advertise
            .is_some_and(|address| !control || address.port() == 0 || address.ip().is_unspecified())
        {
            return Err(local("advertised API address requires a control listener and a concrete address and port"));
        }
        let host = flags.host.or(file.host).unwrap_or(true);
        let state = flags.state_dir.or(file.state_dir).unwrap_or(paths.state);
        let runtime = flags
            .runtime_dir
            .or(file.runtime_dir)
            .or(paths.runtime)
            .unwrap_or_else(|| state.join("runtime"));
        let mesh = node_enrolment::mesh::Config {
            advertise: flags.mesh_advertise.or(file.mesh_advertise),
            listen_port: flags
                .mesh_listen_port
                .or(file.mesh_listen_port)
                .unwrap_or(51820),
            interface: flags
                .mesh_interface
                .or(file.mesh_interface)
                .unwrap_or_else(|| "cnvwg0".into()),
            socket: flags
                .mesh_socket
                .or(file.mesh_socket)
                .unwrap_or_else(|| runtime.join("mesh.sock")),
        };
        mesh.validate()?;
        let replication_bind = flags.replication_bind.or(file.replication_bind);
        let renewal = flags
            .node_renew_before_seconds
            .or(file.node_renew_before_seconds)
            .unwrap_or(node_enrolment::RENEW_BEFORE_SECONDS);
        if !(15..=86_400).contains(&renewal) {
            return Err(local("invalid node certificate renewal interval"));
        }
        let registry_imports = flags.registry_imports.or(file.registry_imports);
        let defaults = Limits::default();
        let listen = ListenConfig {
            bind: flags
                .bind
                .or(file.bind)
                .unwrap_or_else(|| ListenConfig::default().bind),
            certificate: flags.tls_cert.or(file.tls_cert),
            private_key: flags.tls_key.or(file.tls_key),
            origin: flags.origin.or(file.origin),
            limits: Limits {
                connections: flags
                    .max_connections
                    .or(file.max_connections)
                    .unwrap_or(defaults.connections),
                watch_streams: flags
                    .max_watch_streams
                    .or(file.max_watch_streams)
                    .unwrap_or(defaults.watch_streams),
                watches_per_principal: flags
                    .max_watches_per_principal
                    .or(file.max_watches_per_principal)
                    .unwrap_or(defaults.watches_per_principal),
                connections_per_prefix: flags
                    .max_connections_per_prefix
                    .or(file.max_connections_per_prefix)
                    .unwrap_or(defaults.connections_per_prefix),
                watch_ping_interval: flags
                    .watch_ping_seconds
                    .or(file.watch_ping_seconds)
                    .map_or(defaults.watch_ping_interval, std::time::Duration::from_secs),
                watch_missed_pongs: flags
                    .watch_missed_pongs
                    .or(file.watch_missed_pongs)
                    .unwrap_or(defaults.watch_missed_pongs),
                ..defaults
            },
        };
        let enrolment = Enrolment::resolve(
            control,
            flags.enrolment_bind.or(file.enrolment_bind),
            flags.enrolment_advertise.or(file.enrolment_advertise),
            flags
                .node_certificate_seconds
                .or(file.node_certificate_seconds)
                .unwrap_or(node_enrolment::CERTIFICATE_SECONDS),
        );
        let acme_wrapping_key_file = flags
            .acme_wrapping_key_file
            .or(file.acme_wrapping_key_file)
            .unwrap_or_else(|| state.join("hostname-wrapping-key"));
        let installation_name = flags
            .installation_name
            .or(file.installation_name)
            .unwrap_or_else(|| "Canaveral".into());
        let node_name = flags
            .node_name
            .or(file.node_name)
            .unwrap_or_else(|| "Local node".into());
        let loss_timing_lab = flags
            .loss_timing_lab
            .or(file.loss_timing_lab)
            .unwrap_or(false);
        if loss_timing_lab && !cfg!(feature = "lab-raft-faults") {
            return Err(local("lab_loss_timing_requires_lab_build"));
        }
        if loss_timing_lab && !control {
            return Err(local("lab_loss_timing_requires_replicated_control"));
        }
        // Lab capabilities come only from the installer-owned file, never a flag
        // or the environment, and never imply the bootstrap's lab timing mode.
        let lab_raft_cuts = file.lab_raft_cuts.unwrap_or(false);
        let lab_loss_timing_profile = file.lab_loss_timing_profile.unwrap_or(false);
        let loss_timing_profile = flags.loss_timing_profile.or(file.loss_timing_profile);
        if lab_raft_cuts || lab_loss_timing_profile {
            if !cfg!(feature = "lab-raft-faults") {
                return Err(local("lab_settings_require_lab_build"));
            }
            if !cfg!(target_os = "linux") {
                return Err(local("lab_settings_require_linux"));
            }
            if !control || replication_bind.is_none() {
                return Err(local("lab_settings_require_replicated_control"));
            }
        }
        if lab_loss_timing_profile && loss_timing_profile.is_some() {
            return Err(local(
                "lab_loss_timing_profile_conflicts_with_loss_timing_profile",
            ));
        }
        Ok(Self {
            installed_join: file.installed_join,
            snapshot_limits,
            acme_directory,
            acme_enabled,
            acme_wrapping_key_file,
            control,
            ordinary_renewal,
            protected_host_failover,
            renewal_freshness,
            loss_timing_profile,
            loss_timing_lab,
            lab_loss_timing_profile,
            api_advertise,
            host,
            state,
            runtime,
            mesh,
            replication_bind,
            renewal,
            registry_imports,
            listen,
            enrolment,
            installation_name,
            node_name,
        })
    }
}

pub(super) async fn stage_join(resolved: ResolvedServe) -> Result<(), Failure> {
    let ResolvedServe {
        installed_join,
        state,
        control,
        replication_bind,
        ..
    } = resolved;
    if !installed_join {
        return Err(local(
            "join staging requires the managed joining configuration",
        ));
    }
    let _state_lock = node_enrolment::lock_state(&state)?;
    let member = installed_member(&state, control, replication_bind)?;
    if control {
        node_enrolment::BootstrapReplica::prepare_learner(
            &state,
            &local_status::store_path(&state)?,
            replication_bind,
            member,
        )
        .await?;
    }
    Ok(())
}

fn installed_member(
    state: &std::path::Path,
    control: bool,
    replication_bind: Option<SocketAddr>,
) -> Result<node_enrolment::MemberState, Failure> {
    if node_enrolment::BootstrapReplica::is_first_voter(state)?
        || control != replication_bind.is_some()
        || (!control && node_enrolment::BootstrapReplica::has_provision(state)?)
    {
        return Err(local(
            "joining configuration does not match local role or state",
        ));
    }
    let member = node_enrolment::MemberState::read(state)?
        .ok_or_else(|| local("installed joining service requires enrolment"))?;
    member.require_active()?;
    Ok(member)
}

impl Enrolment {
    fn resolve(
        control: bool,
        address: Option<SocketAddr>,
        advertise: Option<SocketAddr>,
        certificate_seconds: u64,
    ) -> Result<Self, Failure> {
        if address.is_some() && !control {
            return Err(local("the enrolment listener requires the control role"));
        }
        if advertise.is_some_and(|advertise| {
            address.is_none() || advertise.ip().is_unspecified() || advertise.port() == 0
        }) {
            return Err(local(
                "advertised enrolment requires a listener and a concrete address and port",
            ));
        }
        if !(60..=86_400).contains(&certificate_seconds) {
            return Err(local("invalid node certificate lifetime"));
        }
        Ok(Self {
            address,
            advertise,
            certificate_seconds,
        })
    }
}

/// The components of one daemon process, built in startup order.
pub(super) enum Composition {
    /// An enrolled host member without a local control replica.
    Member(Box<Member>),
    /// The control role, optionally with the local host role.
    Control(Box<Control>),
}

pub(super) struct Member {
    _state_lock: File,
    member: node_enrolment::MemberState,
    state: PathBuf,
    runtime: PathBuf,
    renewal: u64,
    mesh: node_enrolment::mesh::Config,
    monitor: Monitor,
    signals: Signals,
}

pub(super) struct Control {
    state_lock: File,
    signals: Signals,
    acme_directory: canaverald::acme::Directory,
    acme_enabled: bool,
    acme_wrapping_key_file: PathBuf,
    control: bool,
    ordinary_renewal: OrdinaryRenewal,
    protected_host_failover: Option<bool>,
    loss_timing_profile: Option<LossTimingProfile>,
    loss_timing_lab: bool,
    lab_loss_timing_profile: bool,
    host: bool,
    state: PathBuf,
    runtime: PathBuf,
    mesh: node_enrolment::mesh::Config,
    renewal: u64,
    installation_name: String,
    node_name: String,
    certificate_seconds: u64,
    imports: Option<crate::remote_placement::ImportCatalogue>,
    listener: Option<BoundListener>,
    change_signal: Option<canaverald::ChangeSignal>,
    monitor: Monitor,
    replica: Option<node_enrolment::BootstrapReplica>,
    enrolment: node_enrolment::Listener,
    local_enrolment_address: Option<SocketAddr>,
    store: Arc<SqliteStore>,
    replication: Option<node_enrolment::ReplicaTransport>,
}

/// Opens the state and the store and builds the components in startup order.
pub(super) async fn compose(
    resolved: ResolvedServe,
    signals: Signals,
) -> Result<Composition, Failure> {
    let ResolvedServe {
        installed_join,
        snapshot_limits,
        acme_directory,
        acme_enabled,
        acme_wrapping_key_file,
        control,
        ordinary_renewal,
        protected_host_failover,
        renewal_freshness,
        loss_timing_profile,
        loss_timing_lab,
        lab_loss_timing_profile,
        api_advertise,
        host,
        state,
        runtime,
        mesh,
        replication_bind,
        renewal,
        registry_imports,
        listen,
        enrolment,
        installation_name,
        node_name,
    } = resolved;
    let state_lock = node_enrolment::lock_state(&state)?;
    let member = if installed_join {
        Some(installed_member(&state, control, replication_bind)?)
    } else if node_enrolment::BootstrapReplica::is_first_voter(&state)? {
        None
    } else {
        node_enrolment::MemberState::read(&state)?
    };
    let learner = if let Some(member) = member {
        let provisioned = node_enrolment::BootstrapReplica::has_provision(&state)?;
        if replication_bind.is_none() && !provisioned {
            if ordinary_renewal.enabled() {
                return Err(local("ordinary_renewal_requires_replicated_store"));
            }
            let monitor = Monitor::start(&state, &runtime, false)?;
            return Ok(Composition::Member(Box::new(Member {
                _state_lock: state_lock,
                member,
                state,
                runtime,
                renewal,
                mesh,
                monitor,
                signals,
            })));
        }
        if ordinary_renewal.enabled() && !provisioned {
            return Err(local("ordinary_renewal_requires_stable_voter"));
        }
        Some(member)
    } else {
        None
    };
    if !control {
        return Err(local("a host-only daemon must enrol before starting"));
    }
    let imports = registry_imports
        .map(|path| crate::remote_placement::ImportCatalogue::open(&path, &state))
        .transpose()?;
    let listener = if control {
        Some(
            BoundListener::bind(listen)
                .await
                .map_err(|error| Failure::Startup(error.to_string()))?,
        )
    } else {
        None
    };
    let change_signal = listener.as_ref().map(BoundListener::change_signal);
    let Enrolment {
        address: enrolment_address,
        advertise: enrolment_advertise,
        certificate_seconds,
    } = enrolment?;
    private_file::private_dir(&runtime).map_err(|_| local("could not create runtime directory"))?;
    let monitor = Monitor::start(&state, &runtime, installed_join)?;
    let database = local_status::store_path(&state)?;
    let mut replica = if let Some(member) = learner {
        Some(
            node_enrolment::BootstrapReplica::prepare_learner(
                &state,
                &database,
                replication_bind,
                member,
            )
            .await?,
        )
    } else {
        node_enrolment::BootstrapReplica::prepare(&state, &database, replication_bind)?
    };
    if loss_timing_lab && replica.is_none() {
        return Err(local("lab_loss_timing_requires_replicated_control"));
    }
    if ordinary_renewal.enabled() && replica.is_none() {
        return Err(local("ordinary_renewal_requires_replicated_store"));
    }
    let enrolment_bind = match &replica {
        Some(replica) => replica.enrolment_bind(enrolment_address, enrolment_advertise)?,
        None => enrolment_address,
    };
    let mut enrolment = node_enrolment::Listener::new(enrolment_bind);
    enrolment.set_wrapping_key_file(Some(acme_wrapping_key_file.clone()));
    enrolment.bind().await;
    let local_enrolment_address = enrolment.bound_address().and_then(|bound| {
        enrolment_advertise.or_else(|| (!bound.ip().is_unspecified()).then_some(bound))
    });
    if ordinary_renewal.enabled() && enrolment.bound_address().is_none() {
        return Err(local("ordinary_renewal_requires_enrolment_listener"));
    }
    let (store, replication) = match &mut replica {
        Some(replica) => {
            replica.set_ordinary_renewal(ordinary_renewal, renewal_freshness);
            let enrolment_endpoints =
                replica.record_enrolment(&state, enrolment.bound_address(), enrolment_advertise)?;
            let (store, transport) = replica
                .open(
                    &state,
                    &database,
                    snapshot_limits,
                    certificate_seconds,
                    enrolment_endpoints,
                    api_advertise.or_else(|| {
                        listener
                            .as_ref()
                            .and_then(|listener| listener.local_addr().ok())
                            .filter(|address| !address.ip().is_unspecified())
                    }),
                )
                .await?;
            (store, Some(transport))
        }
        None => (open_store(&state, snapshot_limits).await?, None),
    };
    if replication.is_some() {
        enrolment.set_replicated();
    }
    let loss_timing_profile = loss_timing_profile
        .map(|path| {
            if !control || replication.is_none() {
                return Err(local("loss_timing_profile_requires_replicated_control"));
            }
            let mut bytes = Vec::new();
            File::open(path)
                .and_then(|file| {
                    file.take(MAX_COMMAND_BYTES as u64 + 1)
                        .read_to_end(&mut bytes)
                })
                .map_err(|_| local("loss_timing_profile_unreadable"))?;
            if bytes.len() > MAX_COMMAND_BYTES {
                return Err(local("loss_timing_profile_too_large"));
            }
            let profile: LossTimingProfile =
                serde_json::from_slice(&bytes).map_err(|_| local("loss_timing_profile_invalid"))?;
            if !profile.valid() {
                return Err(local("loss_timing_profile_invalid"));
            }
            Ok(profile)
        })
        .transpose()?;
    // Resolution refused a configured profile path alongside the lab profile.
    let loss_timing_profile = match (lab_loss_timing_profile, &replica) {
        (false, _) => loss_timing_profile,
        (true, Some(replica)) if replication.is_some() => {
            let profile = super::lab_profile::read(
                &super::lab_profile::Source::guest(),
                replica.installation_id(),
            )?;
            match &profile {
                Some(profile) => tracing::info!(
                    condition = "lab_loss_timing_profile_loaded",
                    version = profile.version,
                    digest = %node_enrolment::loss_detector::digest(profile),
                ),
                None => tracing::info!(condition = "lab_loss_timing_profile_absent"),
            }
            profile
        }
        (true, _) => return Err(local("lab_settings_require_replicated_control")),
    };
    Ok(Composition::Control(Box::new(Control {
        state_lock,
        signals,
        acme_directory,
        acme_enabled,
        acme_wrapping_key_file,
        control,
        ordinary_renewal,
        protected_host_failover,
        loss_timing_profile,
        loss_timing_lab,
        lab_loss_timing_profile,
        host,
        state,
        runtime,
        mesh,
        renewal,
        installation_name,
        node_name,
        certificate_seconds,
        imports,
        listener,
        change_signal,
        monitor,
        replica,
        enrolment,
        local_enrolment_address,
        store: Arc::new(store),
        replication,
    })))
}

/// How the daemon was started, for what it reports while it runs.
pub(super) struct Launch {
    pub(super) started: Instant,
    pub(super) output: Output,
    pub(super) system: bool,
}

/// Starts the listeners and tasks and waits for shutdown.
pub(super) async fn run(composition: Composition, launch: Launch) -> Result<(), Failure> {
    match composition {
        Composition::Member(member) => run_member(*member).await,
        // Boxed: the control role future is too deep to lay out inline.
        Composition::Control(control) => Box::pin(run_control(*control, launch)).await,
    }
}

async fn run_member(role: Member) -> Result<(), Failure> {
    let Member {
        _state_lock,
        member,
        state,
        runtime,
        renewal,
        mesh,
        monitor,
        signals,
    } = role;
    tokio::select! {
        result = node_enrolment::run_member(member, &state, &runtime, renewal, mesh.member(), Default::default(), signals.wait()) => result,
        _ = monitor.run_member() => Err(local("local status monitor stopped")),
    }
}

async fn run_control(role: Control, launch: Launch) -> Result<(), Failure> {
    let Control {
        state_lock: _state_lock,
        signals,
        acme_directory,
        acme_enabled,
        acme_wrapping_key_file,
        control,
        ordinary_renewal,
        protected_host_failover,
        loss_timing_profile,
        loss_timing_lab,
        lab_loss_timing_profile,
        host,
        state,
        runtime,
        mesh,
        renewal,
        installation_name,
        node_name,
        certificate_seconds,
        imports,
        listener,
        change_signal,
        monitor,
        mut replica,
        mut enrolment,
        local_enrolment_address,
        store,
        replication,
    } = role;
    let Launch {
        started,
        output,
        system,
    } = launch;
    let result = async {
        let path = state.join("operator-setup.token");
        let reopened = replica
            .as_ref()
            .and_then(node_enrolment::BootstrapReplica::reopened_identity);
        let bootstrap = if let Some(node) = reopened {
            Bootstrap {
                node,
                setup_credential: None,
            }
        } else {
            let failover = protected_host_failover.unwrap_or_default();
            initialise_durable_with_loss_policy(
                &store,
                &state,
                &installation_name,
                &node_name,
                host,
                LossBootstrap { lab_timing: loss_timing_lab, failover },
                |credential| {
                    if failover && (replication.is_none() || !ordinary_renewal.enabled()) {
                        tracing::error!("protected host failover bootstrap requires replicated ordinary renewal");
                        return Err(ErrorCode::InvalidRequest);
                    }
                    private_file::write_durable(&path, credential.as_bytes(), true).map_err(|_| {
                        tracing::error!("could not write the operator setup credential file");
                        ErrorCode::Internal
                    })
                },
            )
            .await
            .map_err(Failure::Api)?
        };
        if let Some(requested) = protected_host_failover {
            let committed = store.protected_host_failover().await
                .map_err(|_| local("protected_host_failover_unavailable"))?;
            if requested != committed {
                tracing::warn!(condition = "protected_host_failover_setting_ignored",
                    requested, committed, "protected host failover was set at installation bootstrap");
            }
        }
        if loss_timing_lab && !store.lab_loss_timing().await.map_err(|_| local("lab_loss_timing_unavailable"))? {
            return Err(local("lab_loss_timing_requires_lab_bootstrap"));
        }
        if let Some(replica) = &mut replica {
            replica
                .publish(&state, &store, change_signal.as_ref())
                .await?;
        }
        if ordinary_renewal.enabled() {
            if replica.as_ref().is_some_and(|replica| !replica.is_bootstrap()) {
                enrolment.prepare_joined_renewal(&store, ordinary_renewal).await?;
            } else {
                enrolment.enable_ordinary_renewal(&store, ordinary_renewal).await?;
            }
        }
        let first_host = replica.as_ref().filter(|replica| {
            replica.is_bootstrap()
                && host
                && ordinary_renewal.enabled()
                && env::var_os("CANAVERAL_HOST_EXECUTOR_QUEUE").is_some()
        });
        let member_mesh = first_host.map(|_| {
            let member_mesh = mesh.clone().member();
            enrolment.set_local_placement_probe(member_mesh.probe.clone());
            member_mesh
        });
        let (stop_enrolment, stop_receiver) = tokio::sync::watch::channel(());
        #[cfg(target_os = "linux")]
        let volumes = {
            let stop = stop_receiver.clone();
            async {
                if control && host {
                    bootstrap.node.run_local_volumes(
                        Arc::clone(&store),
                        &state,
                        change_signal.clone(),
                        stop,
                    ).await;
                }
            }
        };
        #[cfg(not(target_os = "linux"))]
        let volumes = std::future::ready(());
        let output_relay = Arc::clone(&enrolment.output);
        let transport = node_enrolment::listen(
            enrolment,
            Arc::clone(&store),
            &state,
            control,
            certificate_seconds,
            change_signal.clone(),
            stop_receiver,
        );
        if !system && bootstrap.setup_credential.is_some() {
            match output {
                Output::Json => {
                    println!("{}", serde_json::json!({"setupCredentialFile": path}))
                }
                Output::Text => println!("Operator setup credential file: {}", path.display()),
            }
        }

        let inventory = async {
            if host && first_host.is_none() {
                bootstrap
                    .node
                    .report(&*store, &state, change_signal.clone())
                    .await;
                return Err(local("host role stopped"));
            }
            std::future::pending::<Result<(), Failure>>().await
        };
        let control_plane = async {
            if let Some(listener) = listener {
                let address = listener
                    .local_addr()
                    .map_err(|_| local("could not read listener address"))?;
                tracing::info!(%address, "control role listening");
                let mut diagnostics =
                    Diagnostics::sqlite(&store, host, started, bootstrap.node.actor().incarnation);
                diagnostics.enrolment_address = local_enrolment_address;
                diagnostics.output = Some(output_relay);
                diagnostics.acme_directory = acme_directory;
                if replication.is_some() {
                    let directory = state.clone();
                    diagnostics =
                        diagnostics.with_replication(Arc::new(move |store, id, request| {
                            let directory = directory.clone();
                            Box::pin(async move {
                                canaverald::control_membership::execute(
                                    store,
                                    id,
                                    request,
                                    async |position| {
                                        node_enrolment::BootstrapReplica::collect_checkpoint(
                                            store, &directory, position,
                                        )
                                        .await
                                    },
                                )
                                .await
                            })
                        }));
                }
                let ports = ApiPorts {
                    store: Arc::clone(&store),
                    diagnostics: Some(diagnostics),
                    // No production TargetConnector exists yet, so capability
                    // calls are refused. The gap is named here, in the
                    // composition root, until one is bound.
                    capabilities: CapabilityPorts::Refusing,
                };
                serve_ports(listener, ports, signals.wait())
                    .await
                .map_err(|_| local("control role stopped"))?;
            } else {
                signals.wait().await;
            }
            Ok(())
        };
        let run = async {
            let mesh_and_host = async {
                let control_mesh = || {
                    node_enrolment::run_local_mesh(
                        &store,
                        &state,
                        &runtime,
                        mesh.clone(),
                        replication.is_some(),
                        change_signal.as_ref(),
                    )
                };
                if let Some((replica, member_mesh)) = first_host.zip(member_mesh) {
                    let enrolling =
                        enrol_bootstrap_host(async || replica.host_member(&state, &store).await);
                    tokio::pin!(enrolling);
                    let member = tokio::select! {
                        result = &mut enrolling => result,
                        () = control_mesh() => {
                            tracing::error!(condition = "local_mesh_stopped", "local mesh supervision stopped");
                            enrolling.await
                        }
                    };
                    match member {
                        Ok(member) => {
                            let result = node_enrolment::run_member(
                                member,
                                &state,
                                &runtime,
                                renewal,
                                member_mesh,
                                Default::default(),
                                std::future::pending(),
                            )
                            .await;
                            tracing::error!(
                                condition = "bootstrap_host_role_stopped",
                                error = ?result.err(),
                                "first voter host role stopped",
                            );
                        }
                        Err(error) => {
                            tracing::error!(
                                condition = "bootstrap_host_enrolment_stopped", %error,
                                "first voter host enrolment stopped",
                            );
                            drop(member_mesh);
                        }
                    }
                    if let Err(error) = node_enrolment::mesh::clear_status(&runtime) {
                        tracing::warn!(%error, "could not clear the stopped mesh status");
                    }
                }
                control_mesh().await;
                if first_host.is_none() {
                    return Err(local("local mesh supervision stopped"));
                }
                tracing::error!(
                    condition = "local_mesh_stopped",
                    "local mesh supervision stopped"
                );
                std::future::pending::<Result<(), Failure>>().await
            };
            let replica_transport = async {
                if let (Some(transport), Some(replica)) = (&replication, &replica) {
                    transport
                        .refresh(&store, replica, change_signal.as_ref())
                        .await;
                }
                std::future::pending::<()>().await;
            };
            let result = tokio::select! {
                _ = monitor.run(&store, Some(path.as_path()), replication.is_some(), ordinary_renewal.enabled()) => Err(local("local status monitor stopped")),
                result = control_plane => result,
                result = inventory => result,
                _ = replica_transport => Err(local("replication trust refresh stopped")),
                _ = crate::remote_placement::run(&store, bootstrap.node.actor(), replication.is_some(), imports, change_signal.as_ref()), if control => Err(local("remote placement controller stopped")),
                result = mesh_and_host => result,
                () = canaverald::acme::run_hostname_orders(&store, acme_directory,
                    || private_file::hostname_wrapping_key(&acme_wrapping_key_file)),
                    if control && replication.is_some() && acme_enabled => Err(local("hostname order worker stopped")),
                () = crate::remote_placement::activate_vm_dispatch(&store),
                    if control && replication.is_some() && ordinary_renewal.enabled() => Err(local("protected VM dispatch activation stopped")),
                () = node_enrolment::loss_detector::run(&store, loss_timing_profile.as_ref(), ordinary_renewal.enabled(), lab_loss_timing_profile),
                    if control && replication.is_some() => Err(local("protected host detector stopped")),
                () = drive_clock(&store, replication.is_some(), change_signal.as_ref()), if control => Err(local("clock driver stopped")),
            };
            let _ = stop_enrolment.send(());
            result
        };
        let (result, (), ()) = tokio::join!(run, transport, volumes);
        result
    }
    .await;

    let close = Arc::try_unwrap(store)
        .map_err(|_| local("control role still holds the store"))?
        .shutdown()
        .await
        .map_err(|_| local("could not close the durable store"));
    result.and(close)
}

#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
#[path = "ingress_trial.rs"]
mod ingress_trial;

#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
#[path = "proof10_trial.rs"]
mod proof10_trial;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn paths() -> Paths {
        Paths {
            config: PathBuf::from("/nonexistent/config.json"),
            state: PathBuf::from("/nonexistent/state"),
            runtime: None,
        }
    }

    fn resolve(flags: Settings, file: Settings) -> Result<ResolvedServe, Failure> {
        ResolvedServe::resolve(flags, file, paths())
    }

    fn message(result: Result<impl Sized, Failure>) -> String {
        match result {
            Ok(_) => panic!("the settings resolved"),
            Err(error) => error.to_string(),
        }
    }

    fn address(text: &str) -> Option<SocketAddr> {
        Some(text.parse().unwrap())
    }

    #[test]
    fn resolve_merges_flags_over_the_file_and_platform_defaults() {
        let file = Settings {
            control: Some(false),
            host: Some(false),
            node_name: Some("file".into()),
            mesh_listen_port: Some(51_830),
            ..Settings::default()
        };
        let flags = Settings {
            control: Some(true),
            node_name: Some("flag".into()),
            ..Settings::default()
        };
        let resolved = resolve(flags, file).unwrap();
        assert!(resolved.control);
        assert!(!resolved.host);
        assert_eq!(resolved.node_name, "flag");
        assert_eq!(resolved.installation_name, "Canaveral");
        assert_eq!(resolved.state, PathBuf::from("/nonexistent/state"));
        assert_eq!(
            resolved.runtime,
            PathBuf::from("/nonexistent/state/runtime")
        );
        assert_eq!(
            resolved.mesh.socket,
            PathBuf::from("/nonexistent/state/runtime/mesh.sock")
        );
        assert_eq!(resolved.mesh.listen_port, 51_830);
        assert_eq!(
            resolved.acme_wrapping_key_file,
            PathBuf::from("/nonexistent/state/hostname-wrapping-key")
        );
        assert!(!resolved.ordinary_renewal.enabled());
        assert_eq!(resolved.protected_host_failover, None);
        assert_eq!(resolved.renewal_freshness, Duration::from_secs(5));
        assert!(resolved.enrolment.is_ok());
    }

    #[test]
    fn resolve_reports_every_inconsistent_setting() {
        let cases: Vec<(Settings, &str)> = vec![
            (
                Settings {
                    acme_directory: Some("https://example.com/directory".into()),
                    ..Settings::default()
                },
                "acme_directory must select the Let's Encrypt production or staging directory",
            ),
            (
                Settings {
                    control: Some(false),
                    ordinary_renewal: Some(true),
                    ..Settings::default()
                },
                "ordinary_renewal_requires_control",
            ),
            (
                Settings {
                    renewal_freshness_seconds: Some(0),
                    ..Settings::default()
                },
                "renewal_freshness_seconds must be positive and below the lease duration",
            ),
            (
                Settings {
                    renewal_freshness_seconds: Some(90),
                    ..Settings::default()
                },
                "renewal_freshness_seconds must be positive and below the lease duration",
            ),
            (
                Settings {
                    control: Some(false),
                    api_advertise: address("192.0.2.1:8443"),
                    ..Settings::default()
                },
                "advertised API address requires a control listener and a concrete address and port",
            ),
            (
                Settings {
                    api_advertise: address("192.0.2.1:0"),
                    ..Settings::default()
                },
                "advertised API address requires a control listener and a concrete address and port",
            ),
            (
                Settings {
                    api_advertise: address("0.0.0.0:8443"),
                    ..Settings::default()
                },
                "advertised API address requires a control listener and a concrete address and port",
            ),
            (
                Settings {
                    mesh_listen_port: Some(0),
                    ..Settings::default()
                },
                "invalid mesh listener configuration",
            ),
            (
                Settings {
                    node_renew_before_seconds: Some(14),
                    ..Settings::default()
                },
                "invalid node certificate renewal interval",
            ),
            (
                Settings {
                    node_renew_before_seconds: Some(86_401),
                    ..Settings::default()
                },
                "invalid node certificate renewal interval",
            ),
        ];
        for (flags, expected) in cases {
            let error = resolve(flags, Settings::default()).err().unwrap();
            assert_eq!(error.to_string(), expected);
            assert_eq!(error.exit_code(), 2);
        }
    }

    #[test]
    fn lab_settings_come_only_from_the_file_of_a_linux_lab_control_replica() {
        let replicated = || Settings {
            replication_bind: address("192.0.2.10:8081"),
            ..Settings::default()
        };
        // No flag or environment variable sets either lab capability.
        let parsed = <Settings as clap::FromArgMatches>::from_arg_matches(
            &<Settings as clap::Args>::augment_args(clap::Command::new("serve"))
                .try_get_matches_from(["serve"])
                .unwrap(),
        )
        .unwrap();
        assert!(parsed.lab_raft_cuts.is_none() && parsed.lab_loss_timing_profile.is_none());
        let file: Settings = serde_json::from_value(serde_json::json!({
            "replication_bind": "192.0.2.10:8081",
            "lab_raft_cuts": true,
            "lab_loss_timing_profile": true,
        }))
        .unwrap();
        let lab = cfg!(all(feature = "lab-raft-faults", target_os = "linux"));
        match resolve(Settings::default(), file) {
            // The lab profile does not turn on the bootstrap's lab timing mode.
            Ok(resolved) => {
                assert!(lab);
                assert!(resolved.lab_loss_timing_profile && !resolved.loss_timing_lab);
            }
            Err(error) => {
                assert!(!lab);
                let expected = if cfg!(feature = "lab-raft-faults") {
                    "lab_settings_require_linux"
                } else {
                    "lab_settings_require_lab_build"
                };
                assert_eq!(error.to_string(), expected);
            }
        }
        for (file, expected) in [
            (
                Settings {
                    lab_raft_cuts: Some(true),
                    ..Settings::default()
                },
                "lab_settings_require_replicated_control",
            ),
            (
                Settings {
                    control: Some(false),
                    lab_loss_timing_profile: Some(true),
                    ..replicated()
                },
                "lab_settings_require_replicated_control",
            ),
            (
                Settings {
                    lab_loss_timing_profile: Some(true),
                    loss_timing_profile: Some(PathBuf::from("/nonexistent/profile.json")),
                    ..replicated()
                },
                "lab_loss_timing_profile_conflicts_with_loss_timing_profile",
            ),
        ] {
            let expected = if !cfg!(feature = "lab-raft-faults") {
                "lab_settings_require_lab_build"
            } else if !cfg!(target_os = "linux") {
                "lab_settings_require_linux"
            } else {
                expected
            };
            assert_eq!(message(resolve(Settings::default(), file)), expected);
        }
        // Explicit false is the ordinary deployment in every build.
        let off = Settings {
            lab_raft_cuts: Some(false),
            lab_loss_timing_profile: Some(false),
            ..Settings::default()
        };
        assert!(
            !resolve(Settings::default(), off)
                .unwrap()
                .lab_loss_timing_profile
        );
    }

    #[test]
    fn resolve_defers_the_control_listener_checks() {
        let cases: Vec<(Settings, &str)> = vec![
            (
                Settings {
                    control: Some(false),
                    enrolment_bind: address("127.0.0.1:9443"),
                    ..Settings::default()
                },
                "the enrolment listener requires the control role",
            ),
            (
                Settings {
                    enrolment_advertise: address("192.0.2.1:9443"),
                    ..Settings::default()
                },
                "advertised enrolment requires a listener and a concrete address and port",
            ),
            (
                Settings {
                    enrolment_bind: address("0.0.0.0:9443"),
                    enrolment_advertise: address("0.0.0.0:9443"),
                    ..Settings::default()
                },
                "advertised enrolment requires a listener and a concrete address and port",
            ),
            (
                Settings {
                    enrolment_bind: address("0.0.0.0:9443"),
                    enrolment_advertise: address("192.0.2.1:0"),
                    ..Settings::default()
                },
                "advertised enrolment requires a listener and a concrete address and port",
            ),
            (
                Settings {
                    node_certificate_seconds: Some(59),
                    ..Settings::default()
                },
                "invalid node certificate lifetime",
            ),
            (
                Settings {
                    node_certificate_seconds: Some(86_401),
                    ..Settings::default()
                },
                "invalid node certificate lifetime",
            ),
        ];
        for (flags, expected) in cases {
            // A host member never reaches these checks, so they do not fail
            // the resolution itself.
            let resolved = resolve(flags, Settings::default()).unwrap();
            assert_eq!(message(resolved.enrolment), expected);
        }
        let resolved = resolve(
            Settings {
                enrolment_bind: address("0.0.0.0:9443"),
                enrolment_advertise: address("192.0.2.1:9443"),
                node_certificate_seconds: Some(600),
                ..Settings::default()
            },
            Settings::default(),
        )
        .unwrap();
        let enrolment = resolved.enrolment.ok().unwrap();
        assert_eq!(enrolment.address, address("0.0.0.0:9443"));
        assert_eq!(enrolment.advertise, address("192.0.2.1:9443"));
        assert_eq!(enrolment.certificate_seconds, 600);
    }
}
