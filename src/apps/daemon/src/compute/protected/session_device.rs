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
use canaveral_vm::{Boot, BootDisk, InstanceHandle, Network, RunRef, StopOutcome, SupervisorToken};
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

#[cfg(feature = "testing")]
pub use canaveral_vm::testing::MemoryDriver;
pub use canaveral_vm::{Driver, ReservedRun, VmState};

#[cfg(target_os = "linux")]
pub type NativeDriver = QemuDriver;
#[cfg(not(target_os = "linux"))]
pub type NativeDriver = canaveral_vm::testing::MemoryDriver;
pub type Binding<'a, D = NativeDriver> = DriverBinding<'a, D, FileStore>;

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
    fn open(&self) -> Result<fs::File, MediaRefusal> {
        if !self.path.is_absolute() {
            return Err(MediaRefusal::DigestMismatch);
        }
        let file = fs::File::open(&self.path).map_err(|error| {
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
        Ok(file)
    }

    fn verify(&self) -> Result<(), MediaRefusal> {
        self.verify_file(self.open()?)
    }

    fn copy_into(&self, path: &Path) -> Result<PathBuf, MediaRefusal> {
        use std::{io::Seek, os::unix::fs::PermissionsExt};

        let mut source = self.open()?;
        let directory = path.parent().ok_or(MediaRefusal::DigestMismatch)?;
        let mut staged =
            tempfile::NamedTempFile::new_in(directory).map_err(|_| MediaRefusal::DigestMismatch)?;
        io::copy(&mut source, &mut staged).map_err(|_| MediaRefusal::DigestMismatch)?;
        staged.rewind().map_err(|_| MediaRefusal::DigestMismatch)?;
        self.verify_file(staged.as_file_mut())?;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o400))
            .map_err(|_| MediaRefusal::DigestMismatch)?;
        staged
            .as_file()
            .sync_all()
            .map_err(|_| MediaRefusal::DigestMismatch)?;
        staged
            .persist(path)
            .map_err(|_| MediaRefusal::DigestMismatch)?;
        fs::File::open(directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| MediaRefusal::DigestMismatch)?;
        Ok(path.to_owned())
    }

    fn verify_file(&self, mut file: impl Read) -> Result<(), MediaRefusal> {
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
    pub fn stage(&self, spec: &VmSpec, private: &Path) -> Result<PreparedSpec, MediaRefusal> {
        if spec.architecture != self.architecture || self.architecture != std::env::consts::ARCH {
            return Err(MediaRefusal::ArchitectureMismatch);
        }
        self.disk.verify()?;
        let kernel = self.kernel.copy_into(&private.join("kernel"))?;
        let initrd = self
            .initrd
            .as_ref()
            .map(|pin| pin.copy_into(&private.join("initrd")))
            .transpose()?;
        let boot = ResolvedBoot {
            disk: BootDisk {
                base: self.disk.path.clone(),
                sha256: self.disk.digest,
            },
            boot: Boot::Kernel {
                kernel,
                initrd,
                command_line: self.command_line.clone(),
            },
        };
        spec::host_spec(spec, boot, Network::None).map(PreparedSpec)
    }
}

pub struct Device<D = NativeDriver> {
    driver: Arc<D>,
    store: FileStore,
    instance: InstanceHandle,
    owner: SupervisorToken,
}

impl Device<NativeDriver> {
    pub fn prepare(
        root: &Path,
        applied: AppliedPlacement,
        spec: PreparedSpec,
        trust: ConfigurationInput<'_>,
    ) -> io::Result<Self> {
        let driver = open_driver(applied.target.installation, root, &spec.0)?;
        Device::prepare_with(root, applied, spec, trust, driver)
    }

    /// The installed daemon can re-exec itself to supervise QEMU. The Linux
    /// trial worker is a test harness, so use the installed helper directly.
    // The test executable links this library as a normal dependency.
    #[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
    pub fn prepare_installed_trial(
        root: &Path,
        applied: AppliedPlacement,
        spec: PreparedSpec,
        trust: ConfigurationInput<'_>,
    ) -> io::Result<Self> {
        let driver = qemu_driver(
            applied.target.installation,
            root,
            &spec.0,
            "/usr/lib/canaveral-core/canaveral-supervisor".into(),
        )?;
        Device::prepare_with(root, applied, spec, trust, driver)
    }
}

impl<D: Driver + Send + Sync + 'static> Device<D> {
    pub fn prepare_with(
        root: &Path,
        applied: AppliedPlacement,
        spec: PreparedSpec,
        trust: ConfigurationInput<'_>,
        driver: D,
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
        let driver = Arc::new(driver);
        let instance = driver
            .for_supervisor(&owner)
            .prepare(target.workload, &spec.0)
            .map_err(io::Error::other)?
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
        run: impl for<'a> FnOnce(Binding<'a, D>, &dyn Fn(&RunRef) -> bool) + Send + 'static,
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
    qemu_driver(installation, root, spec, std::env::current_exe()?)
}

#[cfg(target_os = "linux")]
fn qemu_driver(
    installation: Uuid,
    root: &Path,
    spec: &canaveral_vm::VmSpec,
    helper: PathBuf,
) -> io::Result<NativeDriver> {
    QemuDriver::new(Config {
        installation,
        root: root.into(),
        qemu_system: PathBuf::from(format!("/usr/bin/qemu-system-{}", std::env::consts::ARCH)),
        qemu_img: "/usr/bin/qemu-img".into(),
        helper,
        cgroup_subtree: None,
        limits: Limits {
            vcpus: spec.vcpus,
            memory_mib: spec.memory_mib,
        },
        firmware: None,
    })
    .map_err(io::Error::other)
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
        let private = root.path().join("private");
        fs::create_dir(&private).unwrap();
        let media = LinuxMedia {
            architecture: std::env::consts::ARCH.into(),
            disk: file("disk"),
            kernel: file("kernel"),
            initrd: Some(file("initrd")),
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
        let staged = media.stage(&spec, &private).unwrap().0;
        assert_eq!(staged.network, Network::None);
        // Simulate a pin file being replaced after Prepare and before QEMU exec.
        fs::rename(root.path().join("kernel"), root.path().join("old-kernel")).unwrap();
        fs::write(root.path().join("kernel"), b"different").unwrap();
        fs::write(root.path().join("initrd"), b"different").unwrap();
        let Boot::Kernel { kernel, initrd, .. } = staged.boot else {
            panic!("missing private boot");
        };
        assert_eq!(fs::read(kernel).unwrap(), b"kernel");
        assert_eq!(fs::read(initrd.unwrap()).unwrap(), b"initrd");
        spec.architecture = if media.architecture == "aarch64" {
            "x86_64"
        } else {
            "aarch64"
        }
        .into();
        assert!(matches!(
            media.stage(&spec, &private),
            Err(MediaRefusal::ArchitectureMismatch)
        ));
    }
}
