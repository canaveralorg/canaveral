//! The installation's settings, the signed-in account and placement
//! explanations for a hypothetical workload.

use super::{Api, Failure};
use canaveral_sdk::{
    types::HostRoleV1, Body, ExplainPlacementBucket, ExplainPlacementOptions,
    ExplainPlacementWorkloadKind,
};
use clap::{Args, Subcommand};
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

/// The workload whose placement the operator asks about.
#[derive(Args)]
pub(super) struct Placement {
    #[arg(long)]
    architecture: String,
    /// The host role the workload needs, such as vm or container.
    #[arg(long)]
    role: String,
    /// permanent or ephemeral.
    #[arg(long)]
    bucket: String,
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
    /// general, macos_guest, ios_simulator, windows_guest or isolated_service.
    #[arg(long)]
    workload_kind: Option<String>,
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
            role: HostRoleV1::from(self.role.as_str()),
            bucket: ExplainPlacementBucket::from(self.bucket.as_str()),
            cpu_millicores: self.cpu_millicores,
            memory_bytes: self.memory_bytes,
            disk_bytes: self.disk_bytes,
            gpu_memory_bytes: self.gpu_memory_bytes,
            organisation_id: self.organisation,
            workload_kind: self
                .workload_kind
                .as_deref()
                .map(ExplainPlacementWorkloadKind::from),
            preemptible: self.preemptible.then_some(true),
            failover: self.failover.then_some(true),
            required_node: self.required_node,
            excluded_nodes: self.excluded_nodes,
        };
        api.send(api.client.explain_placement(options)).await
    }
}
