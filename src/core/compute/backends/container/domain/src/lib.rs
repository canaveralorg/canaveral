#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Container: the Container owner's spec contract. A service is a set of
//! containers, their ports, health checks and process overrides, the images
//! pinned for one generation, and the endpoints and probe reports its replicas
//! publish.

use canaveral_domain_cluster::{
    HostPlatform, HostRole, Node, NodeState, NodeTenancy, PermanentWork, Resources,
};
use canaveral_domain_foundation::{
    architecture, attachment_ids, label, Cursor, ErrorCode, Fingerprint, ImageRef, ProjectScope,
    SecretRef, Timestamp, Version, CLOCK_TICK_CAP,
};

mod readiness;
mod remote;
mod visit;

pub use readiness::{healthy, probe_check, running, valid_until, Health};
pub use remote::{PlacementTime, RemoteProgress, RemoteRefusal, RemoteResult};
pub use visit::{plan_visit, slot_withdrawing, ServiceSlot, VisitAction, VisitPlacement};

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const MAX_SERVICE_REPLICAS: u16 = 32;
pub const MAX_SERVICE_CONTAINERS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartPolicy {
    Always,
    OnFailure,
    Never,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicePort {
    pub name: String,
    pub port: u16,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
    pub port: String,
    pub interval_seconds: u16,
    pub timeout_seconds: u16,
    pub failure_threshold: u8,
    #[serde(default = "probe_success_threshold")]
    pub success_threshold: u8,
}

const fn probe_success_threshold() -> u8 {
    2
}

pub const SERVICE_OBSERVATION_STALE_SECONDS: Timestamp = 15;

/// What a consumer of a service endpoint page subtracts from
/// `valid_until - clock` before it treats the row as current on its own
/// monotonic clock. After the read, the committed clock can still charge one
/// in-flight tick and one accumulated interval, each at most
/// [`CLOCK_TICK_CAP`] seconds, plus under one second that whole-second
/// ticks carry. A consumer that stops this much earlier never outlives the
/// moment control withdraws the row by time.
pub const SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS: Timestamp = 1 + 2 * CLOCK_TICK_CAP as Timestamp;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceProbeReport {
    pub version: u8,
    pub container: u16,
    pub sequence: Version,
    pub passed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEndpoint {
    pub service_id: Uuid,
    pub service_name: String,
    pub replica_name: String,
    pub port_name: String,
    pub port: u16,
    pub assignment_id: Uuid,
    pub execution: PermanentWork,
    pub valid_until: Timestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEndpointCursor {
    pub replica: u16,
    pub port: u16,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceEndpointPage {
    pub revision: Cursor,
    pub clock: Timestamp,
    pub items: Vec<ServiceEndpoint>,
    pub next_after: Option<ServiceEndpointCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceVolumeRef {
    pub id: Uuid,
    /// An ID-only declaration does not select a default guest path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

/// A dedicated top-level guest directory, outside the system directories.
pub fn service_volume_destination_valid(destination: &str) -> bool {
    let Some(name) = destination.strip_prefix('/') else {
        return false;
    };
    (1..=63).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !matches!(
            name,
            "bin"
                | "boot"
                | "dev"
                | "etc"
                | "home"
                | "lib"
                | "lib32"
                | "lib64"
                | "libx32"
                | "lost-found"
                | "opt"
                | "proc"
                | "root"
                | "run"
                | "sbin"
                | "sys"
                | "tmp"
                | "usr"
                | "var"
        )
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceContainer {
    pub name: String,
    pub image: ImageRef,
    pub resources: Resources,
    pub ports: Vec<ServicePort>,
    pub health_check: Option<HealthCheck>,
    pub restart_policy: RestartPolicy,
    pub volumes: Vec<ServiceVolumeRef>,
    pub secrets: Vec<SecretRef>,
    /// Replaces the image's `Entrypoint`. Absent keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Replaces the image's `Cmd`. Absent keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
}

/// Most items in one process argument vector, including the executable.
pub const PROCESS_MAX_ITEMS: usize = 64;
/// Most bytes in one argument.
pub const PROCESS_MAX_ITEM_BYTES: usize = 4096;
/// Most bytes in all arguments of one process together.
pub const PROCESS_MAX_BYTES: usize = 16 * 1024;
/// Most bytes in an absolute executable or guest path.
pub const GUEST_PATH_MAX_BYTES: usize = 256;

/// An absolute, normalized guest path without NUL.
pub fn absolute_guest_path(value: &str) -> bool {
    value.len() <= GUEST_PATH_MAX_BYTES
        && value.strip_prefix('/').is_some_and(|segments| {
            segments.split('/').all(|segment| {
                !segment.is_empty() && segment != "." && segment != ".." && !segment.contains('\0')
            })
        })
}

/// Bounds shared by every list of process arguments: count, each item and
/// the total, with no NUL.
pub fn process_items_valid(items: &[String]) -> bool {
    items.len() <= PROCESS_MAX_ITEMS
        && items
            .iter()
            .all(|item| item.len() <= PROCESS_MAX_ITEM_BYTES && !item.contains('\0'))
        && items.iter().map(String::len).sum::<usize>() <= PROCESS_MAX_BYTES
}

/// The launch rule for a complete argument vector, whether it comes from a
/// verified image config, a declared override or both: an absolute
/// executable followed by bounded arguments.
pub fn process_arguments_valid(argv: &[String]) -> bool {
    argv.first()
        .is_some_and(|executable| absolute_guest_path(executable))
        && process_items_valid(argv)
}

impl ServiceContainer {
    /// The Kubernetes override rule. `command` replaces the image's
    /// `Entrypoint` and drops its `Cmd`; `args` replaces `Cmd`; `args` alone
    /// keeps the image's `Entrypoint`. The process is the resulting
    /// entrypoint followed by its arguments.
    pub fn launch_arguments(&self, entrypoint: &[String], cmd: &[String]) -> Vec<String> {
        match &self.command {
            Some(command) => {
                [command.as_slice(), self.args.as_deref().unwrap_or_default()].concat()
            }
            None => [entrypoint, self.args.as_deref().unwrap_or(cmd)].concat(),
        }
    }

    /// A declared command names the executable. Arguments alone continue
    /// the image's `Entrypoint`, so the host checks the merged vector again.
    pub(crate) fn process_valid(&self) -> bool {
        let args = self.args.as_deref().unwrap_or_default();
        match &self.command {
            Some(command) => {
                !command.is_empty() && process_arguments_valid(&[command.as_slice(), args].concat())
            }
            None => process_items_valid(args),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSpec {
    pub architecture: String,
    pub containers: Vec<ServiceContainer>,
    pub replicas: u16,
}

/// Immutable image metadata carried from the project registry resolver to the
/// executor. These fields contain neither registry credentials nor image bytes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryImageDescriptor {
    pub name: RegistryRepository,
    pub root: RegistryBlob,
    pub manifest: RegistryBlob,
    pub platform: RegistryPlatform,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryRepository {
    pub registry: String,
    pub repository: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegistryBlob {
    pub digest: String,
    pub size: u64,
    pub media_type: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegistryPlatform {
    Amd64,
    Arm64,
}

impl RegistryPlatform {
    pub(crate) fn architecture(self) -> &'static str {
        match self {
            Self::Amd64 => "x86_64",
            Self::Arm64 => "aarch64",
        }
    }
}

impl RegistryImageDescriptor {
    pub fn valid(&self, architecture: &str) -> bool {
        let name = &self.name;
        let clean = |value: &str, extra: &[u8]| {
            !value.is_empty()
                && value.len() <= 255
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || extra.contains(&byte)
                })
        };
        let manifest_type = |media: &str| {
            matches!(
                media,
                "application/vnd.oci.image.manifest.v1+json"
                    | "application/vnd.docker.distribution.manifest.v2+json"
            )
        };
        let blob = |value: &RegistryBlob| {
            (1..=2 * 1024 * 1024).contains(&value.size)
                && value.digest.strip_prefix("sha256:").is_some_and(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
                })
        };
        self.platform.architecture() == architecture
            && clean(&name.registry, b".-:")
            && clean(&name.repository, b"/._-")
            && blob(&self.root)
            && blob(&self.manifest)
            && manifest_type(&self.manifest.media_type)
            && (self.root == self.manifest
                || matches!(
                    self.root.media_type.as_str(),
                    "application/vnd.oci.image.index.v1+json"
                        | "application/vnd.docker.distribution.manifest.list.v2+json"
                ))
    }
}

pub type ServiceImages = BTreeMap<Uuid, RegistryImageDescriptor>;

/// Digest of everything a container host launches from at one generation:
/// the committed spec, including each container's command and arguments,
/// and the pinned images. A count-only replica change keeps the generation,
/// so the replica count is excluded.
pub fn service_launch_digest(
    schema_version: u16,
    name: &str,
    service: &ServiceSpec,
    images: &ServiceImages,
) -> Fingerprint {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Spec<'a> {
        schema_version: u16,
        name: &'a str,
        workload: Workload,
    }

    #[derive(Serialize)]
    #[serde(tag = "kind", content = "config", rename_all = "snake_case")]
    enum Workload {
        Service(ServiceSpec),
    }

    let mut service = service.clone();
    service.replicas = 0;
    let spec = Spec {
        schema_version,
        name,
        workload: Workload::Service(service),
    };
    let bytes =
        serde_json::to_vec(&("container-launch-v1", spec, images)).expect("launch identity");
    Fingerprint::of(&bytes)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedServiceImages {
    pub generation: Version,
    pub images: ServiceImages,
}

impl ServiceSpec {
    /// Validate the workload fields before composition checks the total charge.
    pub fn valid_workload(&self) -> Result<bool, ErrorCode> {
        if !architecture(&self.architecture)
            || !(1..=MAX_SERVICE_REPLICAS).contains(&self.replicas)
            || !(1..=MAX_SERVICE_CONTAINERS).contains(&self.containers.len())
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if self.replicas > 1
            && self
                .containers
                .iter()
                .any(|container| !container.volumes.is_empty())
        {
            return Err(ErrorCode::VolumeWriterBusy);
        }
        let mut names = BTreeSet::new();
        let mut ports = BTreeSet::new();
        let mut numbers = BTreeSet::new();
        // The runner consumes each writable binding once across the replica.
        let mut volume_ids = BTreeSet::new();
        Ok(self.containers.iter().all(|container| {
            let mut destinations = BTreeSet::new();
            label(&container.name)
                && names.insert(&container.name)
                && !container.image.id.is_nil()
                && container.resources != Resources::default()
                && container.ports.len() <= 8
                && container.ports.iter().all(|port| {
                    label(&port.name)
                        && port.port != 0
                        && ports.insert(&port.name)
                        && numbers.insert(port.port)
                })
                && attachment_ids(
                    container.volumes.iter().map(|volume| volume.id),
                    &container.secrets,
                )
                && container.volumes.iter().all(|volume| {
                    volume_ids.insert(volume.id)
                        && volume.destination.as_deref().is_none_or(|path| {
                            service_volume_destination_valid(path) && destinations.insert(path)
                        })
                })
                && container.process_valid()
                && container.health_check.as_ref().is_none_or(|check| {
                    (1..=3600).contains(&check.interval_seconds)
                        && (1..=check.interval_seconds).contains(&check.timeout_seconds)
                        && (1..=20).contains(&check.failure_threshold)
                        && (1..=20).contains(&check.success_threshold)
                        && container.ports.iter().any(|port| port.name == check.port)
                })
        }))
    }
}

/// Whether an enrolled dedicated Linux node can host a remote service.
pub fn eligible(node: &Node, project: ProjectScope) -> bool {
    node.inventory.platform == HostPlatform::Linux
        && node.cluster.tenancy
            == NodeTenancy::Dedicated {
                organisation_id: project.organisation_id,
            }
        && node.cluster.roles.host.contains(&HostRole::Container)
        && node.cluster.state == NodeState::Active
        && node.cluster.identity.enrolment_public_key.is_some()
        && !node.cluster.placement.draining
        && !node.cluster.placement.fenced
}

impl ServiceSpec {
    /// Whether a confirmed exit allows this replica to restart.
    pub fn exit_restarts(
        &self,
        index: u16,
        failed: bool,
        whole_replica: bool,
    ) -> Result<bool, ErrorCode> {
        let member = self
            .containers
            .get(usize::from(index))
            .ok_or(ErrorCode::InvalidRequest)?;
        let restarts = |member: &ServiceContainer| {
            member.restart_policy == RestartPolicy::Always
                || (member.restart_policy == RestartPolicy::OnFailure && failed)
        };
        Ok(if whole_replica {
            self.containers.iter().any(restarts)
        } else {
            restarts(member)
        })
    }
}

#[cfg(test)]
mod tests;
