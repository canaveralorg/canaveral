//! Compute-owned media and native instance preparation for supervisor sessions.
use crate::compute::{
    media::{MediaRefusal, ResolvedBoot},
    spec,
};
use canaveral_domain::VmSpec;
use canaveral_supervisor::{
    renewal::ConfigurationInput, AppliedPlacement, Config as Supervision, DriverBinding, FileStore,
    FirstPlacement, Store,
};
#[cfg(target_os = "linux")]
use canaveral_vm::{
    qemu::{Config, QemuDriver},
    Limits,
};
use canaveral_vm::{
    Boot, BootDisk, Driver, InstanceHandle, Network, RunRef, StopOutcome, SupervisorToken,
};
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

pub use canaveral_vm::{ReservedRun, VmState};
#[cfg(target_os = "linux")]
type NativeDriver = QemuDriver;
#[cfg(not(target_os = "linux"))]
type NativeDriver = canaveral_vm::testing::MemoryDriver;
pub type Binding<'a> = DriverBinding<'a, NativeDriver, FileStore>;

pub struct PreparedSpec(canaveral_vm::VmSpec);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinuxMedia {
    architecture: String,
    disk: PinnedFile,
    kernel: PinnedFile,
    initrd: Option<PinnedFile>,
    command_line: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinnedFile {
    path: PathBuf,
    digest: [u8; 32],
}

impl PinnedFile {
    fn verify(&self) -> Result<(), MediaRefusal> {
        if !self.path.is_absolute() {
            return Err(MediaRefusal::DigestMismatch);
        }
        let mut file = fs::File::open(&self.path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                MediaRefusal::ImageMissing
            } else {
                MediaRefusal::DigestMismatch
            }
        })?;
        if !file
            .metadata()
            .map_err(|_| MediaRefusal::DigestMismatch)?
            .is_file()
        {
            return Err(MediaRefusal::DigestMismatch);
        }
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buffer = [0; 64 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|_| MediaRefusal::DigestMismatch)?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        if digest.finish().as_ref() == self.digest {
            Ok(())
        } else {
            Err(MediaRefusal::DigestMismatch)
        }
    }
}

impl LinuxMedia {
    pub fn verify(&self, spec: &VmSpec) -> Result<PreparedSpec, MediaRefusal> {
        if spec.architecture != self.architecture || self.architecture != std::env::consts::ARCH {
            return Err(MediaRefusal::ArchitectureMismatch);
        }
        let boot = ResolvedBoot {
            disk: BootDisk {
                base: self.disk.path.clone(),
                sha256: self.disk.digest,
            },
            boot: Boot::Kernel {
                kernel: self.kernel.path.clone(),
                initrd: self.initrd.as_ref().map(|file| file.path.clone()),
                command_line: self.command_line.clone(),
            },
        };
        let native = spec::host_spec(spec, boot, Network::None)?;
        self.disk.verify()?;
        self.kernel.verify()?;
        if let Some(initrd) = &self.initrd {
            initrd.verify()?;
        }
        Ok(PreparedSpec(native))
    }
}

pub struct Device {
    driver: Arc<NativeDriver>,
    store: FileStore,
    instance: InstanceHandle,
    owner: SupervisorToken,
}

impl Device {
    pub fn prepare(
        root: &Path,
        applied: AppliedPlacement,
        spec: PreparedSpec,
        trust: ConfigurationInput<'_>,
    ) -> io::Result<Self> {
        let AppliedPlacement { target, placement } = applied;
        let mut store = FileStore::new(root.join("authority"));
        let fresh = |owner| {
            FirstPlacement::from_verified_new_placement(applied, owner)
                .with_renewal_configuration(trust)
                .map_err(|_| io::ErrorKind::PermissionDenied)
        };
        let owner = match store.load() {
            Ok(record)
                if record.target == target
                    && record.placement == placement
                    && record.pinned_renewal_policy()
                        == Some(trust.roster.policy(trust.duration)) =>
            {
                record.supervisor_token
            }
            Ok(_) => return Err(io::ErrorKind::PermissionDenied.into()),
            Err(_) => {
                let owner = SupervisorToken::issue();
                let first = fresh(owner)?;
                store
                    .provision(first)
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                owner
            }
        };
        let driver = Arc::new(open_driver(target.installation, root, &spec.0)?);
        let instance = driver
            .for_supervisor(&owner)
            .prepare(target.workload, &spec.0)
            .map_err(|_| io::ErrorKind::Other)?
            .instance;
        Ok(Self {
            driver,
            store,
            instance,
            owner,
        })
    }

    pub fn spawn(
        self,
        config: Supervision,
        timeout: Duration,
        run: impl for<'a> FnOnce(Binding<'a>, &dyn Fn(&RunRef) -> bool) + Send + 'static,
    ) -> io::Result<()> {
        let driver = self.driver.clone();
        let owner = self.owner;
        DriverBinding::spawn(
            self.driver,
            self.store,
            self.instance,
            config,
            timeout,
            move |binding| {
                let scoped = driver.for_supervisor(&owner);
                run(binding, &|instance| {
                    matches!(
                        scoped.force_stop(instance),
                        Ok(StopOutcome::Stopped | StopOutcome::ExitedUnverified)
                    )
                });
            },
        )?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn open_driver(
    installation: Uuid,
    root: &Path,
    spec: &canaveral_vm::VmSpec,
) -> io::Result<NativeDriver> {
    QemuDriver::new(Config {
        installation,
        root: root.into(),
        qemu_system: PathBuf::from(format!("/usr/bin/qemu-system-{}", std::env::consts::ARCH)),
        qemu_img: "/usr/bin/qemu-img".into(),
        helper: std::env::current_exe()?,
        cgroup_subtree: None,
        limits: Limits {
            vcpus: spec.vcpus,
            memory_mib: spec.memory_mib,
        },
        firmware: None,
    })
    .map_err(|_| io::ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
fn open_driver(_: Uuid, _: &Path, _: &canaveral_vm::VmSpec) -> io::Result<NativeDriver> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_media_refuses_missing_and_changed_bytes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("disk");
        let content = b"synthetic pinned bytes";
        let digest = ring::digest::digest(&ring::digest::SHA256, content)
            .as_ref()
            .try_into()
            .unwrap();
        let pin = PinnedFile {
            path: path.clone(),
            digest,
        };
        assert!(matches!(pin.verify(), Err(MediaRefusal::ImageMissing)));
        fs::write(&path, content).unwrap();
        assert!(pin.verify().is_ok());
        fs::write(&path, b"different bytes").unwrap();
        assert!(matches!(pin.verify(), Err(MediaRefusal::DigestMismatch)));
    }
    #[test]
    fn qemu_media_requires_native_architecture_and_builds_without_network() {
        use canaveral_domain::{ImageRef, Resources, VmBoot};
        let root = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = root.path().join(name);
            fs::write(&path, name.as_bytes()).unwrap();
            let digest = ring::digest::digest(&ring::digest::SHA256, name.as_bytes())
                .as_ref()
                .try_into()
                .unwrap();
            PinnedFile { path, digest }
        };
        let media = LinuxMedia {
            architecture: std::env::consts::ARCH.into(),
            disk: file("disk"),
            kernel: file("kernel"),
            initrd: None,
            command_line: "console=ttyS0".into(),
        };
        let mut spec = VmSpec {
            architecture: media.architecture.clone(),
            resources: Resources {
                cpu_millicores: 1000,
                memory_bytes: 128 << 20,
                ..Resources::default()
            },
            boot: VmBoot::Linux {
                image: ImageRef { id: Uuid::new_v4() },
            },
            volumes: vec![],
            secrets: vec![],
        };
        assert_eq!(media.verify(&spec).unwrap().0.network, Network::None);
        spec.architecture = if media.architecture == "aarch64" {
            "x86_64"
        } else {
            "aarch64"
        }
        .into();
        assert!(matches!(
            media.verify(&spec),
            Err(MediaRefusal::ArchitectureMismatch)
        ));
    }
}
