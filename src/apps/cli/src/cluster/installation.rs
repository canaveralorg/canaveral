//! The installation's settings, the signed-in account and placement
//! explanations for a hypothetical workload.

use super::{Api, Failure};
use canaveral_sdk::{
    types::HostRoleV1, Body, ExplainPlacementBucket, ExplainPlacementOptions,
    ExplainPlacementWorkloadKind,
};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Installation {
    Show,
    /// Rename the installation, as an operator.
    Rename {
        name: String,
        #[arg(long)]
        version: u64,
    },
}

#[derive(Subcommand)]
pub(super) enum Account {
    /// Change the signed-in account's display name.
    Rename {
        display_name: String,
        #[arg(long)]
        version: u64,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Role {
    Vm,
    Container,
    MobileDevice,
    Browser,
    Model,
    Volume,
    Bucket,
    Database,
    Share,
    Ingress,
    Relay,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Bucket {
    Permanent,
    Ephemeral,
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub(super) enum WorkloadKind {
    General,
    MacosGuest,
    IosSimulator,
    WindowsGuest,
    IsolatedService,
}

/// The value as clap and the API both spell it.
fn spelling(value: impl ValueEnum) -> String {
    let value = value.to_possible_value().expect("every value has a name");
    value.get_name().to_owned()
}

/// The workload whose placement the operator asks about.
#[derive(Args)]
pub(super) struct Placement {
    /// The CPU architecture, such as aarch64 or x86_64.
    #[arg(long)]
    architecture: String,
    /// The host role the workload needs.
    #[arg(long, value_enum)]
    role: Role,
    #[arg(long, value_enum)]
    bucket: Bucket,
    #[arg(long)]
    cpu_millicores: u64,
    #[arg(long)]
    memory_bytes: u64,
    #[arg(long, default_value_t = 0)]
    disk_bytes: u64,
    #[arg(long, default_value_t = 0)]
    gpu_memory_bytes: u64,
    #[arg(long)]
    organisation: Option<Uuid>,
    #[arg(long, value_enum)]
    workload_kind: Option<WorkloadKind>,
    #[arg(long)]
    preemptible: bool,
    /// Simulate an eligible permanent failover.
    #[arg(long)]
    failover: bool,
    #[arg(long)]
    required_node: Option<Uuid>,
    #[arg(long = "excluded-node")]
    excluded_nodes: Vec<Uuid>,
}

impl Installation {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        match self {
            Self::Show => api.send(client.get_installation()).await,
            Self::Rename { name, version } => {
                let body = Body::raw(json!({ "name": name }));
                api.send(client.edit_installation(version, body)).await
            }
        }
    }
}

impl Account {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let Self::Rename {
            display_name,
            version,
        } = self;
        let body = Body::raw(json!({ "displayName": display_name }));
        api.send(api.client.edit_me(version, body)).await
    }
}

impl Placement {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let options = ExplainPlacementOptions {
            architecture: self.architecture,
            role: HostRoleV1::from(spelling(self.role).as_str()),
            bucket: ExplainPlacementBucket::from(spelling(self.bucket).as_str()),
            cpu_millicores: self.cpu_millicores,
            memory_bytes: self.memory_bytes,
            disk_bytes: self.disk_bytes,
            gpu_memory_bytes: self.gpu_memory_bytes,
            organisation_id: self.organisation,
            workload_kind: self
                .workload_kind
                .map(|kind| ExplainPlacementWorkloadKind::from(spelling(kind).as_str())),
            preemptible: self.preemptible.then_some(true),
            failover: self.failover.then_some(true),
            required_node: self.required_node,
            excluded_nodes: self.excluded_nodes,
        };
        api.send(api.client.explain_placement(options)).await
    }
}
