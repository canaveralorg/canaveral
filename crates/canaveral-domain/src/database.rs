//! A pure plan for a managed PostgreSQL instance: one instance on one volume,
//! run as a permanent service. It carries no credentials and no user settings.

use crate::{
    ErrorCode, HealthCheck, ImageRef, PermanentConfig, PermanentSpec, ProjectScope, Resources,
    RestartPolicy, ServiceContainer, ServicePort, ServiceSpec, VolumeRef,
};
use uuid::Uuid;

pub const POSTGRES_MIN_MEMORY_MIB: u32 = 128;
pub const POSTGRES_MAX_MEMORY_MIB: u32 = 4096;
pub const POSTGRES_PORT: u16 = 5432;

/// Names the service, its only member and that member's port.
const NAME: &str = "postgres";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostgresPlan {
    pub project: ProjectScope,
    pub service: ServiceSpec,
}

impl PostgresPlan {
    /// `image` is a Debian PostgreSQL 17 image whose `Entrypoint` is
    /// `/usr/lib/postgresql/17/bin/postgres`. `volume` holds the data
    /// directory `/data/pgdata`, which must already be initialised.
    pub fn new(
        project: ProjectScope,
        image: Uuid,
        volume: Uuid,
        memory_mib: u32,
    ) -> Result<Self, ErrorCode> {
        if project.organisation_id.is_nil()
            || project.project_id.is_nil()
            || !(POSTGRES_MIN_MEMORY_MIB..=POSTGRES_MAX_MEMORY_MIB).contains(&memory_mib)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let service = ServiceSpec {
            architecture: "aarch64".into(),
            replicas: 1,
            containers: vec![ServiceContainer {
                name: NAME.into(),
                image: ImageRef { id: image },
                resources: Resources {
                    cpu_millicores: 500,
                    memory_bytes: u64::from(memory_mib) << 20,
                    disk_bytes: 128 << 20,
                    gpu_memory_bytes: 0,
                },
                ports: vec![ServicePort {
                    name: NAME.into(),
                    port: POSTGRES_PORT,
                }],
                // A health check without a protocol of its own is a TCP probe.
                health_check: Some(HealthCheck {
                    port: NAME.into(),
                    interval_seconds: 5,
                    timeout_seconds: 2,
                    failure_threshold: 1,
                    success_threshold: 2,
                }),
                restart_policy: RestartPolicy::OnFailure,
                volumes: vec![VolumeRef { id: volume }],
                secrets: Vec::new(),
                command: None,
                args: Some(arguments(memory_mib)),
            }],
        };
        // The permanent service rules reject a nil image or volume.
        PermanentSpec {
            schema_version: 1,
            name: NAME.into(),
            workload: PermanentConfig::Service(service.clone()),
        }
        .validate()?;
        Ok(Self { project, service })
    }
}

fn arguments(memory_mib: u32) -> Vec<String> {
    let shared_buffers = memory_mib / 8;
    let max_connections = (memory_mib / 16).clamp(10, 100);
    let settings = [
        "listen_addresses=*".into(),
        "unix_socket_directories=".into(),
        format!("port={POSTGRES_PORT}"),
        "dynamic_shared_memory_type=mmap".into(),
        "fsync=on".into(),
        "full_page_writes=on".into(),
        "synchronous_commit=on".into(),
        "jit=off".into(),
        "huge_pages=off".into(),
        "max_parallel_workers=0".into(),
        "max_parallel_workers_per_gather=0".into(),
        format!("shared_buffers={shared_buffers}MB"),
        format!("max_connections={max_connections}"),
        "work_mem=1MB".into(),
        "maintenance_work_mem=8MB".into(),
        "max_wal_size=64MB".into(),
        "min_wal_size=32MB".into(),
    ];
    ["-D".into(), "/data/pgdata".into()]
        .into_iter()
        .chain(
            settings
                .into_iter()
                .flat_map(|setting: String| ["-c".into(), setting]),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: ProjectScope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };
    const IMAGE: Uuid = Uuid::from_u128(3);
    const VOLUME: Uuid = Uuid::from_u128(4);

    fn plan(memory_mib: u32) -> Result<PostgresPlan, ErrorCode> {
        PostgresPlan::new(PROJECT, IMAGE, VOLUME, memory_mib)
    }

    #[test]
    fn plan_is_one_scoped_writer_on_the_named_volume() {
        let plan = plan(128).unwrap();
        assert_eq!(plan.project, PROJECT);
        assert_eq!(plan.service.architecture, "aarch64");
        assert_eq!(plan.service.replicas, 1);
        let [member] = plan.service.containers.as_slice() else {
            panic!("one member");
        };
        assert_eq!(member.name, "postgres");
        assert_eq!(member.image, ImageRef { id: IMAGE });
        assert_eq!(member.volumes, [VolumeRef { id: VOLUME }]);
        assert!(member.secrets.is_empty());
        assert_eq!(member.restart_policy, RestartPolicy::OnFailure);
        assert_eq!(
            member.ports,
            [ServicePort {
                name: "postgres".into(),
                port: 5432
            }]
        );
        assert_eq!(
            member.health_check,
            Some(HealthCheck {
                port: "postgres".into(),
                interval_seconds: 5,
                timeout_seconds: 2,
                failure_threshold: 1,
                success_threshold: 2,
            })
        );
        assert_eq!(
            member.resources,
            Resources {
                cpu_millicores: 500,
                memory_bytes: 128 << 20,
                disk_bytes: 128 << 20,
                gpu_memory_bytes: 0,
            }
        );

        let mut replicated = plan.service.clone();
        replicated.replicas = 2;
        let spec = PermanentSpec {
            schema_version: 1,
            name: "postgres".into(),
            workload: PermanentConfig::Service(replicated),
        };
        assert_eq!(spec.validate(), Err(ErrorCode::VolumeWriterBusy));
    }

    #[test]
    fn arguments_continue_the_image_entrypoint() {
        let plan = plan(128).unwrap();
        let entrypoint = ["/usr/lib/postgresql/17/bin/postgres".to_owned()];
        let argv = plan.service.containers[0].launch_arguments(&entrypoint, &["ignored".into()]);
        assert!(crate::process_arguments_valid(&argv));
        let mut expected = vec![entrypoint[0].as_str(), "-D", "/data/pgdata"];
        for setting in [
            "listen_addresses=*",
            "unix_socket_directories=",
            "port=5432",
            "dynamic_shared_memory_type=mmap",
            "fsync=on",
            "full_page_writes=on",
            "synchronous_commit=on",
            "jit=off",
            "huge_pages=off",
            "max_parallel_workers=0",
            "max_parallel_workers_per_gather=0",
            "shared_buffers=16MB",
            "max_connections=10",
            "work_mem=1MB",
            "maintenance_work_mem=8MB",
            "max_wal_size=64MB",
            "min_wal_size=32MB",
        ] {
            expected.extend(["-c", setting]);
        }
        assert_eq!(argv, expected);
    }

    #[test]
    fn memory_bounds_the_plan_and_sizes_its_settings() {
        for memory_mib in [0, 127, 4097, u32::MAX] {
            assert_eq!(plan(memory_mib), Err(ErrorCode::InvalidRequest));
        }
        for (memory_mib, shared_buffers, max_connections) in
            [(128, 16, 10), (1024, 128, 64), (4096, 512, 100)]
        {
            let plan = plan(memory_mib).unwrap();
            let member = &plan.service.containers[0];
            assert_eq!(member.resources.memory_bytes, u64::from(memory_mib) << 20);
            let args = member.args.as_deref().unwrap();
            assert!(args.contains(&format!("shared_buffers={shared_buffers}MB")));
            assert!(args.contains(&format!("max_connections={max_connections}")));
        }
    }

    #[test]
    fn nil_identifiers_are_refused() {
        let no_organisation = ProjectScope {
            organisation_id: Uuid::nil(),
            ..PROJECT
        };
        let no_project = ProjectScope {
            project_id: Uuid::nil(),
            ..PROJECT
        };
        for (project, image, volume) in [
            (no_organisation, IMAGE, VOLUME),
            (no_project, IMAGE, VOLUME),
            (PROJECT, Uuid::nil(), VOLUME),
            (PROJECT, IMAGE, Uuid::nil()),
        ] {
            assert_eq!(
                PostgresPlan::new(project, image, volume, 128),
                Err(ErrorCode::InvalidRequest)
            );
        }
    }
}
