//! Local execution of committed Linux sandbox leases.

use super::{journal, spec, MediaRefusal, ResolvedBoot};
use canaveral_domain::{
    EphemeralKind, EphemeralRequest, EphemeralState, Fingerprint, ImageSource, NodeActor,
    ProjectScope, Timestamp, Version, WorkloadKind,
};
use canaveral_vm::{
    Architecture, Boot, ContinuousInstant, Driver, DriverError, InstanceHandle, Network, Probe,
    RunRef, StopOutcome, SupervisorToken, VmSpec, VmState,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const MIB: u64 = 1 << 20;

/// An operator-provisioned installation image. The paths name trusted host
/// files. Request image names are only catalog keys.
pub struct InstallationImage {
    pub project: ProjectScope,
    pub name: String,
    pub architecture: Architecture,
    pub media: ResolvedBoot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseProgress {
    /// Firecracker reports this generation running with a watchdog armed.
    Ready { startup: Duration },
    /// A launch still has an unresolved driver outcome.
    Pending,
    /// An ending lease has no VM or files left to reclaim.
    Removed,
    /// A lease stopped or expired locally and its disposal is confirmed.
    Failed,
}

#[derive(Debug)]
pub enum LeaseError {
    WrongAssignment,
    StaleRequest,
    MissingJournal,
    EngineUnavailable,
    OwnershipUnconfirmed,
    Media(MediaRefusal),
    State(io::Error),
    Driver(DriverError),
}

impl From<io::Error> for LeaseError {
    fn from(error: io::Error) -> Self {
        Self::State(error)
    }
}

impl From<DriverError> for LeaseError {
    fn from(error: DriverError) -> Self {
        Self::Driver(error)
    }
}

trait Provider: Send + Sync {
    fn probe(&self) -> canaveral_vm::Result<Probe>;
    fn now(&self) -> canaveral_vm::Result<ContinuousInstant>;
    fn scoped(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_>;
    fn prepare(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
        spec: &VmSpec,
        disk_bytes: u64,
    ) -> canaveral_vm::Result<InstanceHandle>;
    fn start_paused(
        &self,
        instance: &InstanceHandle,
        owner: &SupervisorToken,
        due: ContinuousInstant,
    ) -> canaveral_vm::Result<RunRef>;
    fn recover_for_cleanup(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
    ) -> canaveral_vm::Result<Option<InstanceHandle>>;
}

#[cfg(target_os = "linux")]
impl Provider for canaveral_vm::firecracker::FirecrackerDriver {
    fn probe(&self) -> canaveral_vm::Result<Probe> {
        Driver::probe(self)
    }

    fn now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        self.continuous_now()
    }

    fn scoped(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_> {
        self.for_supervisor(owner)
    }

    fn prepare(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
        spec: &VmSpec,
        disk_bytes: u64,
    ) -> canaveral_vm::Result<InstanceHandle> {
        self.prepare_sandbox(id, owner, spec, disk_bytes)
            .map(|prepared| prepared.instance)
    }

    fn start_paused(
        &self,
        instance: &InstanceHandle,
        owner: &SupervisorToken,
        due: ContinuousInstant,
    ) -> canaveral_vm::Result<RunRef> {
        self.start_sandbox_paused(instance, owner, due)
    }

    fn recover_for_cleanup(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
    ) -> canaveral_vm::Result<Option<InstanceHandle>> {
        self.recover_sandbox_for_cleanup(id, owner)
    }
}

/// Host adapter for a single node incarnation. Only the local reconciler may
/// call it with committed records. Operations are synchronous.
pub struct LinuxMicroVm {
    root: PathBuf,
    node: NodeActor,
    images: Vec<InstallationImage>,
    provider: Box<dyn Provider>,
}

#[derive(Deserialize, Serialize)]
struct Record {
    project: ProjectScope,
    request_id: Uuid,
    generation: u64,
    lease_id: Uuid,
    node: NodeActor,
    spec: Fingerprint,
    version: Version,
    owner: SupervisorToken,
    started_at: ContinuousInstant,
    host_spec: Option<VmSpec>,
    cutoff: Cutoff,
    phase: Phase,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Cutoff {
    committed: Timestamp,
    local: ContinuousInstant,
    epoch: Version,
    pending: bool,
}

#[derive(Clone, Deserialize, Serialize)]
enum Phase {
    Preparing,
    Starting(InstanceHandle),
    Resuming(RunRef),
    Running {
        run: RunRef,
        startup: Duration,
    },
    Removing {
        instance: Option<InstanceHandle>,
        generation: Option<Uuid>,
    },
    Removed,
}

impl Phase {
    fn generation(&self) -> Option<Uuid> {
        match self {
            Self::Resuming(run) | Self::Running { run, .. } => Some(run.generation),
            Self::Removing { generation, .. } => *generation,
            _ => None,
        }
    }

    fn instance(&self) -> Option<InstanceHandle> {
        match self {
            Self::Starting(instance) => Some(instance.clone()),
            Self::Resuming(run) | Self::Running { run, .. } => Some(run.instance.clone()),
            Self::Removing { instance, .. } => instance.clone(),
            Self::Preparing | Self::Removed => None,
        }
    }
}

impl LinuxMicroVm {
    #[cfg(target_os = "linux")]
    pub fn firecracker(
        journal_root: PathBuf,
        node: NodeActor,
        images: Vec<InstallationImage>,
        config: canaveral_vm::firecracker::Config,
    ) -> Result<Self, LeaseError> {
        let driver = canaveral_vm::firecracker::FirecrackerDriver::new(config)?;
        Self::new(journal_root, node, images, Box::new(driver))
    }

    #[cfg(any(target_os = "linux", test))]
    fn new(
        root: PathBuf,
        node: NodeActor,
        images: Vec<InstallationImage>,
        provider: Box<dyn Provider>,
    ) -> Result<Self, LeaseError> {
        if !root.is_absolute() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)?;
        let metadata = root.symlink_metadata()?;
        if !metadata.is_dir()
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o077 != 0
        {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        }
        Ok(Self {
            root,
            node,
            images,
            provider,
        })
    }

    /// Probe before admitting Linux sandbox work to this node.
    pub fn probe(&self) -> Result<Probe, LeaseError> {
        let probe = self.provider.probe()?;
        if !probe.accelerator_present
            || !probe.supervised_deadlines
            || probe.architectures.is_empty()
        {
            return Err(LeaseError::EngineUnavailable);
        }
        Ok(probe)
    }

    /// Take this sample immediately before reading the authoritative lease and
    /// its committed clock. A later host sample could lengthen the lease by
    /// time spent in the read, queue or driver.
    pub fn clock_sample(&self) -> Result<ContinuousInstant, LeaseError> {
        Ok(self.provider.now()?)
    }

    /// Reconcile a fresh authoritative request. `sampled_at` is from this
    /// host's `clock_sample` immediately before the same committed read.
    pub fn reconcile(
        &self,
        request: &EphemeralRequest,
        committed_now: Timestamp,
        sampled_at: ContinuousInstant,
    ) -> Result<LeaseProgress, LeaseError> {
        let lease = request.lease.ok_or(LeaseError::WrongAssignment)?;
        if request.spec.kind != EphemeralKind::LinuxSandbox || lease.node != self.node {
            return Err(LeaseError::WrongAssignment);
        }
        let ending = matches!(
            request.state,
            EphemeralState::Released
                | EphemeralState::Expired
                | EphemeralState::Preempted
                | EphemeralState::Destroyed
        );
        if !ending && !request.state.running() {
            return Err(LeaseError::WrongAssignment);
        }
        let _lock = self.lock(lease.id)?;
        let path = self.root.join(format!("{}.json", lease.id));
        let fingerprint =
            Fingerprint::of(&serde_json::to_vec(&request.spec).map_err(io::Error::other)?);
        let now = self.clock_sample()?;
        if committed_now < lease.admitted_at || sampled_at > now {
            return Err(LeaseError::StaleRequest);
        }
        let deadline = lease
            .notice_deadline
            .map_or(lease.deadline, |notice| notice.min(lease.deadline));
        let remaining = deadline.saturating_sub(committed_now);
        if lease.deadline > lease.max_deadline || lease.deadline < lease.admitted_at {
            return Err(LeaseError::StaleRequest);
        }
        let local = sampled_at
            .checked_add(Duration::from_secs(remaining))
            .ok_or(LeaseError::StaleRequest)?;
        let mut record = if let Some(record) = journal::read::<Record>(&path)? {
            if record.project != request.project
                || record.request_id != request.id
                || record.generation != request.generation
                || record.lease_id != lease.id
                || record.node != lease.node
                || record.spec != fingerprint
            {
                return Err(LeaseError::WrongAssignment);
            }
            if request.version < record.version
                || (request.version == record.version && deadline != record.cutoff.committed)
            {
                return Err(LeaseError::StaleRequest);
            }
            record
        } else {
            if !ending && request.state != EphemeralState::Admitted {
                return Err(LeaseError::MissingJournal);
            }
            Record {
                project: request.project,
                request_id: request.id,
                generation: request.generation,
                lease_id: lease.id,
                node: lease.node,
                spec: fingerprint,
                version: request.version,
                owner: SupervisorToken::issue(),
                started_at: sampled_at,
                host_spec: if ending || lease.fenced || local <= now {
                    None
                } else {
                    Some(self.host_spec(request)?)
                },
                cutoff: Cutoff {
                    committed: deadline,
                    local,
                    epoch: request.version,
                    pending: true,
                },
                phase: Phase::Preparing,
            }
        };
        let out_of_time = remaining == 0 || local <= now || record.cutoff.local <= now;
        let cleanup = ending || lease.fenced || out_of_time;
        let changed_deadline =
            request.version > record.version && deadline != record.cutoff.committed;
        if changed_deadline || (!cleanup && local < record.cutoff.local) {
            record.cutoff = Cutoff {
                committed: deadline,
                local,
                epoch: request.version,
                pending: true,
            };
        }
        record.version = request.version;
        if cleanup || matches!(record.phase, Phase::Removing { .. } | Phase::Removed) {
            self.remove(&path, &mut record)?;
            return Ok(if ending {
                LeaseProgress::Removed
            } else {
                LeaseProgress::Failed
            });
        }

        // A saved launch plan must still satisfy the current lease network policy.
        if matches!(record.phase, Phase::Preparing)
            && record
                .host_spec
                .as_ref()
                .is_some_and(|spec| spec.network != Network::None)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Linux microVM leases require a disconnected network",
            )
            .into());
        }

        journal::save(&path, &record)?;
        let driver = self.provider.scoped(&record.owner);
        match record.phase.clone() {
            Phase::Preparing => {
                if request.state != EphemeralState::Admitted {
                    return Err(LeaseError::MissingJournal);
                }
                let spec = record
                    .host_spec
                    .as_ref()
                    .ok_or(LeaseError::MissingJournal)?;
                let instance = self.provider.prepare(
                    lease.id,
                    &record.owner,
                    spec,
                    request.spec.resources.disk_bytes,
                )?;
                record.host_spec = None;
                record.phase = Phase::Starting(instance.clone());
                journal::save(&path, &record)?;
                if self.clock_sample()? >= record.cutoff.local {
                    self.remove(&path, &mut record)?;
                    return Ok(LeaseProgress::Failed);
                }
                self.provider
                    .start_paused(&instance, &record.owner, record.cutoff.local)?;
                self.recover_start(&*driver, &path, &mut record, instance)
            }
            Phase::Starting(instance) => self.recover_start(&*driver, &path, &mut record, instance),
            Phase::Resuming(run) => self.confirm_running(&*driver, &path, &mut record, run),
            Phase::Running { run, startup } => {
                let observed = driver.observe(&run.instance)?;
                if observed.generation == Some(run.generation) && observed.state == VmState::Running
                {
                    self.arm(&*driver, &path, &mut record, &run)?;
                    return Ok(LeaseProgress::Ready { startup });
                }
                self.finish_inactive(&path, &mut record, observed.state)
            }
            Phase::Removing { .. } | Phase::Removed => unreachable!("cleanup handled above"),
        }
    }

    fn host_spec(&self, request: &EphemeralRequest) -> Result<VmSpec, LeaseError> {
        let invalid = LeaseError::Media(MediaRefusal::InvalidShape);
        request
            .spec
            .validate(request.project)
            .map_err(|_| LeaseError::Media(MediaRefusal::InvalidShape))?;
        let resources = request.spec.resources;
        if request.spec.workload_kind != WorkloadKind::General
            || request.spec.image_source != ImageSource::Installation
            || !request.spec.access.is_empty()
            || resources.gpu_memory_bytes != 0
            || resources.cpu_millicores == 0
            || !resources.cpu_millicores.is_multiple_of(1000)
            || resources.memory_bytes == 0
            || !resources.memory_bytes.is_multiple_of(MIB)
            || resources.disk_bytes == 0
            || !resources.disk_bytes.is_multiple_of(512)
        {
            return Err(invalid);
        }
        let architecture =
            spec::architecture(&request.spec.architecture).map_err(LeaseError::Media)?;
        let probe = self.probe()?;
        let vcpus = resources.cpu_millicores / 1000;
        let memory_mib = resources.memory_bytes / MIB;
        if !probe.architectures.contains(&architecture)
            || vcpus > u64::from(probe.limits.vcpus)
            || memory_mib > probe.limits.memory_mib
        {
            return Err(invalid);
        }
        let mut images = self.images.iter().filter(|image| {
            image.project == request.project
                && image.name == request.spec.image
                && image.architecture == architecture
        });
        let image = images
            .next()
            .ok_or(LeaseError::Media(MediaRefusal::ImageMissing))?;
        if images.next().is_some() || !matches!(image.media.boot, Boot::Kernel { .. }) {
            return Err(invalid);
        }
        Ok(VmSpec {
            architecture,
            vcpus: vcpus as u16,
            memory_mib,
            disk: image.media.disk.clone(),
            boot: image.media.boot.clone(),
            network: Network::None,
            serial_log: false,
            agent_channel: false,
            additional_devices: Vec::new(),
        })
    }

    fn lock(&self, lease_id: Uuid) -> Result<File, LeaseError> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(
                self.root
                    .join(format!(".lock-{:02x}", lease_id.as_bytes()[0])),
            )?;
        file.try_lock().map_err(io::Error::from)?;
        Ok(file)
    }

    fn recover_start(
        &self,
        driver: &dyn Driver,
        path: &Path,
        record: &mut Record,
        instance: InstanceHandle,
    ) -> Result<LeaseProgress, LeaseError> {
        let observed = driver.observe(&instance)?;
        if let (VmState::Paused, Some(generation)) = (observed.state, observed.generation) {
            let run = RunRef {
                instance,
                generation,
            };
            self.arm(driver, path, record, &run)?;
            record.phase = Phase::Resuming(run.clone());
            journal::save(path, record)?;
            driver.resume(&run)?;
            return self.confirm_running(driver, path, record, run);
        }
        self.finish_inactive(path, record, observed.state)
    }

    fn confirm_running(
        &self,
        driver: &dyn Driver,
        path: &Path,
        record: &mut Record,
        run: RunRef,
    ) -> Result<LeaseProgress, LeaseError> {
        let observed = driver.observe(&run.instance)?;
        if observed.generation != Some(run.generation) || observed.state != VmState::Running {
            if observed.generation == Some(run.generation) && observed.state == VmState::Paused {
                // A resume may have been submitted before the crash. Never issue it twice.
                self.remove(path, record)?;
                return Ok(LeaseProgress::Failed);
            }
            return self.finish_inactive(path, record, observed.state);
        }
        self.arm(driver, path, record, &run)?;
        let startup = self
            .clock_sample()?
            .elapsed()
            .saturating_sub(record.started_at.elapsed());
        record.phase = Phase::Running { run, startup };
        journal::save(path, record)?;
        Ok(LeaseProgress::Ready { startup })
    }

    fn arm(
        &self,
        driver: &dyn Driver,
        path: &Path,
        record: &mut Record,
        run: &RunRef,
    ) -> Result<(), LeaseError> {
        if record.cutoff.local <= self.clock_sample()? {
            return Err(LeaseError::StaleRequest);
        }
        if record.cutoff.pending {
            driver.arm_deadline(run, record.cutoff.local, record.cutoff.epoch)?;
            record.cutoff.pending = false;
            journal::save(path, record)?;
        }
        Ok(())
    }

    fn finish_inactive(
        &self,
        path: &Path,
        record: &mut Record,
        state: VmState,
    ) -> Result<LeaseProgress, LeaseError> {
        match state {
            VmState::Stopped | VmState::ExitedUnverified => {
                self.remove(path, record)?;
                Ok(LeaseProgress::Failed)
            }
            VmState::NotOwned => Err(LeaseError::OwnershipUnconfirmed),
            _ => Ok(LeaseProgress::Pending),
        }
    }

    fn remove(&self, path: &Path, record: &mut Record) -> Result<(), LeaseError> {
        if matches!(record.phase, Phase::Removed) {
            return Ok(());
        }
        let expected = record.phase.instance();
        let generation = record.phase.generation();
        record.phase = Phase::Removing {
            instance: expected.clone(),
            generation,
        };
        journal::save(path, record)?;
        if let Some(instance) = self
            .provider
            .recover_for_cleanup(record.lease_id, &record.owner)?
        {
            if instance.id != record.lease_id || expected.is_some_and(|handle| handle != instance) {
                return Err(LeaseError::OwnershipUnconfirmed);
            }
            let driver = self.provider.scoped(&record.owner);
            let observed = driver.observe(&instance)?;
            if observed.state == VmState::NotOwned
                || generation.is_some_and(|generation| observed.generation != Some(generation))
            {
                return Err(LeaseError::OwnershipUnconfirmed);
            }
            if observed.state != VmState::Stopped {
                let generation = observed
                    .generation
                    .ok_or(LeaseError::OwnershipUnconfirmed)?;
                let run = RunRef {
                    instance: instance.clone(),
                    generation,
                };
                let stopped = match observed.state {
                    VmState::ExitedUnverified => StopOutcome::ExitedUnverified,
                    _ => driver.force_stop(&run)?,
                };
                match stopped {
                    StopOutcome::Stopped => (),
                    StopOutcome::ExitedUnverified => driver.acknowledge_exit(&run)?,
                    _ => return Err(LeaseError::OwnershipUnconfirmed),
                }
                let proof = driver.observe(&instance)?;
                if proof.state != VmState::Stopped || proof.generation != Some(generation) {
                    return Err(LeaseError::OwnershipUnconfirmed);
                }
            }
            driver.destroy(&instance)?;
        }
        record.phase = Phase::Removed;
        journal::save(path, record)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
