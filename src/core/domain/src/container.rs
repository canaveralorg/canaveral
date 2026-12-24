//! Container contracts at the coordinator's existing paths, with adapters
//! from the combined permanent specification and execution view.
use crate::permanent::{PermanentConfig, PermanentSpec};
use canaveral_domain_container::service_launch_digest;
pub use canaveral_domain_container::{
    absolute_guest_path, process_arguments_valid, process_items_valid,
    service_volume_destination_valid, HealthCheck, PinnedServiceImages, RegistryBlob,
    RegistryImageDescriptor, RegistryPlatform, RegistryRepository, RestartPolicy, ServiceContainer,
    ServiceEndpoint, ServiceEndpointCursor, ServiceEndpointPage, ServiceImages, ServicePort,
    ServiceProbeReport, ServiceSpec, ServiceVolumeRef, MAX_SERVICE_CONTAINERS,
    MAX_SERVICE_REPLICAS, SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS,
    SERVICE_OBSERVATION_STALE_SECONDS,
};
use canaveral_domain_foundation::Fingerprint;

mod visit;
pub use visit::{plan_visit, slot_withdrawing, VisitAction, VisitPlacement};

pub fn container_launch_digest(spec: &PermanentSpec, images: &ServiceImages) -> Fingerprint {
    match &spec.workload {
        PermanentConfig::Service(service) => {
            service_launch_digest(spec.schema_version, &spec.name, service, images)
        }
        // Preserve the digest for callers of the combined spec API.
        _ => {
            let bytes = serde_json::to_vec(&("container-launch-v1", spec, images))
                .expect("launch identity");
            Fingerprint::of(&bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorCode, ImageRef, PermanentConfig, Resources};
    use canaveral_domain_container::{
        GUEST_PATH_MAX_BYTES, PROCESS_MAX_BYTES, PROCESS_MAX_ITEMS, PROCESS_MAX_ITEM_BYTES,
    };
    use serde_json::json;
    use uuid::Uuid;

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

    fn service(command: Option<Vec<&str>>, args: Option<Vec<&str>>) -> PermanentSpec {
        let owned = |items: Vec<&str>| items.into_iter().map(String::from).collect();
        PermanentSpec {
            schema_version: 1,
            name: "client".into(),
            workload: PermanentConfig::Service(ServiceSpec {
                architecture: "aarch64".into(),
                replicas: 1,
                containers: vec![ServiceContainer {
                    name: "fetch".into(),
                    image: ImageRef {
                        id: Uuid::from_u128(1),
                    },
                    resources: Resources {
                        cpu_millicores: 100,
                        ..Default::default()
                    },
                    ports: Vec::new(),
                    health_check: None,
                    restart_policy: RestartPolicy::OnFailure,
                    volumes: Vec::new(),
                    secrets: Vec::new(),
                    command: command.map(owned),
                    args: args.map(owned),
                }],
            }),
        }
    }

    #[test]
    fn declared_process_bounds_are_enforced_at_the_api() {
        let item = "x".repeat(PROCESS_MAX_ITEM_BYTES);
        let long = "x".repeat(PROCESS_MAX_ITEM_BYTES + 1);
        let path = format!("/{}", "p".repeat(GUEST_PATH_MAX_BYTES - 1));
        let too_long_path = format!("/{}", "p".repeat(GUEST_PATH_MAX_BYTES));
        let full = vec![item.as_str(); PROCESS_MAX_BYTES / PROCESS_MAX_ITEM_BYTES - 1];
        let over = vec![item.as_str(); PROCESS_MAX_BYTES / PROCESS_MAX_ITEM_BYTES];
        // "/bin/sh" and four items total exactly PROCESS_MAX_BYTES, then one more.
        let last = "x".repeat(PROCESS_MAX_ITEM_BYTES - "/bin/sh".len());
        let last_past = format!("{last}x");
        let mut exact = vec![item.as_str(); PROCESS_MAX_BYTES / PROCESS_MAX_ITEM_BYTES - 1];
        let mut past = exact.clone();
        exact.push(last.as_str());
        past.push(last_past.as_str());
        assert_eq!(
            exact.iter().map(|item| item.len()).sum::<usize>() + "/bin/sh".len(),
            PROCESS_MAX_BYTES
        );
        let many = vec!["a"; PROCESS_MAX_ITEMS - 1];
        let too_many = vec!["a"; PROCESS_MAX_ITEMS];
        for (command, args, valid) in [
            (None, None, true),
            (
                Some(vec!["/bin/wget"]),
                Some(vec!["-q", "-O-", "http://a/"]),
                true,
            ),
            (Some(vec!["/bin/wget"]), None, true),
            (Some(vec![path.as_str()]), Some(Vec::new()), true),
            (None, Some(vec!["relative-continues-entrypoint"]), true),
            (None, Some(Vec::new()), true),
            (Some(vec!["/bin/sh"]), Some(many), true),
            (Some(vec!["/bin/sh"]), Some(full), true),
            (Some(vec!["/bin/sh"]), Some(exact.clone()), true),
            (Some(vec!["/bin/sh"]), Some(past), false),
            (Some(Vec::new()), None, false),
            (Some(Vec::new()), Some(vec!["/bin/wget"]), false),
            (Some(vec!["wget"]), None, false),
            (Some(vec!["/bin/../wget"]), None, false),
            (Some(vec!["/bin//wget"]), None, false),
            (Some(vec!["/bin/wget/"]), None, false),
            (Some(vec![too_long_path.as_str()]), None, false),
            (Some(vec!["/bin/wget"]), Some(vec!["nul\0arg"]), false),
            (Some(vec!["/bin/w\0get"]), None, false),
            (Some(vec!["/bin/wget"]), Some(vec![long.as_str()]), false),
            (None, Some(vec![long.as_str()]), false),
            (Some(vec!["/bin/sh"]), Some(too_many.clone()), false),
            (None, Some([too_many, vec!["a"]].concat()), false),
            (Some(vec!["/bin/sh"]), Some(over.clone()), false),
            (None, Some([over, vec!["a"]].concat()), false),
        ] {
            let spec = service(command.clone(), args.clone());
            assert_eq!(spec.validate().is_ok(), valid, "{command:?} {args:?}");
        }
    }

    #[test]
    fn overrides_follow_the_kubernetes_command_and_args_rule() {
        let entrypoint = vec!["/docker-entrypoint.sh".to_owned()];
        let cmd = vec!["nginx".to_owned(), "-g".to_owned()];
        let launch = |command: Option<Vec<&str>>, args: Option<Vec<&str>>| {
            let PermanentConfig::Service(service) = service(command, args).workload else {
                unreachable!()
            };
            service.containers[0].launch_arguments(&entrypoint, &cmd)
        };
        assert_eq!(launch(None, None), ["/docker-entrypoint.sh", "nginx", "-g"]);
        // A declared command drops the image's Cmd.
        assert_eq!(launch(Some(vec!["/bin/wget"]), None), ["/bin/wget"]);
        assert_eq!(
            launch(Some(vec!["/bin/wget"]), Some(vec!["-q"])),
            ["/bin/wget", "-q"]
        );
        assert_eq!(
            launch(None, Some(vec!["-v"])),
            ["/docker-entrypoint.sh", "-v"]
        );
        assert_eq!(
            launch(Some(vec!["/bin/wget"]), Some(Vec::new())),
            ["/bin/wget"]
        );
        assert!(process_arguments_valid(&launch(None, None)));
        assert!(!process_arguments_valid(
            &launch(None, Some(Vec::new()))[1..]
        ));
    }

    #[test]
    fn absent_overrides_are_omitted_and_null_is_not_a_write_value() {
        let spec = service(None, None);
        let encoded = serde_json::to_value(&spec).unwrap();
        let container = &encoded["workload"]["config"]["containers"][0];
        assert!(container.get("command").is_none() && container.get("args").is_none());
        assert_eq!(PermanentSpec::decode_write(encoded.clone()).unwrap(), spec);

        let empty = service(Some(vec!["/bin/true"]), Some(Vec::new()));
        let encoded = serde_json::to_value(&empty).unwrap();
        assert_eq!(
            encoded["workload"]["config"]["containers"][0]["args"],
            json!([])
        );
        assert_eq!(PermanentSpec::decode_write(encoded).unwrap(), empty);

        for field in ["command", "args"] {
            let mut value = serde_json::to_value(&spec).unwrap();
            value["workload"]["config"]["containers"][0][field] = json!(null);
            assert_eq!(
                PermanentSpec::decode_write(value.clone()),
                Err(ErrorCode::InvalidRequest)
            );
            value["workload"]["config"]["containers"][0][field] = json!("/bin/sh");
            assert_eq!(
                PermanentSpec::decode_write(value),
                Err(ErrorCode::InvalidRequest)
            );
        }
    }
}
