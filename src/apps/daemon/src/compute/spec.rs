//! Translation of a committed domain VM spec into the host driver's spec.

use super::media::{MediaRefusal, ResolvedBoot};
use canaveral_domain::{Fingerprint, VmBoot};
use canaveral_vm::{Architecture, Boot, Network, VmSpec};

const MIB: u64 = 1 << 20;

/// The host architecture a committed VM spec names.
pub fn architecture(name: &str) -> Result<Architecture, MediaRefusal> {
    match name {
        "x86_64" => Ok(Architecture::X86_64),
        "aarch64" => Ok(Architecture::Aarch64),
        _ => Err(MediaRefusal::InvalidShape),
    }
}

/// Build the host spec of `spec` from its resolved boot media and network.
/// Volumes and secrets are refused until Storage grants exist.
pub fn host_spec(
    spec: &canaveral_domain::VmSpec,
    boot: ResolvedBoot,
    network: Network,
) -> Result<VmSpec, MediaRefusal> {
    let architecture = architecture(&spec.architecture)?;
    if !spec.volumes.is_empty() || !spec.secrets.is_empty() {
        return Err(MediaRefusal::AttachedInputsUnsupported);
    }
    let resources = spec.resources;
    if resources.gpu_memory_bytes != 0 {
        return Err(MediaRefusal::InvalidShape);
    }
    let vcpus = resources.cpu_millicores.div_ceil(1000).max(1);
    let vcpus = u16::try_from(vcpus).map_err(|_| MediaRefusal::InvalidShape)?;
    if !resources.memory_bytes.is_multiple_of(MIB) {
        return Err(MediaRefusal::InvalidShape);
    }
    let windows = match (&spec.boot, &boot.boot) {
        (VmBoot::Linux { .. }, Boot::Kernel { .. } | Boot::Efi) => false,
        (VmBoot::Macos { .. }, Boot::MacOs | Boot::MacOsRestore { .. }) => {
            if architecture != Architecture::Aarch64 {
                return Err(MediaRefusal::ArchitectureMismatch);
            }
            false
        }
        (VmBoot::Windows { .. }, Boot::Windows(_)) => true,
        _ => return Err(MediaRefusal::InvalidShape),
    };
    let host = VmSpec {
        architecture,
        vcpus,
        memory_mib: resources.memory_bytes / MIB,
        disk: boot.disk,
        boot: boot.boot,
        network,
        serial_log: false,
        agent_channel: !windows,
        additional_devices: Vec::new(),
    };
    if windows {
        host.validate_windows()
            .map_err(|_| MediaRefusal::InvalidShape)?;
    }
    Ok(host)
}

/// The digest of a committed VM spec. A replayed create ID with a different
/// digest is refused, never prepared a second time.
pub fn vm_launch_digest(spec: &canaveral_domain::VmSpec) -> Fingerprint {
    Fingerprint::of(&serde_json::to_vec(&("vm-launch-v1", spec)).expect("serializable VM spec"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{ImageRef, Resources, SecretRef, VolumeRef};
    use canaveral_vm::{BootDisk, PinnedWindowsMedia, WindowsBoot, WindowsFirmware};
    use uuid::Uuid;

    fn image() -> ImageRef {
        ImageRef {
            id: Uuid::from_u128(9),
        }
    }

    fn linux(cpu_millicores: u64, memory_bytes: u64) -> canaveral_domain::VmSpec {
        canaveral_domain::VmSpec {
            architecture: "aarch64".into(),
            resources: Resources {
                cpu_millicores,
                memory_bytes,
                ..Resources::default()
            },
            boot: VmBoot::Linux { image: image() },
            volumes: vec![],
            secrets: vec![],
        }
    }

    fn windows(cpu_millicores: u64, memory_bytes: u64) -> canaveral_domain::VmSpec {
        canaveral_domain::VmSpec {
            architecture: "x86_64".into(),
            boot: VmBoot::Windows {
                install_media: image(),
                uefi: true,
                vtpm: true,
            },
            ..linux(cpu_millicores, memory_bytes)
        }
    }

    fn disk() -> BootDisk {
        BootDisk {
            base: "base.img".into(),
            sha256: [1; 32],
        }
    }

    fn efi() -> ResolvedBoot {
        ResolvedBoot {
            disk: disk(),
            boot: Boot::Efi,
        }
    }

    fn windows_boot() -> ResolvedBoot {
        let pinned = |name: &str| PinnedWindowsMedia {
            path: name.into(),
            sha256: [2; 32],
        };
        ResolvedBoot {
            disk: disk(),
            boot: Boot::Windows(Box::new(WindowsBoot {
                firmware: WindowsFirmware {
                    code: pinned("code"),
                    variables_template: pinned("vars"),
                    secure_boot: true,
                },
                installer: pinned("installer"),
                drivers: None,
                answer: None,
            })),
        }
    }

    #[test]
    fn cpu_rounds_up_to_whole_cpus() {
        for (millicores, vcpus) in [(0, 1), (1, 1), (999, 1), (1000, 1), (1001, 2), (2500, 3)] {
            let host = host_spec(&linux(millicores, 1 << 30), efi(), Network::Isolated).unwrap();
            assert_eq!(host.vcpus, vcpus, "{millicores} millicores");
        }
        assert_eq!(
            host_spec(
                &linux(u64::from(u16::MAX) * 1000 + 1, 1 << 30),
                efi(),
                Network::Isolated
            ),
            Err(MediaRefusal::InvalidShape)
        );
        assert_eq!(
            host_spec(
                &linux(u64::from(u16::MAX) * 1000, 1 << 30),
                efi(),
                Network::Isolated
            )
            .map(|host| host.vcpus),
            Ok(u16::MAX)
        );
    }

    #[test]
    fn a_linux_spec_translates_with_an_agent_channel_and_no_serial_log() {
        let host = host_spec(&linux(1500, 2 << 30), efi(), Network::Isolated).unwrap();
        assert_eq!(
            host,
            VmSpec {
                architecture: Architecture::Aarch64,
                vcpus: 2,
                memory_mib: 2048,
                disk: disk(),
                boot: Boot::Efi,
                network: Network::Isolated,
                serial_log: false,
                agent_channel: true,
                additional_devices: vec![],
            }
        );
    }

    #[test]
    fn memory_that_is_not_a_whole_mib_is_refused() {
        assert_eq!(
            host_spec(&linux(1000, (1 << 30) + 1), efi(), Network::Isolated),
            Err(MediaRefusal::InvalidShape)
        );
        assert_eq!(
            host_spec(&linux(1000, 3 * MIB), efi(), Network::Isolated).map(|host| host.memory_mib),
            Ok(3)
        );
    }

    #[test]
    fn an_unknown_architecture_is_refused() {
        let mut spec = linux(1000, 1 << 30);
        for name in ["riscv64", "x86-64", "", "AARCH64"] {
            spec.architecture = name.into();
            assert_eq!(
                host_spec(&spec, efi(), Network::Isolated),
                Err(MediaRefusal::InvalidShape)
            );
        }
    }

    #[test]
    fn a_macos_boot_needs_aarch64() {
        let mut spec = linux(1000, 1 << 30);
        spec.boot = VmBoot::Macos { image: image() };
        let macos = ResolvedBoot {
            disk: disk(),
            boot: Boot::MacOs,
        };
        assert!(
            host_spec(&spec, macos.clone(), Network::Isolated)
                .unwrap()
                .agent_channel
        );
        spec.architecture = "x86_64".into();
        assert_eq!(
            host_spec(&spec, macos, Network::Isolated),
            Err(MediaRefusal::ArchitectureMismatch)
        );
        // Media for another platform is never accepted.
        spec.architecture = "aarch64".into();
        assert_eq!(
            host_spec(&spec, efi(), Network::Isolated),
            Err(MediaRefusal::InvalidShape)
        );
    }

    #[test]
    fn windows_shapes_are_checked() {
        let host = host_spec(&windows(2000, 4 << 30), windows_boot(), Network::None).unwrap();
        assert!(!host.agent_channel);
        assert!(!host.serial_log);
        assert_eq!((host.vcpus, host.memory_mib), (2, 4096));
        for (spec, network) in [
            // Too few CPUs.
            (windows(1000, 4 << 30), Network::None),
            // Too little memory.
            (windows(2000, 2 << 30), Network::None),
            // Windows never runs on the isolated network.
            (windows(2000, 4 << 30), Network::Isolated),
        ] {
            assert_eq!(
                host_spec(&spec, windows_boot(), network),
                Err(MediaRefusal::InvalidShape)
            );
        }
        assert_eq!(
            host_spec(&windows(2000, 4 << 30), efi(), Network::None),
            Err(MediaRefusal::InvalidShape)
        );
    }

    #[test]
    fn attached_volumes_or_secrets_are_refused() {
        let mut spec = linux(1000, 1 << 30);
        spec.volumes = vec![VolumeRef {
            id: Uuid::from_u128(5),
        }];
        assert_eq!(
            host_spec(&spec, efi(), Network::Isolated),
            Err(MediaRefusal::AttachedInputsUnsupported)
        );
        spec.volumes.clear();
        spec.secrets = vec![SecretRef {
            id: Uuid::from_u128(6),
        }];
        assert_eq!(
            host_spec(&spec, efi(), Network::Isolated),
            Err(MediaRefusal::AttachedInputsUnsupported)
        );
    }

    #[test]
    fn gpu_memory_is_refused() {
        let mut spec = linux(1000, 1 << 30);
        spec.resources.gpu_memory_bytes = 1 << 30;
        assert_eq!(
            host_spec(&spec, efi(), Network::Isolated),
            Err(MediaRefusal::InvalidShape)
        );
    }

    #[test]
    fn the_launch_digest_is_stable_and_follows_the_boot() {
        let spec = linux(1000, 1 << 30);
        assert_eq!(vm_launch_digest(&spec), vm_launch_digest(&spec.clone()));
        let mut changed = spec.clone();
        changed.boot = VmBoot::Linux {
            image: ImageRef {
                id: Uuid::from_u128(10),
            },
        };
        assert_ne!(vm_launch_digest(&spec), vm_launch_digest(&changed));
        let mut resized = spec.clone();
        resized.resources.cpu_millicores = 2000;
        assert_ne!(vm_launch_digest(&spec), vm_launch_digest(&resized));
    }
}
