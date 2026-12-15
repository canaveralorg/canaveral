//! Container: the Container owner's spec contract. A service is a set of
//! containers, their ports, health checks and process overrides, the images
//! pinned for one generation, and the endpoints and probe reports its replicas
//! publish.

use crate::{
    ImageRef, PermanentSpec, PermanentWork, Resources, SecretRef, Timestamp, Version, VolumeRef,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
/// [`crate::CLOCK_TICK_CAP`] seconds, plus under one second that whole-second
/// ticks carry. A consumer that stops this much earlier never outlives the
/// moment control withdraws the row by time.
pub const SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS: Timestamp =
    1 + 2 * crate::CLOCK_TICK_CAP as Timestamp;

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
    pub revision: crate::Cursor,
    pub clock: Timestamp,
    pub items: Vec<ServiceEndpoint>,
    pub next_after: Option<ServiceEndpointCursor>,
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
    pub volumes: Vec<VolumeRef>,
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
    pub(crate) fn valid(&self, architecture: &str) -> bool {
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
pub fn container_launch_digest(spec: &PermanentSpec, images: &ServiceImages) -> crate::Fingerprint {
    // All fields are infallibly JSON serializable with string map keys.
    let bytes = serde_json::to_vec(&("container-launch-v1", spec.with_replica_count(0), images))
        .expect("launch identity");
    crate::Fingerprint::of(&bytes)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedServiceImages {
    pub generation: Version,
    pub images: ServiceImages,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r#"{"schemaVersion":1,"name":"fixture","workload":{"kind":"service","config":{"architecture":"aarch64","containers":[{"name":"web","image":{"id":"00000000-0000-0000-0000-0000000003de"},"resources":{"cpuMillicores":16,"memoryBytes":0,"diskBytes":0,"gpuMemoryBytes":0},"ports":[],"healthCheck":null,"restartPolicy":"on_failure","volumes":[],"secrets":[],"command":["/bin/wget"],"args":["-q","-O-"]},{"name":"worker","image":{"id":"00000000-0000-0000-0000-0000000003de"},"resources":{"cpuMillicores":16,"memoryBytes":0,"diskBytes":0,"gpuMemoryBytes":0},"ports":[],"healthCheck":null,"restartPolicy":"on_failure","volumes":[],"secrets":[]}],"replicas":2}}}"#;
    const IMAGES: &str = r#"{"00000000-0000-0000-0000-0000000003de":{"name":{"registry":"registry.example","repository":"fixture/hello"},"root":{"digest":"sha256:a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1","size":642,"mediaType":"application/vnd.oci.image.manifest.v1+json"},"manifest":{"digest":"sha256:a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1","size":642,"mediaType":"application/vnd.oci.image.manifest.v1+json"},"platform":"arm64"}}"#;

    /// The launch digest is committed in container admissions, so any change
    /// to its serialisation changes replicated content and must be caught.
    #[test]
    fn container_launch_digest_golden() {
        let spec: PermanentSpec = serde_json::from_str(SPEC).unwrap();
        let images: ServiceImages = serde_json::from_str(IMAGES).unwrap();
        assert_eq!(serde_json::to_string(&spec).unwrap(), SPEC);
        assert_eq!(serde_json::to_string(&images).unwrap(), IMAGES);
        let hex: String = container_launch_digest(&spec, &images)
            .bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            hex,
            "bd3f5dd25ded25c6e76c521d099c911ad0a30a231d4953e7ce4ee8e91f03f118"
        );
    }
}
