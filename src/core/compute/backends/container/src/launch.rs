//! Service-to-replica translation. The container engine turns a committed
//! service specification and the images pulled for it into the replica it
//! launches, refusing what a host does not run.

use crate::registry::{ImageProcessRefusal, PulledImage};
use crate::{ContainerSpec, Limits, Port, Protocol, ReplicaSpec, VolumeMount};
use canaveral_domain::{service_volume_destination_valid, ServiceSpec};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};
use uuid::Uuid;

/// Why a service replica cannot be launched as specified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchRefusal {
    /// Attached volume delivery is incomplete, or a member requests secrets or GPU memory.
    AttachedInputs,
    /// The image a member names is not among the pulled images.
    ImageMissing(Uuid),
    /// The pulled image's process configuration is refused.
    ImageProcess(ImageProcessRefusal),
    /// The merged argument vector fails the rule the control API applies.
    ProcessInvalid,
    /// A member's name or CPU request does not fit the engine.
    InvalidMember,
}

/// The replica for `service` from its pulled `images`, keyed by image ID.
/// Members are checked in order and the first refusal is returned, so a
/// caller can pull a missing image and translate again.
pub fn replica_spec(
    service: &ServiceSpec,
    images: &BTreeMap<Uuid, PulledImage>,
    process_limit: u32,
) -> Result<ReplicaSpec, LaunchRefusal> {
    replica_spec_with_volumes(service, images, process_limit, BTreeMap::new())
}

/// Translate a service using the writable mounts already bound for this
/// replica. Every declared volume must have exactly one binding that
/// honors its destination. An ID alone never synthesizes a binding.
pub fn replica_spec_with_volumes(
    service: &ServiceSpec,
    images: &BTreeMap<Uuid, PulledImage>,
    process_limit: u32,
    mut mounted: BTreeMap<Uuid, VolumeMount>,
) -> Result<ReplicaSpec, LaunchRefusal> {
    let mut containers = Vec::with_capacity(service.containers.len());
    for member in &service.containers {
        if !member.secrets.is_empty() || member.resources.gpu_memory_bytes != 0 {
            return Err(LaunchRefusal::AttachedInputs);
        }
        let mut destinations = BTreeSet::new();
        let volumes = member
            .volumes
            .iter()
            .map(|volume| {
                let mount = mounted
                    .remove(&volume.id)
                    .ok_or(LaunchRefusal::AttachedInputs)?;
                if mount.read_only
                    || !service_volume_destination_valid(&mount.destination)
                    || volume
                        .destination
                        .as_ref()
                        .is_some_and(|path| path != &mount.destination)
                    || !destinations.insert(mount.destination.clone())
                {
                    return Err(LaunchRefusal::AttachedInputs);
                }
                Ok(mount)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let image = images
            .get(&member.image.id)
            .ok_or(LaunchRefusal::ImageMissing(member.image.id))?;
        let launch = match image.checked_process() {
            Ok(process) => Ok(Cow::Borrowed(process)),
            Err(ImageProcessRefusal::Volumes) if !volumes.is_empty() => {
                image.process_for_mounts(&volumes, None).map(Cow::Owned)
            }
            Err(refusal) => Err(refusal),
        }
        .map_err(LaunchRefusal::ImageProcess)?;
        // The Kubernetes override rule over the verified image config. The merged vector
        // is checked again with the rule the control API applies.
        let command = member.launch_arguments(&launch.entrypoint, &launch.cmd);
        if !canaveral_domain::process_arguments_valid(&command) {
            return Err(LaunchRefusal::ProcessInvalid);
        }
        containers.push(ContainerSpec {
            name: member
                .name
                .clone()
                .try_into()
                .map_err(|_| LaunchRefusal::InvalidMember)?,
            image: image.image_digest().clone(),
            command,
            environment: launch.environment.clone(),
            limits: Limits {
                cpu_millis: member
                    .resources
                    .cpu_millicores
                    .try_into()
                    .map_err(|_| LaunchRefusal::InvalidMember)?,
                memory_bytes: member.resources.memory_bytes,
                processes: process_limit,
            },
            ports: member
                .ports
                .iter()
                .map(|port| Port {
                    number: port.port,
                    protocol: Protocol::Tcp,
                })
                .collect(),
            volumes,
            secrets: Vec::new(),
        });
    }
    if !mounted.is_empty() {
        return Err(LaunchRefusal::AttachedInputs);
    }
    Ok(ReplicaSpec { containers })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{fixture_image_with_process, ImageProcess, RegistryProject};
    use canaveral_domain::{
        ImageRef, Resources, RestartPolicy, SecretRef, ServiceContainer, ServicePort,
        ServiceVolumeRef,
    };

    const IMAGE: Uuid = Uuid::from_u128(7);

    fn member(name: &str) -> ServiceContainer {
        ServiceContainer {
            name: name.into(),
            image: ImageRef { id: IMAGE },
            resources: Resources {
                cpu_millicores: 250,
                memory_bytes: 64 << 20,
                ..Default::default()
            },
            ports: vec![ServicePort {
                name: "http".into(),
                port: 8080,
            }],
            health_check: None,
            restart_policy: RestartPolicy::OnFailure,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: None,
            args: Some(vec!["--port".into(), "8080".into()]),
        }
    }

    fn service(containers: Vec<ServiceContainer>) -> ServiceSpec {
        ServiceSpec {
            architecture: "x86_64".into(),
            containers,
            replicas: 1,
        }
    }

    fn images(process: Result<ImageProcess, ImageProcessRefusal>) -> BTreeMap<Uuid, PulledImage> {
        let project = RegistryProject {
            organisation: Uuid::from_u128(1).try_into().unwrap(),
            project: Uuid::from_u128(2).try_into().unwrap(),
        };
        let digest = format!("registry.example/acme/app@sha256:{}", "a".repeat(64))
            .try_into()
            .unwrap();
        BTreeMap::from([(IMAGE, fixture_image_with_process(project, digest, process))])
    }

    fn process() -> ImageProcess {
        ImageProcess {
            entrypoint: vec!["/bin/server".into()],
            cmd: vec!["--default".into()],
            environment: BTreeMap::from([("MODE".into(), "production".into())]),
        }
    }

    #[test]
    fn a_member_launches_its_image_process_with_the_declared_override() {
        let replica =
            replica_spec(&service(vec![member("web")]), &images(Ok(process())), 64).unwrap();
        let [container] = replica.containers.as_slice() else {
            panic!("one member");
        };
        assert_eq!(container.name.as_str(), "web");
        assert!(container.image.as_str().ends_with(&"a".repeat(64)));
        assert_eq!(container.command, ["/bin/server", "--port", "8080"]);
        assert_eq!(container.environment["MODE"], "production");
        assert_eq!(
            container.limits,
            Limits {
                cpu_millis: 250,
                memory_bytes: 64 << 20,
                processes: 64,
            }
        );
        assert_eq!(
            container.ports,
            [Port {
                number: 8080,
                protocol: Protocol::Tcp,
            }]
        );
        assert!(container.volumes.is_empty() && container.secrets.is_empty());
    }

    #[test]
    fn attached_inputs_are_refused_before_the_image_is_needed() {
        let mut with_volume = member("web");
        with_volume.volumes.push(ServiceVolumeRef {
            id: Uuid::from_u128(3),
            destination: None,
        });
        let mut with_secret = member("web");
        with_secret.secrets.push(SecretRef {
            id: Uuid::from_u128(4),
        });
        let mut with_gpu = member("web");
        with_gpu.resources.gpu_memory_bytes = 1;
        for member in [with_volume, with_secret, with_gpu] {
            assert_eq!(
                replica_spec(&service(vec![member]), &BTreeMap::new(), 64).err(),
                Some(LaunchRefusal::AttachedInputs)
            );
        }
    }

    #[test]
    fn service_mounts_survive_image_lookup_and_require_the_exact_writer_set() {
        use crate::attached_volumes::service_mounts;
        let mut web = member("web");
        let mut worker = member("worker");
        let data = Uuid::from_u128(3);
        let cache = Uuid::from_u128(4);
        for (container, id) in [(&mut web, data), (&mut worker, cache)] {
            container.volumes.push(ServiceVolumeRef {
                id,
                destination: Some("/data".into()),
            });
        }
        let spec = service(vec![web, worker]);
        let pin = |id| VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(id).try_into().unwrap()),
            destination: "/data".into(),
            read_only: false,
        };
        let first = pin(8);
        let second = pin(9);
        let a = (Some(data), "web", &first);
        let b = (Some(cache), "worker", &second);
        let mounts = service_mounts(&spec, [b, a]).unwrap();
        assert_eq!(
            replica_spec_with_volumes(&spec, &BTreeMap::new(), 64, mounts.clone()),
            Err(LaunchRefusal::ImageMissing(IMAGE))
        );
        let replica = replica_spec_with_volumes(&spec, &images(Ok(process())), 64, mounts).unwrap();
        assert_eq!(replica.containers[0].volumes, std::slice::from_ref(&first));
        assert_eq!(replica.containers[1].volumes, std::slice::from_ref(&second));

        // A standalone directory at the right path is not a service writer.
        let read_only = VolumeMount {
            read_only: true,
            ..first.clone()
        };
        let moved = VolumeMount {
            destination: "/other".into(),
            ..first.clone()
        };
        for invalid in [
            vec![],
            vec![a],
            vec![a, b, a],
            vec![a, a],
            vec![(None, "web", &first), b],
            vec![
                (Some(cache), "web", &first),
                (Some(data), "worker", &second),
            ],
            vec![(Some(data), "web", &read_only), b],
            vec![(Some(data), "web", &moved), b],
        ] {
            assert!(service_mounts(&spec, invalid).is_err());
        }
        let mut legacy = spec.clone();
        legacy.containers[0].volumes[0].destination = None;
        assert!(service_mounts(&legacy, [a, b]).is_err());
    }

    #[test]
    fn a_replica_uses_exactly_one_writable_binding_per_declared_volume() {
        let volume_id = Uuid::from_u128(3);
        let mut web = member("web");
        web.volumes.push(ServiceVolumeRef {
            id: volume_id,
            destination: None,
        });
        let spec = service(vec![web.clone(), member("worker")]);
        let images = images(Ok(process()));
        let mount = VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(8).try_into().unwrap()),
            destination: "/data".into(),
            read_only: false,
        };
        let with_binding = |spec: &ServiceSpec, mount| {
            replica_spec_with_volumes(spec, &images, 64, BTreeMap::from([(volume_id, mount)]))
        };
        let replica = with_binding(&spec, mount.clone()).unwrap();
        assert_eq!(replica.containers[0].volumes, std::slice::from_ref(&mount));
        assert!(replica.containers[1].volumes.is_empty());
        assert_eq!(
            with_binding(
                &spec,
                VolumeMount {
                    read_only: true,
                    ..mount.clone()
                }
            )
            .err(),
            Some(LaunchRefusal::AttachedInputs)
        );
        let mut other = web.clone();
        other.name = "other".into();
        assert_eq!(
            with_binding(&service(vec![web, other]), mount.clone()).err(),
            Some(LaunchRefusal::AttachedInputs)
        );
        assert_eq!(
            with_binding(&service(vec![member("web")]), mount).err(),
            Some(LaunchRefusal::AttachedInputs)
        );
    }

    #[test]
    fn a_binding_must_match_the_declared_guest_destination() {
        let volume_id = Uuid::from_u128(3);
        let mut web = member("web");
        web.volumes.push(ServiceVolumeRef {
            id: volume_id,
            destination: Some("/data".into()),
        });
        let images = images(Ok(process()));
        let mount = |destination: &str| VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(8).try_into().unwrap()),
            destination: destination.into(),
            read_only: false,
        };
        let launch = |member, bindings| {
            replica_spec_with_volumes(&service(vec![member]), &images, 64, bindings)
        };
        let bound = |path| BTreeMap::from([(volume_id, mount(path))]);
        let replica = launch(web.clone(), bound("/data")).unwrap();
        assert_eq!(replica.containers[0].volumes, vec![mount("/data")]);
        for bindings in [
            BTreeMap::new(),
            bound("/other"),
            BTreeMap::from([(Uuid::from_u128(4), mount("/data"))]),
        ] {
            assert_eq!(
                launch(web.clone(), bindings).err(),
                Some(LaunchRefusal::AttachedInputs)
            );
        }
        // A legacy ID-only reference cannot take the same destination.
        let mut conflict = web.clone();
        let other_id = Uuid::from_u128(5);
        conflict.volumes.push(ServiceVolumeRef {
            id: other_id,
            destination: None,
        });
        let mut bindings = bound("/data");
        let mut other = mount("/data");
        other.attachment = crate::AttachmentId(Uuid::from_u128(9).try_into().unwrap());
        bindings.insert(other_id, other);
        assert_eq!(
            launch(conflict, bindings).err(),
            Some(LaunchRefusal::AttachedInputs)
        );

        web.volumes[0].destination = Some("/proc".into());
        assert_eq!(
            launch(web, bound("/proc")).err(),
            Some(LaunchRefusal::AttachedInputs)
        );
    }

    #[test]
    fn a_missing_image_names_the_first_member_that_needs_it() {
        let mut later = member("worker");
        later.volumes.push(ServiceVolumeRef {
            id: Uuid::from_u128(3),
            destination: None,
        });
        // Members are checked in order: the first one's image is missing
        // before the second one's attached inputs are seen.
        assert_eq!(
            replica_spec(&service(vec![member("web"), later]), &BTreeMap::new(), 64).err(),
            Some(LaunchRefusal::ImageMissing(IMAGE))
        );
    }

    #[test]
    fn a_refused_image_process_names_its_field() {
        assert_eq!(
            replica_spec(
                &service(vec![member("web")]),
                &images(Err(ImageProcessRefusal::WorkingDirectory)),
                64
            )
            .err(),
            Some(LaunchRefusal::ImageProcess(
                ImageProcessRefusal::WorkingDirectory
            ))
        );
    }

    #[test]
    fn an_invalid_merged_process_is_refused() {
        let mut empty = member("web");
        empty.command = Some(Vec::new());
        empty.args = Some(Vec::new());
        assert_eq!(
            replica_spec(&service(vec![empty]), &images(Ok(process())), 64).err(),
            Some(LaunchRefusal::ProcessInvalid)
        );
    }

    #[test]
    fn a_member_the_engine_cannot_name_or_limit_is_refused() {
        let mut too_much_cpu = member("web");
        too_much_cpu.resources.cpu_millicores = u64::from(u32::MAX) + 1;
        for member in [member("Web Server"), too_much_cpu] {
            assert_eq!(
                replica_spec(&service(vec![member]), &images(Ok(process())), 64).err(),
                Some(LaunchRefusal::InvalidMember)
            );
        }
    }
}
