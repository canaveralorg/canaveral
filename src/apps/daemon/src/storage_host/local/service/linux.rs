use super::{
    acquire_writer, attach_request, detach_request,
    filesystem::{invalid, prepare_ext4, private_mount},
};
use crate::storage_host::{
    local::{diverged, fault, floors, nonzero, LocalVolumeDriver},
    HostResult, ServiceVolumeAdmission, ServiceVolumeDriver, ServiceVolumeRuns, ServiceVolumeScan,
    ServiceVolumeSet, ServiceVolumeStep, StorageHost, VolumeFault,
};
use canaveral_container::{
    registry::RegistryProject, Execution, MemberName, Runtime, VerifiedTool, VolumeMount,
};
use canaveral_domain::{
    permanent_assignment, volume_engine_id, Collection, NodeActor, Object, PermanentWork, Store,
    VolumeCopy, VolumeDispatch, VolumeEngineFloor, VolumeEvent,
};
use canaveral_volume::{linux, Attachment, CopyFloor, Outcome};
use rustix::{
    fs::{self, AtFlags, Mode, OFlags, StatxFlags},
    mount::{self, MountFlags, UnmountFlags},
};
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    os::fd::{AsFd, AsRawFd},
    path::{Path, PathBuf},
    process::Stdio,
};
use uuid::Uuid;

const GUEST_ID: u32 = 65534;

/// A private mount tree visible to containerd and the formatter pinned by
/// the executor's installation. The API daemon does not install this port.
pub struct ServiceMount {
    pub root: PathBuf,
    pub mkfs: VerifiedTool,
}

impl StorageHost<LocalVolumeDriver> {
    /// Drive one enrolled-host page. Keep the same runs with this runtime
    /// through launch, stop, and the final acknowledgement.
    pub async fn scan_local_service_volumes(
        &mut self,
        store: &impl Store,
        runs: &mut ServiceVolumeRuns<ServiceVolume>,
        admission: ServiceVolumeAdmission,
        mount: &ServiceMount,
        runtime: &mut Runtime,
    ) -> HostResult<ServiceVolumeScan> {
        self.scan_service_volumes(store, runs, admission, mount, |work| unpin(runtime, work))
            .await
    }

    /// Only a complete, verified set can go to `replica_spec_with_volumes`.
    /// Keep the slots and runtime pins until confirmed destruction. Rebinding
    /// the same writer after a partial failure reuses its directory pin.
    pub async fn bind_service_volumes(
        &mut self,
        store: &impl Store,
        set: &mut ServiceVolumeSet<ServiceVolume>,
        mount: &ServiceMount,
        runtime: &mut Runtime,
    ) -> HostResult<ServiceVolumeStep<BTreeMap<Uuid, VolumeMount>>> {
        self.prepare_service_bindings(store, set, mount, |holder, member, path| {
            holder.bind(runtime, member, path)
        })
        .await
    }

    /// Ask the same runtime to discard unused directory pins. Its journal
    /// rejects a live or pending execution even with committed stop evidence.
    pub async fn release_service_volumes(
        &mut self,
        store: &impl Store,
        set: &mut ServiceVolumeSet<ServiceVolume>,
        runtime: &mut Runtime,
    ) -> HostResult<ServiceVolumeStep<()>> {
        self.release_service_bindings(store, set, |work| unpin(runtime, work))
            .await
    }
}

pub(crate) fn unpin(runtime: &mut Runtime, work: PermanentWork) -> Result<(), VolumeFault> {
    runtime
        .discard_unused_directory_bindings(execution(work)?)
        .map(|_| ())
        .map_err(diverged)
}

fn execution(work: PermanentWork) -> Result<Execution, VolumeFault> {
    let project = work
        .object
        .collection
        .project()
        .ok_or_else(|| diverged("missing service project"))?;
    Ok(Execution {
        organisation: project.organisation_id.try_into().map_err(diverged)?,
        workload: permanent_assignment(work.object, work.replica)
            .try_into()
            .map_err(diverged)?,
        generation: nonzero(work.generation())?,
        slot: work.replica,
        node_incarnation: nonzero(work.node().incarnation)?,
        permit: Uuid::from_u128(work.permit.id.into())
            .try_into()
            .map_err(diverged)?,
    })
}

impl ServiceVolumeDriver for LocalVolumeDriver {
    type Holder = ServiceVolume;
    type Mount = ServiceMount;

    fn acquire_writer(
        &self,
        node: NodeActor,
        work: PermanentWork,
        object: Object,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<Self::Holder, VolumeFault> {
        self.attach_service_volume(node, work, object, copy, floor)
    }

    fn mount_writer(
        &self,
        holder: &mut Self::Holder,
        mount: &Self::Mount,
    ) -> Result<(), VolumeFault> {
        holder.mount(&mount.root, &mount.mkfs).map(|_| ())
    }

    fn verify_mount(&self, holder: &Self::Holder) -> Result<(), VolumeFault> {
        holder.mounted_path().map(|_| ()).map_err(io_fault)
    }

    fn release_writer(
        &self,
        node: NodeActor,
        holder: &mut Self::Holder,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<(), VolumeFault> {
        self.detach_service_volume(node, holder, copy, floor)
            .map(|_| ())
    }
}

/// An exclusive path attachment held by the service executor. The engine
/// journal retains the writer after a crash. A surviving loop mount retains
/// the locked file description and blocks release even with a stop proof.
pub struct ServiceVolume {
    object: Object,
    work: PermanentWork,
    attachment: Attachment,
    mount: Option<Mount>,
    flush_failed: bool,
}

struct Mount {
    path: PathBuf,
    device: File,
    parent_mount: u64,
    mount_id: Option<u64>,
}

fn committed_dispatch(
    node: NodeActor,
    work: PermanentWork,
    object: Object,
    copy: &VolumeCopy,
    floor: VolumeEngineFloor,
) -> Result<VolumeDispatch, VolumeFault> {
    let Some(dispatch) = copy.dispatch else {
        return Err(diverged("missing service volume dispatch"));
    };
    if !matches!(object.collection, Collection::Volumes { .. })
        || object.collection.project() != work.object.collection.project()
        || volume_engine_id(object) != floor.volume_id
        || copy.id != floor.copy_id
        || copy.node != node
        || copy.stale
        || copy.epoch != floor.epoch
        || copy.engine_generation != floor.generation
        || copy
            .attachment
            .is_none_or(|attachment| attachment.work != work)
    {
        return Err(diverged("wrong committed service volume copy"));
    }
    Ok(dispatch)
}

impl LocalVolumeDriver {
    /// Acquire a fresh writer for a committed path attachment. Replay
    /// after losing the handle holds the copy for stop and recovery.
    pub fn attach_service_volume(
        &self,
        node: NodeActor,
        work: PermanentWork,
        object: Object,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<ServiceVolume, VolumeFault> {
        let dispatch = committed_dispatch(node, work, object, copy, floor)?;
        let request = attach_request(node, work, dispatch, floor)?;
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        let attachment = acquire_writer(engine, request, &floors(&[floor])?)?;
        Ok(ServiceVolume {
            object,
            work,
            attachment,
            mount: None,
            flush_failed: false,
        })
    }

    /// Release only after a committed stop proof, successful writeback and
    /// regular unmount. An unknown or busy mount keeps its writer.
    pub fn detach_service_volume(
        &self,
        node: NodeActor,
        volume: &mut ServiceVolume,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<VolumeEvent, VolumeFault> {
        let dispatch = committed_dispatch(node, volume.work, volume.object, copy, floor)?;
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        let (request, proof) = detach_request(
            node,
            volume.work,
            dispatch,
            floor,
            volume.attachment.identity(),
        )?;
        let floors = floors(&[floor])?;
        volume.unmount().map_err(io_fault)?;
        let handle = volume
            .attachment
            .disk()
            .is_some()
            .then_some(&mut volume.attachment);
        let outcome = engine
            .detach(request, handle, Some(proof), &floors)
            .map_err(fault)?;
        let id = request.identity;
        if outcome
            != Outcome::Detached(CopyFloor::live(id.volume, id.copy, id.generation, id.epoch))
        {
            return Err(diverged(outcome));
        }
        Ok(VolumeEvent::Detached {
            proof_id: dispatch.proof_id,
        })
    }
}

impl ServiceMount {
    pub(crate) fn checked_root(root: &Path) -> io::Result<u64> {
        if root.canonicalize()? != root || !root.is_absolute() {
            return Err(invalid("noncanonical volume mount root"));
        }
        let parent_mount = mount_id(&linux::open_mount_root(root).map_err(io::Error::other)?)?;
        let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
        if !private_mount(&mounts, parent_mount) {
            return Err(invalid("volume mount root needs private propagation"));
        }
        Ok(parent_mount)
    }
}

impl ServiceVolume {
    /// Mount in a private host-mount subtree visible to containerd. Keep the
    /// capability after an error so committed cleanup can release it.
    pub fn mount(&mut self, root: &Path, mkfs: &VerifiedTool) -> Result<VolumeEvent, VolumeFault> {
        if self.mount.is_none() {
            self.mount_new(root, mkfs).map_err(io_fault)?;
        }
        self.mounted_path().map_err(io_fault)?;
        Ok(VolumeEvent::Attached)
    }

    fn mount_new(&mut self, root: &Path, mkfs: &VerifiedTool) -> io::Result<()> {
        let parent_mount = ServiceMount::checked_root(root)?;

        let disk = File::from(
            self.attachment
                .disk()
                .ok_or_else(|| invalid("writer released"))?
                .try_clone_to_owned()?,
        );
        let uuid = Uuid::from(self.attachment.identity().copy);
        prepare_ext4(&disk, uuid, || format_ext4(&disk, uuid, mkfs))?;
        let device = linux::loop_device(disk.as_fd())?;
        let target = tempfile::Builder::new()
            .prefix("service-volume-")
            .tempdir_in(root)?;
        mount::mount(
            format!("/proc/self/fd/{}", device.as_raw_fd()),
            target.path(),
            "ext4",
            MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
            None,
        )?;
        // Never let TempDir recursively clean a mounted filesystem.
        self.mount = Some(Mount {
            path: target.keep(),
            device,
            parent_mount,
            mount_id: None,
        });
        let mount = self.mount.as_mut().expect("installed mount");
        let directory = mount.open_exact()?;
        mount.mount_id = Some(mount_id(&directory)?);
        Ok(())
    }

    fn mounted_path(&self) -> io::Result<&Path> {
        let mount = self
            .mount
            .as_ref()
            .ok_or_else(|| invalid("volume is not mounted"))?;
        if self.flush_failed || mount.mount_id.is_none() {
            return Err(invalid("volume mount is held"));
        }
        mount.open_exact()?;
        Ok(&mount.path)
    }

    /// Bind the mounted writer to the same service permit in containerd.
    pub fn bind(
        &self,
        runtime: &mut Runtime,
        member: &MemberName,
        destination: &str,
    ) -> Result<VolumeMount, VolumeFault> {
        let project = self
            .work
            .object
            .collection
            .project()
            .ok_or_else(|| diverged("missing service project"))?;
        let project = RegistryProject {
            organisation: project.organisation_id.try_into().map_err(diverged)?,
            project: project.project_id.try_into().map_err(diverged)?,
        };
        runtime
            .bind_service_directory(
                project,
                execution(self.work)?,
                member,
                destination,
                self.mounted_path().map_err(io_fault)?,
                self.object.id,
            )
            .map_err(diverged)
    }

    fn unmount(&mut self) -> io::Result<()> {
        if self.flush_failed {
            return Err(invalid("volume writeback failed"));
        }
        let Some(mount) = self.mount.as_ref() else {
            return Ok(());
        };
        let directory = mount.open_exact()?;
        if let Err(error) = fs::syncfs(&directory) {
            self.flush_failed = true;
            return Err(error.into());
        }
        drop(directory);
        mount::unmount(&mount.path, UnmountFlags::empty())?;
        let mount = self.mount.take().expect("unmounted");
        drop(mount.device);
        if let Err(error) = std::fs::remove_dir(&mount.path) {
            tracing::warn!(kind = ?error.kind(), "could not remove empty service volume mountpoint");
        }
        Ok(())
    }
}

impl Mount {
    fn open_exact(&self) -> io::Result<File> {
        let directory = open_directory(&self.path)?;
        let id = mount_id(&directory)?;
        let actual = fs::fstat(&directory)?;
        let expected = fs::fstat(&self.device)?;
        if id == self.parent_mount
            || self.mount_id.is_some_and(|previous| previous != id)
            || actual.st_dev != expected.st_rdev
            || actual.st_uid != GUEST_ID
        {
            return Err(invalid("service volume mount identity changed"));
        }
        Ok(directory)
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    Ok(fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

fn mount_id(file: &File) -> io::Result<u64> {
    let stat = fs::statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    if stat.stx_mask & StatxFlags::MNT_ID.bits() == 0 || stat.stx_mnt_id == 0 {
        return Err(invalid("mount identity unavailable"));
    }
    Ok(stat.stx_mnt_id)
}

fn format_ext4(disk: &File, uuid: Uuid, mkfs: &VerifiedTool) -> io::Result<()> {
    // Stdin keeps the original locked description open in the formatter,
    // including if the supervising process dies during initialization.
    let status = mkfs
        .command()
        .map_err(io::Error::other)?
        .env_clear()
        // The verified executable can be mke2fs itself. Its default is
        // independent of the mkfs.ext4 symlink used to find it.
        .args(["-t", "ext4", "-O", "extent"])
        .args(["-F", "-q", "-m", "0", "-U"])
        .arg(uuid.to_string())
        .args(["-E", "nodiscard,lazy_journal_init=0,root_owner=65534:65534"])
        .arg("/proc/self/fd/0")
        .stdin(Stdio::from(disk.try_clone()?))
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(
            "could not initialize service volume filesystem",
        ));
    }
    Ok(())
}

fn io_fault(error: io::Error) -> VolumeFault {
    VolumeFault::Engine(error.to_string())
}
