//! The reconciler's workload driver for virtual machines, over any local
//! `canaveral_vm::Driver`. See src/core/compute/README.md, "VM adapter
//! specification".
//!
//! Every operation ID is written to the execution's journal before its
//! engine call. Blocking engine calls run on the blocking pool and are
//! serialised per execution, so an observation never overlaps an effect
//! that a timed-out caller abandoned.

use super::journal::{self, Entry, VmJournal};
use super::media::{MediaRefusal, VmAttachments, VmMedia};
use super::spec::{architecture, host_spec, vm_launch_digest};
use crate::workload_host::{
    DriverFault, DriverObservation, DriverOperation, DriverState, DriverStep, Execution,
    OperationStatus, WorkloadDriver,
};
use canaveral_domain::{
    Collection, Fingerprint, PermanentConfig, PermanentProtection, PermanentSpec,
};
use canaveral_vm::{
    Driver, DriverError, ErrorCode, InstanceHandle, Observation, RunRef, StopOutcome, VmState,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// The VM instance ID of one execution: its installation, object, replica,
/// permit and lifecycle generation.
pub(super) fn instance_id(installation: Uuid, work: Execution) -> Uuid {
    let bytes = serde_json::to_vec(&(
        "vm-instance-v1",
        installation,
        work.object,
        work.replica,
        work.permit.id,
        work.generation(),
    ))
    .expect("serializable execution identity");
    uuid::Builder::from_custom_bytes(
        Fingerprint::of(&bytes).bytes()[..16]
            .try_into()
            .expect("fixed length"),
    )
    .into_uuid()
}

struct Shared<D, M, A> {
    installation: Uuid,
    directory: PathBuf,
    driver: D,
    media: M,
    attachments: A,
    executions: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
}

/// A `WorkloadDriver` for permanent VMs. Staged: composition binds it to
/// the reconciler with the real Storage and Network ports.
pub struct VmWorkloadDriver<D, M, A> {
    shared: Arc<Shared<D, M, A>>,
}

impl<D, M, A> VmWorkloadDriver<D, M, A>
where
    D: Driver + 'static,
    M: VmMedia + 'static,
    A: VmAttachments + 'static,
{
    /// Keep the journals in a Compute-private directory below `state_root`.
    pub fn new(
        installation: Uuid,
        state_root: impl Into<PathBuf>,
        driver: D,
        media: M,
        attachments: A,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                installation,
                directory: state_root.into().join("compute").join("vm"),
                driver,
                media,
                attachments,
                executions: Mutex::default(),
            }),
        }
    }

    /// Run `call` on the blocking pool while holding the execution's lock.
    async fn blocking<T: Send + 'static>(
        &self,
        work: Execution,
        call: impl FnOnce(&Shared<D, M, A>, &mut Context) -> Result<T, DriverFault> + Send + 'static,
    ) -> Result<T, DriverFault> {
        let shared = Arc::clone(&self.shared);
        tokio::task::spawn_blocking(move || {
            let id = instance_id(shared.installation, work);
            let lock = Arc::clone(
                shared
                    .executions
                    .lock()
                    .map_err(|_| DriverFault)?
                    .entry(id)
                    .or_default(),
            );
            let _serial = lock.lock().map_err(|_| DriverFault)?;
            let path = shared.directory.join(format!("{id}.json"));
            let journal: Option<VmJournal> = journal::read(&path).map_err(|_| DriverFault)?;
            if journal
                .as_ref()
                .is_some_and(|journal| journal.work.is_some_and(|known| known != work))
            {
                return Err(DriverFault);
            }
            let mut context = Context {
                id,
                work,
                path,
                journal,
            };
            call(&shared, &mut context)
        })
        .await
        .map_err(|_| DriverFault)?
    }
}

struct Context {
    id: Uuid,
    work: Execution,
    path: PathBuf,
    journal: Option<VmJournal>,
}

impl Context {
    fn journal(&mut self) -> &mut VmJournal {
        let work = self.work;
        self.journal.get_or_insert_with(|| VmJournal {
            work: Some(work),
            ..VmJournal::default()
        })
    }

    fn save(&mut self) -> Result<(), DriverFault> {
        let path = self.path.clone();
        journal::save(&path, self.journal()).map_err(|_| DriverFault)
    }

    /// Write `id` as an unresolved operation before its engine call.
    fn intend(
        &mut self,
        id: Uuid,
        step: DriverStep,
        before: Option<Uuid>,
    ) -> Result<(), DriverFault> {
        self.journal().operations.insert(
            id,
            Entry {
                step,
                applied: false,
                before,
            },
        );
        self.save()
    }

    /// Whether `id` is sealed, already applied or unknown to this journal.
    fn replay(&mut self, id: Uuid) -> Result<Option<()>, DriverFault> {
        let journal = self.journal();
        if journal.sealed.contains(&id) {
            return Err(DriverFault);
        }
        Ok(journal
            .operations
            .get(&id)
            .is_some_and(|entry| entry.applied)
            .then_some(()))
    }
}

fn refused(refusal: MediaRefusal) -> DriverFault {
    tracing::warn!(condition = refusal.code(), "virtual machine launch refused");
    DriverFault
}

/// A started run. A start of an instance that ran before is a restart.
fn start_applied(journal: &mut VmJournal, id: Option<Uuid>, before: Option<Uuid>, run: RunRef) {
    if let Some(id) = id {
        journal.applied(id, DriverStep::Start);
    }
    if before.is_some() {
        journal.restarts = journal.restarts.saturating_add(1);
    }
    journal.run = Some(run);
}

impl<D: Driver, M: VmMedia, A: VmAttachments> Shared<D, M, A> {
    fn create(
        &self,
        context: &mut Context,
        operation: DriverOperation,
        spec: &canaveral_domain::VmSpec,
    ) -> Result<(), DriverFault> {
        let digest = vm_launch_digest(spec);
        let replay = context.replay(operation.id)?;
        let journal = context.journal();
        if journal.launch.is_some_and(|launch| launch != digest) || journal.removed {
            // A changed spec under a replayed ID is never prepared again.
            return Err(DriverFault);
        }
        if journal.handle.is_some() {
            if replay.is_none() && journal.operations.contains_key(&operation.id) {
                journal.applied(operation.id, DriverStep::Create);
                context.save()?;
                return Ok(());
            }
            return replay.ok_or(DriverFault);
        }
        journal.launch = Some(digest);
        context.intend(operation.id, DriverStep::Create, None)?;
        let work = context.work;
        let Collection::Permanent { project, .. } = work.object.collection else {
            return Err(DriverFault);
        };
        let resolved = self
            .media
            .resolve(
                project,
                work,
                &spec.boot,
                architecture(&spec.architecture).map_err(refused)?,
            )
            .map_err(refused)?;
        let host = self
            .attachments
            .volumes(work, &spec.volumes)
            .and_then(|()| self.attachments.network(work))
            .and_then(|network| host_spec(spec, resolved, network));
        let host = match host {
            Ok(host) => host,
            Err(refusal) => {
                self.media.release(work);
                return Err(refused(refusal));
            }
        };
        let prepared = match self.driver.prepare(context.id, &host) {
            Ok(prepared) => prepared,
            Err(error) => {
                // A prepare that may have applied keeps its media until an
                // observation adopts or seals it.
                if !matches!(error, DriverError::OutcomeUnknown(_)) {
                    self.media.release(work);
                }
                return Err(DriverFault);
            }
        };
        let journal = context.journal();
        journal.handle = Some(prepared.instance);
        journal.applied(operation.id, DriverStep::Create);
        context.save()
    }

    fn seal_create(
        &self,
        context: &mut Context,
        operation: DriverOperation,
    ) -> Result<(), DriverFault> {
        if operation.step != DriverStep::Create {
            return Err(DriverFault);
        }
        let journal = context.journal();
        if journal.handle.is_some()
            || journal
                .operations
                .get(&operation.id)
                .is_some_and(|entry| entry.applied)
        {
            return Err(DriverFault);
        }
        let listed = self.driver.list().map_err(|_| DriverFault)?;
        if listed
            .iter()
            .any(|prepared| prepared.instance.id == context.id)
        {
            return Err(DriverFault);
        }
        context.journal().seal(operation.id);
        context.save()
    }

    fn start(&self, context: &mut Context, operation: DriverOperation) -> Result<(), DriverFault> {
        if context.replay(operation.id)?.is_some() {
            return Ok(());
        }
        // Protected launch runs through the self-stop supervisor only.
        if context.work.permit.protection != PermanentProtection::Local {
            return Err(DriverFault);
        }
        let journal = context.journal();
        let handle = journal.handle.clone().ok_or(DriverFault)?;
        let before = journal.run.as_ref().map(|run| run.generation);
        context.intend(operation.id, DriverStep::Start, before)?;
        let run = self.driver.start(&handle).map_err(|_| DriverFault)?;
        start_applied(context.journal(), Some(operation.id), before, run);
        context.save()
    }

    fn stop(&self, context: &mut Context, operation: DriverOperation) -> Result<(), DriverFault> {
        if context.replay(operation.id)?.is_some() {
            return Ok(());
        }
        let run = context.journal().run.clone().ok_or(DriverFault)?;
        context.intend(operation.id, DriverStep::Stop, None)?;
        let stopped = match self.driver.force_stop(&run) {
            Ok(StopOutcome::Stopped) => true,
            Ok(StopOutcome::ExitedUnverified) => self.driver.acknowledge_exit(&run).is_ok(),
            // Only a fresh observation of this run's generation proves a
            // repeated stop.
            Err(DriverError::Refused(ErrorCode::InstanceIsStopped)) => {
                self.driver.observe(&run.instance).is_ok_and(|observed| {
                    observed == Observation::new(VmState::Stopped, Some(run.generation))
                })
            }
            _ => false,
        };
        if !stopped {
            return Err(DriverFault);
        }
        let journal = context.journal();
        journal.stopped = Some(run.generation);
        journal.applied(operation.id, DriverStep::Stop);
        context.save()
    }

    fn destroy(
        &self,
        context: &mut Context,
        operation: DriverOperation,
    ) -> Result<(), DriverFault> {
        if context.replay(operation.id)?.is_some() {
            return Ok(());
        }
        let handle = context.journal().handle.clone().ok_or(DriverFault)?;
        context.intend(operation.id, DriverStep::Destroy, None)?;
        self.driver.destroy(&handle).map_err(|_| DriverFault)?;
        let journal = context.journal();
        journal.removed = true;
        journal.applied(operation.id, DriverStep::Destroy);
        context.save()?;
        self.media.release(context.work);
        Ok(())
    }

    fn observe(
        &self,
        context: &mut Context,
        pending: Option<DriverOperation>,
    ) -> Result<DriverObservation, DriverFault> {
        let work = context.work;
        if context.journal.is_none() {
            // No authoritative record of this execution.
            return Ok(DriverObservation {
                execution: work,
                state: DriverState::Unknown,
                sequence: 0,
                pending: OperationStatus::Indeterminate,
                exits: 0,
                restarts: 0,
            });
        }
        let id = context.id;
        let journal = context.journal();
        let (state, status) = self
            .sample(id, journal, pending)
            .unwrap_or((DriverState::Indeterminate, OperationStatus::Indeterminate));
        // The sequence is assigned at sampling time and persisted with it.
        journal.sequence = journal.sequence.checked_add(1).ok_or(DriverFault)?;
        let observation = DriverObservation {
            execution: work,
            state,
            sequence: journal.sequence,
            pending: if pending.is_some() {
                status
            } else {
                OperationStatus::Applied
            },
            exits: journal.exits,
            restarts: journal.restarts,
        };
        context.save()?;
        Ok(observation)
    }

    /// Sample the engine and resolve `pending`. `None` means the engine
    /// could not answer, which never proves a stop or an absence.
    fn sample(
        &self,
        id: Uuid,
        journal: &mut VmJournal,
        pending: Option<DriverOperation>,
    ) -> Option<(DriverState, OperationStatus)> {
        if journal.handle.is_none() {
            let listed = self.driver.list().ok()?;
            if let Some(prepared) = listed.into_iter().find(|item| item.instance.id == id) {
                // A prepare whose reply was lost. Adopt it only for a create
                // that this journal wrote.
                let creates: Vec<_> = journal.unresolved(DriverStep::Create).collect();
                if creates.is_empty() {
                    return None;
                }
                journal.handle = Some(prepared.instance);
                for create in creates {
                    journal.applied(create, DriverStep::Create);
                }
            }
        }
        let Some(handle) = journal.handle.clone() else {
            // Never prepared: no unresolved create can still arrive.
            for create in journal.unresolved(DriverStep::Create).collect::<Vec<_>>() {
                journal.seal(create);
            }
            let status = resolve(journal, pending, |_, _| None);
            return Some((DriverState::Absent, status));
        };
        let removals = self.driver.pending_removals().ok()?;
        let listed = self.driver.list().ok()?;
        if removals.contains(&handle) {
            // A destroy cut short: files remain and the instance cannot run.
            // The next destroy, under a new ID, finishes the removal.
            for destroy in journal.unresolved(DriverStep::Destroy).collect::<Vec<_>>() {
                journal.seal(destroy);
            }
            let status = resolve(journal, pending, |_, _| None);
            return Some((DriverState::Stopped, status));
        }
        if !listed.iter().any(|item| item.instance == handle) {
            let destroyed = journal.removed || journal.unresolved(DriverStep::Destroy).count() != 0;
            if !destroyed {
                return None;
            }
            if !journal.removed {
                journal.removed = true;
                if let Some(work) = journal.work {
                    self.media.release(work);
                }
            }
            for destroy in journal.unresolved(DriverStep::Destroy).collect::<Vec<_>>() {
                journal.applied(destroy, DriverStep::Destroy);
            }
            let status = resolve(journal, pending, |_, _| None);
            return Some((DriverState::Absent, status));
        }
        if journal.removed {
            return None;
        }
        let mut observed = self.driver.observe(&handle).ok()?;
        if let (VmState::ExitedUnverified, Some(generation)) = (observed.state, observed.generation)
        {
            let run = RunRef {
                instance: handle.clone(),
                generation,
            };
            // Only an acknowledged exit of this generation is an exit.
            self.driver.acknowledge_exit(&run).ok()?;
            if journal.exited != Some(generation) {
                journal.exited = Some(generation);
                journal.exits = journal.exits.saturating_add(1);
            }
            observed = Observation::new(VmState::Stopped, Some(generation));
        }
        let status = resolve(journal, pending, |journal, entry| {
            resolve_listed(journal, &handle, entry, observed)
        });
        let state = map_state(
            observed,
            journal.run.as_ref().map(|run| run.generation),
            journal.exited,
            journal.stopped,
        );
        Some((state, status))
    }
}

/// The reported state of a listed instance. `current` is the run this
/// journal started last, `exited` the generation whose exit was acknowledged
/// and `stopped` the generation a stop of this journal confirmed.
fn map_state(
    observed: Observation,
    current: Option<Uuid>,
    exited: Option<Uuid>,
    stopped: Option<Uuid>,
) -> DriverState {
    match (observed.state, observed.generation) {
        (VmState::Running, generation) if generation == current => {
            DriverState::Running { ready: true }
        }
        // Guest readiness of a paused run is observed separately.
        (VmState::Paused | VmState::Suspended, generation) if generation == current => {
            DriverState::Running { ready: false }
        }
        (VmState::Stopped, None) if current.is_none() => DriverState::Stopped,
        (VmState::Stopped, Some(generation))
            if exited == Some(generation) && stopped != Some(generation) =>
        {
            DriverState::Exited {
                container: None,
                failed: true,
            }
        }
        (VmState::Stopped, generation) if generation == current => DriverState::Stopped,
        // LaunchUnknown, NotOwned, Unknown, installer states, an
        // unacknowledged exit and a generation this journal did not start.
        _ => DriverState::Indeterminate,
    }
}

/// The status of `pending`. A sealed ID or one this journal never wrote did
/// not apply and never will: its engine call was never made, and an
/// abandoned call has finished because observations hold the same lock.
fn resolve(
    journal: &mut VmJournal,
    pending: Option<DriverOperation>,
    unresolved: impl FnOnce(&mut VmJournal, Entry) -> Option<bool>,
) -> OperationStatus {
    let Some(operation) = pending else {
        return OperationStatus::Applied;
    };
    if journal.sealed.contains(&operation.id) {
        return OperationStatus::NotApplied;
    }
    let Some(entry) = journal.operations.get(&operation.id).copied() else {
        journal.seal(operation.id);
        return OperationStatus::NotApplied;
    };
    if entry.applied {
        return OperationStatus::Applied;
    }
    match unresolved(journal, entry) {
        Some(true) => {
            journal.applied(operation.id, entry.step);
            OperationStatus::Applied
        }
        Some(false) => {
            journal.seal(operation.id);
            OperationStatus::NotApplied
        }
        None => OperationStatus::Indeterminate,
    }
}

/// Resolve an unresolved operation on a listed instance from a fresh
/// observation: `Some(true)` applied, `Some(false)` did not, `None` unknown.
fn resolve_listed(
    journal: &mut VmJournal,
    handle: &InstanceHandle,
    entry: Entry,
    observed: Observation,
) -> Option<bool> {
    match entry.step {
        DriverStep::Create => Some(true),
        DriverStep::Start => match (observed.state, observed.generation) {
            (VmState::LaunchUnknown | VmState::NotOwned | VmState::Unknown, _) => None,
            (_, None) => Some(false),
            (_, generation) if generation == entry.before => Some(false),
            (
                VmState::Running | VmState::Paused | VmState::Suspended | VmState::Stopped,
                Some(generation),
            ) => {
                let run = RunRef {
                    instance: handle.clone(),
                    generation,
                };
                start_applied(journal, None, entry.before, run);
                Some(true)
            }
            _ => None,
        },
        DriverStep::Stop => {
            let current = journal.run.as_ref().map(|run| run.generation);
            match observed.state {
                _ if observed.generation != current => None,
                VmState::Stopped => {
                    journal.stopped = observed.generation;
                    Some(true)
                }
                VmState::Running | VmState::Paused => Some(false),
                _ => None,
            }
        }
        // The instance is still listed: its destroy did not apply.
        DriverStep::Destroy => Some(false),
    }
}

impl<D, M, A> WorkloadDriver for VmWorkloadDriver<D, M, A>
where
    D: Driver + 'static,
    M: VmMedia + 'static,
    A: VmAttachments + 'static,
{
    async fn observe(
        &mut self,
        execution: Execution,
        pending: Option<DriverOperation>,
    ) -> Result<DriverObservation, DriverFault> {
        if pending.is_some_and(|operation| operation.execution != execution) {
            return Err(DriverFault);
        }
        self.blocking(execution, move |shared, context| {
            shared.observe(context, pending)
        })
        .await
    }

    async fn create(
        &mut self,
        operation: DriverOperation,
        spec: &PermanentSpec,
    ) -> Result<(), DriverFault> {
        let PermanentConfig::Vm(vm) = &spec.workload else {
            return Err(DriverFault);
        };
        if operation.step != DriverStep::Create {
            return Err(DriverFault);
        }
        let vm = vm.clone();
        self.blocking(operation.execution, move |shared, context| {
            shared.create(context, operation, &vm)
        })
        .await
    }

    async fn seal_create(&mut self, operation: DriverOperation) -> Result<(), DriverFault> {
        self.blocking(operation.execution, move |shared, context| {
            shared.seal_create(context, operation)
        })
        .await
    }

    async fn start(&mut self, operation: DriverOperation) -> Result<(), DriverFault> {
        if operation.step != DriverStep::Start {
            return Err(DriverFault);
        }
        self.blocking(operation.execution, move |shared, context| {
            shared.start(context, operation)
        })
        .await
    }

    async fn stop(&mut self, operation: DriverOperation) -> Result<(), DriverFault> {
        if operation.step != DriverStep::Stop {
            return Err(DriverFault);
        }
        self.blocking(operation.execution, move |shared, context| {
            shared.stop(context, operation)
        })
        .await
    }

    async fn destroy(&mut self, operation: DriverOperation) -> Result<(), DriverFault> {
        if operation.step != DriverStep::Destroy {
            return Err(DriverFault);
        }
        self.blocking(operation.execution, move |shared, context| {
            shared.destroy(context, operation)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::fake::{work, FakeAttachments, FakeMedia};
    use canaveral_domain::{ImageRef, ProjectScope, Resources, VmBoot};
    use canaveral_vm::testing::{Injection, MemoryDriver, Operation, RecoveryCut};

    fn uuid(n: u128) -> Option<Uuid> {
        Some(Uuid::from_u128(n))
    }

    #[test]
    fn observations_map_to_driver_states() {
        use DriverState::{Exited, Indeterminate, Running, Stopped};
        let exited = Exited {
            container: None,
            failed: true,
        };
        let at = |state, generation| Observation::new(state, generation);
        // (observation, current run, acknowledged exit, confirmed stop)
        let table = [
            (at(VmState::Stopped, None), None, None, None, Stopped),
            (
                at(VmState::Running, uuid(1)),
                uuid(1),
                None,
                None,
                Running { ready: true },
            ),
            (
                at(VmState::Paused, uuid(1)),
                uuid(1),
                None,
                None,
                Running { ready: false },
            ),
            (
                at(VmState::Suspended, uuid(1)),
                uuid(1),
                None,
                None,
                Running { ready: false },
            ),
            (at(VmState::Stopped, uuid(1)), uuid(1), None, None, Stopped),
            (
                at(VmState::Stopped, uuid(1)),
                uuid(1),
                uuid(1),
                None,
                exited.clone(),
            ),
            (
                at(VmState::Stopped, uuid(1)),
                uuid(1),
                uuid(1),
                uuid(1),
                Stopped,
            ),
            // An exit of an earlier run is not the current run's state.
            (
                at(VmState::Stopped, uuid(2)),
                uuid(2),
                uuid(1),
                None,
                Stopped,
            ),
            // A run this journal did not start.
            (
                at(VmState::Running, uuid(2)),
                uuid(1),
                None,
                None,
                Indeterminate,
            ),
            (
                at(VmState::Stopped, uuid(2)),
                uuid(1),
                None,
                None,
                Indeterminate,
            ),
            (
                at(VmState::Stopped, None),
                uuid(1),
                None,
                None,
                Indeterminate,
            ),
            // An unacknowledged exit is never stop proof.
            (
                at(VmState::ExitedUnverified, uuid(1)),
                uuid(1),
                None,
                None,
                Indeterminate,
            ),
            (
                at(VmState::LaunchUnknown, uuid(1)),
                uuid(1),
                None,
                None,
                Indeterminate,
            ),
            (at(VmState::NotOwned, None), None, None, None, Indeterminate),
            (
                at(VmState::Unknown, uuid(1)),
                uuid(1),
                None,
                None,
                Indeterminate,
            ),
            (
                at(VmState::Installing, uuid(1)),
                uuid(1),
                None,
                None,
                Indeterminate,
            ),
        ];
        for (observed, current, exit, stop, expected) in table {
            assert_eq!(
                map_state(observed, current, exit, stop),
                expected,
                "{observed:?} current {current:?} exited {exit:?} stopped {stop:?}"
            );
        }
    }

    fn spec() -> PermanentSpec {
        PermanentSpec {
            schema_version: 1,
            name: "vm".into(),
            workload: PermanentConfig::Vm(canaveral_domain::VmSpec {
                architecture: "aarch64".into(),
                resources: Resources {
                    cpu_millicores: 1000,
                    memory_bytes: 1 << 30,
                    ..Resources::default()
                },
                boot: VmBoot::Linux {
                    image: ImageRef {
                        id: Uuid::from_u128(9),
                    },
                },
                volumes: vec![],
                secrets: vec![],
            }),
        }
    }

    fn operation(work: Execution, step: DriverStep) -> DriverOperation {
        DriverOperation {
            execution: work,
            step,
            id: Uuid::new_v4(),
            restart_container: None,
        }
    }

    struct Rig {
        memory: MemoryDriver,
        media: FakeMedia,
        driver: VmWorkloadDriver<MemoryDriver, FakeMedia, FakeAttachments>,
        work: Execution,
        _state: tempfile::TempDir,
    }

    fn rig() -> Rig {
        let installation = Uuid::from_u128(100);
        let memory = MemoryDriver::new(installation);
        let media = FakeMedia::default();
        media.insert(
            ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from_u128(2),
            },
            ImageRef {
                id: Uuid::from_u128(9),
            },
        );
        let state = tempfile::tempdir().unwrap();
        let driver = VmWorkloadDriver::new(
            installation,
            state.path(),
            memory.clone(),
            media.clone(),
            FakeAttachments::default(),
        );
        Rig {
            memory,
            media,
            driver,
            work: work(2, 1),
            _state: state,
        }
    }

    #[tokio::test]
    async fn an_exit_is_reported_only_after_it_is_acknowledged() {
        let mut rig = rig();
        let work = rig.work;
        assert_eq!(
            rig.driver.observe(work, None).await.unwrap().state,
            DriverState::Unknown
        );
        let create = operation(work, DriverStep::Create);
        rig.driver.create(create, &spec()).await.unwrap();
        let observed = rig.driver.observe(work, Some(create)).await.unwrap();
        assert_eq!(
            (observed.state, observed.pending),
            (DriverState::Stopped, OperationStatus::Applied)
        );
        rig.driver
            .start(operation(work, DriverStep::Start))
            .await
            .unwrap();
        let handle = rig.memory.list().unwrap()[0].instance.clone();
        rig.memory
            .interrupt_recovery(&handle, RecoveryCut::GuestExit);
        // The acknowledgement fails once: no exit and no stop proof.
        rig.memory.inject(
            Operation::AcknowledgeExit,
            Injection::Before,
            canaveral_vm::DriverError::OutcomeUnknown(ErrorCode::ScriptedFailure),
        );
        let uncertain = rig.driver.observe(work, None).await.unwrap();
        assert_eq!(uncertain.state, DriverState::Indeterminate);
        assert_eq!(uncertain.exits, 0);
        let exited = rig.driver.observe(work, None).await.unwrap();
        assert_eq!(
            exited.state,
            DriverState::Exited {
                container: None,
                failed: true
            }
        );
        assert_eq!(exited.exits, 1);
        assert!(exited.sequence > uncertain.sequence);
        // The same exit is counted once.
        let again = rig.driver.observe(work, None).await.unwrap();
        assert_eq!((again.exits, again.restarts), (1, 0));
    }

    #[tokio::test]
    async fn a_changed_spec_under_a_replayed_create_is_refused() {
        let mut rig = rig();
        let work = rig.work;
        let create = operation(work, DriverStep::Create);
        rig.driver.create(create, &spec()).await.unwrap();
        rig.driver.create(create, &spec()).await.unwrap();
        let mut changed = spec();
        let PermanentConfig::Vm(vm) = &mut changed.workload else {
            unreachable!()
        };
        vm.resources.cpu_millicores = 2000;
        assert!(rig.driver.create(create, &changed).await.is_err());
        assert_eq!(rig.memory.list().unwrap().len(), 1);
        assert_eq!(rig.media.resolved(), vec![work]);
    }

    #[tokio::test]
    async fn refused_media_prepares_nothing_and_the_create_is_not_applied() {
        let mut rig = rig();
        let work = rig.work;
        rig.media.set_digest_mismatch(true);
        let create = operation(work, DriverStep::Create);
        assert!(rig.driver.create(create, &spec()).await.is_err());
        assert!(rig.memory.list().unwrap().is_empty());
        let observed = rig.driver.observe(work, Some(create)).await.unwrap();
        assert_eq!(
            (observed.state, observed.pending),
            (DriverState::Absent, OperationStatus::NotApplied)
        );
        // The ID is sealed: a delayed retry never prepares.
        rig.media.set_digest_mismatch(false);
        assert!(rig.driver.create(create, &spec()).await.is_err());
        assert!(rig.memory.list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn protected_work_is_refused_before_the_driver_starts_it() {
        let mut rig = rig();
        let mut work = rig.work;
        work.permit.protection = canaveral_domain::PermanentProtection::FailoverProtected;
        let create = operation(work, DriverStep::Create);
        rig.driver.create(create, &spec()).await.unwrap();
        let start = operation(work, DriverStep::Start);
        assert!(rig.driver.start(start).await.is_err());
        let handle = rig.memory.list().unwrap()[0].instance.clone();
        assert_eq!(
            rig.memory.observe(&handle).unwrap(),
            Observation::new(VmState::Stopped, None)
        );
        let observed = rig.driver.observe(work, Some(start)).await.unwrap();
        assert_eq!(observed.pending, OperationStatus::NotApplied);
    }
}
