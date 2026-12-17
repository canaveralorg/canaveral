//! Reusable contract checks and a portable in-memory driver.

use crate::{authorize_supervisor, SupervisorToken};
use crate::{
    Architecture, ContinuousInstant, Driver, DriverError, ErrorCode, InstanceHandle, Limits,
    Observation, Prepared, Probe, ReservedRun, Result, RunRef, StopOutcome, VmSpec, VmState,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Validate the same proof a native helper checks, for wire fixtures.
pub fn verify_supervisor(verifier: Option<[u8; 32]>, token: Option<SupervisorToken>) -> Result<()> {
    authorize_supervisor(verifier, token)
}
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum LaunchCut {
    AfterIntent,
    AfterSpawnBeforeProcessRecord,
    AfterIdentityBeforeExec,
    AfterExecutionBeforeAck,
}

#[derive(Clone, Copy, Debug)]
pub enum RecoveryCut {
    ExpireUnlaunchedIntent,
    RebootWithUnlaunchedIntent,
    RebootWithRunningGuest,
    GuestExit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopCut {
    LoseHaltProof,
    ObscureExit,
}

pub trait Fixture {
    type Driver: Driver;

    fn reopen(&self) -> Self::Driver;
    fn foreign(&self) -> Self::Driver;
    fn spec(&self, id: Uuid) -> VmSpec;
    fn interrupt_launch(&self, cut: LaunchCut);
    fn interrupt_recovery(&self, instance: &InstanceHandle, cut: RecoveryCut);
    fn set_stop_cut(&self, run: &RunRef, cut: Option<StopCut>);
    fn process_has_exited(&self, run: &RunRef) -> bool;
    fn supervisor_token(&self) -> SupervisorToken {
        SupervisorToken::issue()
    }
    fn check_start_of_paused_run(&self, run: &RunRef) {
        assert_eq!(self.reopen().start(&run.instance).unwrap(), *run);
    }
    /// Make the next destroy stop after it detached the instance, as a
    /// crash would. Returns false where the fixture cannot interrupt one.
    fn interrupt_destroy(&self) -> bool {
        false
    }
}

fn reference(instance: &InstanceHandle, observed: Observation) -> RunRef {
    RunRef {
        instance: instance.clone(),
        generation: observed.generation.expect("expected a run generation"),
    }
}

#[cfg(test)]
pub(crate) fn assert_owner_golden<T: serde::de::DeserializeOwned + Serialize>(
    driver: &str,
    has_verifier: impl Fn(&T) -> bool,
) {
    use crate::OwnerFile;
    let records: serde_json::Value =
        serde_json::from_str(include_str!("../tests/supervised-owner-v1.json")).unwrap();
    let expected = &records[driver];
    assert!(serde_json::from_value::<T>(expected.clone()).is_err());
    let protected: OwnerFile<T> = serde_json::from_value(expected.clone()).unwrap();
    let protected = protected.into_record(&has_verifier).unwrap();
    assert_eq!(
        serde_json::to_value(OwnerFile::new(protected, true)).unwrap(),
        *expected
    );
    // An ordinary record is the same record without a verifier or envelope.
    let mut ordinary = expected["protected_owner_v1"].clone();
    ordinary
        .as_object_mut()
        .unwrap()
        .remove("supervisor_verifier");
    let unprotected: OwnerFile<T> = serde_json::from_value(ordinary.clone()).unwrap();
    let unprotected = unprotected.into_record(&has_verifier).unwrap();
    assert_eq!(
        serde_json::to_value(OwnerFile::new(unprotected, false)).unwrap(),
        ordinary
    );
    // A protected envelope without a verifier is refused.
    let malformed: OwnerFile<T> =
        serde_json::from_value(serde_json::json!({"protected_owner_v1": ordinary})).unwrap();
    assert!(malformed.into_record(has_verifier).is_err());
}

pub fn driver_conformance(fixture: &impl Fixture) {
    use VmState::*;

    let id = Uuid::new_v4();
    let spec = fixture.spec(id);
    let probe = fixture.reopen().probe().unwrap();
    assert!(probe.architectures.contains(&spec.architecture));
    assert!(probe.limits.vcpus >= spec.vcpus);
    assert!(probe.limits.memory_mib >= spec.memory_mib);

    let prepared = fixture.reopen().prepare(id, &spec).unwrap();
    let instance = &prepared.instance;
    let observe = || fixture.reopen().observe(instance).unwrap();
    assert_eq!(fixture.reopen().list().unwrap(), vec![prepared.clone()]);
    assert!(fixture.foreign().list().unwrap().is_empty());
    assert_eq!(observe(), Observation::new(Stopped, None));
    assert_eq!(fixture.reopen().prepare(id, &spec).unwrap(), prepared);
    assert_eq!(prepared.serial_log.is_some(), spec.serial_log);
    assert_eq!(prepared.agent_socket.is_some(), spec.agent_channel);
    let mut changed = spec.clone();
    changed.memory_mib += 1;
    assert!(matches!(
        fixture.reopen().prepare(id, &changed),
        Err(DriverError::Refused(_))
    ));
    assert!(matches!(
        fixture.foreign().prepare(id, &spec),
        Err(DriverError::Refused(_))
    ));

    for (cut, state) in [
        (LaunchCut::AfterIntent, LaunchUnknown),
        (LaunchCut::AfterSpawnBeforeProcessRecord, LaunchUnknown),
        (LaunchCut::AfterIdentityBeforeExec, ExitedUnverified),
        (LaunchCut::AfterExecutionBeforeAck, Running),
    ] {
        eprintln!("conformance launch cut {cut:?}");
        fixture.interrupt_launch(cut);
        assert!(matches!(
            fixture.reopen().start(instance),
            Err(DriverError::OutcomeUnknown(_))
        ));
        let observed = observe();
        assert_eq!(observed.state, state);
        let run = reference(instance, observed);
        let stopped = fixture.reopen().force_stop(&run).unwrap();
        if state == ExitedUnverified {
            assert_eq!(stopped, StopOutcome::ExitedUnverified);
            assert!(matches!(
                fixture.reopen().start(instance),
                Err(DriverError::Refused(_))
            ));
            fixture.reopen().acknowledge_exit(&run).unwrap();
        } else {
            assert_eq!(stopped, StopOutcome::Stopped);
        }
        assert_eq!(observe().state, Stopped);
    }

    for cut in [
        RecoveryCut::ExpireUnlaunchedIntent,
        RecoveryCut::RebootWithUnlaunchedIntent,
    ] {
        eprintln!("conformance recovery cut {cut:?}");
        fixture.interrupt_launch(LaunchCut::AfterIntent);
        assert!(fixture.reopen().start(instance).is_err());
        let stale = reference(instance, observe());
        fixture.interrupt_recovery(instance, cut);
        assert_eq!(observe().state, Stopped);
        let next = fixture.reopen().start(instance).unwrap();
        assert_ne!(next, stale);
        fixture.reopen().force_stop(&next).unwrap();
    }

    let run = fixture.reopen().start(instance).unwrap();
    assert_eq!(fixture.reopen().start(instance).unwrap(), run);
    assert_eq!(observe(), Observation::new(Running, Some(run.generation)));
    assert!(matches!(
        fixture.reopen().destroy(instance),
        Err(DriverError::Refused(_))
    ));
    let foreign = fixture.foreign();
    assert_eq!(foreign.observe(instance).unwrap().state, NotOwned);
    assert!(matches!(foreign.pause(&run), Err(DriverError::Refused(_))));
    assert!(matches!(foreign.resume(&run), Err(DriverError::Refused(_))));
    assert!(matches!(
        foreign.force_stop(&run),
        Err(DriverError::Refused(_))
    ));
    assert!(matches!(
        foreign.destroy(instance),
        Err(DriverError::Refused(_))
    ));
    fixture.reopen().pause(&run).unwrap();
    assert_eq!(observe().state, Paused);
    fixture.check_start_of_paused_run(&run);
    assert_eq!(observe().state, Paused);
    fixture.reopen().resume(&run).unwrap();
    assert_eq!(observe().state, Running);

    let driver = fixture.reopen();
    for _ in 0..2 {
        let start = Instant::now();
        assert_eq!(driver.force_stop(&run), Ok(StopOutcome::Stopped));
        assert!(start.elapsed() <= driver.stop_bound());
        assert_eq!(observe().state, Stopped);
    }

    let second = if probe.supervised_deadlines {
        let next = fixture.reopen().start_paused(instance).unwrap();
        assert_eq!(observe().state, Paused);
        assert!(matches!(
            fixture.reopen().resume(&next),
            Err(DriverError::Refused(ErrorCode::DeadlineRequired))
        ));
        let until = fixture
            .reopen()
            .continuous_now()
            .unwrap()
            .checked_add(Duration::from_secs(30))
            .unwrap();
        assert_eq!(
            fixture.reopen().arm_deadline(&run, until, 3),
            Err(DriverError::Refused(ErrorCode::StaleRun))
        );
        fixture.reopen().arm_deadline(&next, until, 2).unwrap();
        assert_eq!(
            fixture.reopen().start(instance),
            Err(DriverError::Refused(ErrorCode::DeadlineRequired))
        );
        assert_eq!(
            fixture.reopen().arm_deadline(&next, until, 1),
            Err(DriverError::Refused(ErrorCode::DeadlineEpochStale))
        );
        fixture.reopen().resume(&next).unwrap();
        next
    } else {
        fixture.reopen().start(instance).unwrap()
    };
    assert_ne!(run, second);
    assert_eq!(
        fixture.reopen().acknowledge_exit(&run),
        Err(DriverError::Refused(ErrorCode::StaleRun))
    );
    assert_eq!(
        fixture.reopen().pause(&run),
        Err(DriverError::Refused(ErrorCode::StaleRun))
    );
    assert_eq!(
        fixture.reopen().resume(&run),
        Err(DriverError::Refused(ErrorCode::StaleRun))
    );
    assert_eq!(
        fixture.reopen().force_stop(&run),
        Err(DriverError::Refused(ErrorCode::StaleRun))
    );
    assert_eq!(observe().state, Running);

    fixture.interrupt_recovery(instance, RecoveryCut::GuestExit);
    assert_eq!(observe().state, ExitedUnverified);
    assert_eq!(
        fixture.reopen().force_stop(&second),
        Ok(StopOutcome::ExitedUnverified)
    );
    fixture.reopen().acknowledge_exit(&second).unwrap();
    let third = fixture.reopen().start(instance).unwrap();
    assert_ne!(second, third);
    fixture.interrupt_recovery(instance, RecoveryCut::RebootWithRunningGuest);
    assert_eq!(observe().state, Stopped);
    assert_eq!(
        fixture.reopen().force_stop(&third),
        Ok(StopOutcome::Stopped)
    );
    for cut in [
        None,
        Some(StopCut::LoseHaltProof),
        Some(StopCut::ObscureExit),
    ] {
        eprintln!("conformance stop cut {cut:?}");
        let live = fixture.reopen().start(instance).unwrap();
        assert!(!fixture.process_has_exited(&live));
        fixture.set_stop_cut(&live, cut);
        let stopped = fixture.reopen().force_stop(&live);
        match cut {
            None => {
                assert_eq!(stopped, Ok(StopOutcome::Stopped));
                assert_eq!(observe().state, Stopped);
            }
            Some(StopCut::LoseHaltProof) => {
                assert_eq!(stopped, Ok(StopOutcome::ExitedUnverified));
                assert_eq!(observe().state, ExitedUnverified);
            }
            Some(StopCut::ObscureExit) => {
                assert!(matches!(
                    stopped,
                    Err(DriverError::OutcomeUnknown(_)) | Ok(StopOutcome::Unknown)
                ));
                assert!(matches!(
                    fixture.reopen().observe(instance),
                    Err(DriverError::OutcomeUnknown(_))
                        | Ok(Observation {
                            state: VmState::Unknown,
                            ..
                        })
                ));
            }
        }
        assert!(fixture.process_has_exited(&live));
        fixture.set_stop_cut(&live, None);
        if cut.is_some() {
            assert_eq!(
                fixture.reopen().force_stop(&live),
                Ok(StopOutcome::ExitedUnverified)
            );
            fixture.reopen().acknowledge_exit(&live).unwrap();
        }
    }
    fixture.reopen().destroy(instance).unwrap();
    assert_eq!(observe().state, NotOwned);
    let replacement = fixture.reopen().prepare(id, &spec).unwrap();
    assert_ne!(replacement.instance, *instance);
    fixture.reopen().destroy(&replacement.instance).unwrap();
    assert_eq!(fixture.reopen().pending_removals(), Ok(Vec::new()));
    if fixture.interrupt_destroy() {
        eprintln!("conformance interrupted destroy");
        interrupted_destroy_conformance(fixture, id, &spec, &replacement.instance);
    }

    eprintln!("conformance supervised owner");
    supervised_driver_conformance(
        &fixture.reopen(),
        &fixture.reopen(),
        id,
        &spec,
        fixture.supervisor_token(),
    );
}

/// A destroy cut short after it detached the instance stays pending: the
/// instance is gone, its ID cannot be prepared again and only a retry with
/// the same handle finishes the removal.
fn interrupted_destroy_conformance(
    fixture: &impl Fixture,
    id: Uuid,
    spec: &VmSpec,
    earlier: &InstanceHandle,
) {
    let instance = fixture.reopen().prepare(id, spec).unwrap().instance;
    assert!(fixture.reopen().destroy(&instance).is_err());
    assert_eq!(
        fixture.reopen().pending_removals(),
        Ok(vec![instance.clone()])
    );
    assert_eq!(fixture.foreign().pending_removals(), Ok(Vec::new()));
    assert_eq!(
        fixture.reopen().observe(&instance).unwrap().state,
        VmState::NotOwned
    );
    assert_eq!(
        fixture.reopen().prepare(id, spec),
        Err(DriverError::Refused(ErrorCode::InstanceStopIsInProgress))
    );
    assert_eq!(
        fixture.reopen().destroy(earlier),
        Err(DriverError::Refused(ErrorCode::InstanceNotOwned))
    );
    assert_eq!(
        fixture.foreign().destroy(&instance),
        Err(DriverError::Refused(ErrorCode::InstanceNotOwned))
    );
    fixture.reopen().destroy(&instance).unwrap();
    assert_eq!(fixture.reopen().pending_removals(), Ok(Vec::new()));
    assert_eq!(
        fixture.reopen().destroy(&instance),
        Err(DriverError::Refused(ErrorCode::InstanceNotOwned))
    );
    let replacement = fixture.reopen().prepare(id, spec).unwrap();
    fixture.reopen().destroy(&replacement.instance).unwrap();
}

/// Run the supervisor-ownership portion against an independently reopened
/// driver. This also applies to backends which only offer supervised guests.
pub fn supervised_driver_conformance(
    driver: &dyn Driver,
    reopened: &dyn Driver,
    id: Uuid,
    spec: &VmSpec,
    owner: SupervisorToken,
) {
    use VmState::{Paused, Running, Unknown};
    let wrong = SupervisorToken::issue();
    let scoped = driver.for_supervisor(&owner);
    let protected = scoped.prepare(id, spec).unwrap();
    let instance = &protected.instance;
    let required = DriverError::Refused(ErrorCode::SupervisorTokenRequired);
    let mismatch = DriverError::Refused(ErrorCode::SupervisorTokenMismatch);
    assert_eq!(driver.prepare(id, spec), Err(required));
    assert_eq!(driver.start(instance), Err(required));
    assert_eq!(driver.start_paused(instance), Err(required));
    assert_eq!(driver.destroy(instance), Err(required));
    assert_eq!(
        scoped.start(instance),
        Err(DriverError::Refused(ErrorCode::DeadlineRequired))
    );
    let run = scoped.start_paused(instance).unwrap();
    let later = driver
        .continuous_now()
        .unwrap()
        .checked_add(Duration::from_secs(30))
        .unwrap();
    let renewal = later.checked_add(Duration::from_secs(30)).unwrap();
    assert_eq!(scoped.observe(instance).unwrap().state, Paused);
    assert_eq!(driver.arm_deadline(&run, later, 7), Err(required));
    assert_eq!(
        driver.for_supervisor(&wrong).arm_deadline(&run, later, 7),
        Err(mismatch)
    );
    scoped.arm_deadline(&run, later, 7).unwrap();
    assert_eq!(reopened.arm_deadline(&run, renewal, 7), Err(required));
    assert_eq!(
        reopened
            .for_supervisor(&wrong)
            .arm_deadline(&run, renewal, 7),
        Err(mismatch)
    );
    assert_eq!(reopened.resume(&run), Err(required));
    assert_eq!(reopened.pause(&run), Err(required));
    assert_eq!(reopened.force_stop(&run), Err(required));
    assert_eq!(reopened.acknowledge_exit(&run), Err(required));
    assert_eq!(reopened.destroy(instance), Err(required));
    let recovered = reopened.for_supervisor(&owner);
    assert_eq!(recovered.prepare(id, spec).unwrap(), protected);
    recovered.arm_deadline(&run, renewal, 7).unwrap();
    match recovered.resume(&run) {
        Ok(()) => (),
        Err(DriverError::OutcomeUnknown(_)) => {
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while recovered
                .observe(instance)
                .map(|observation| observation.state)
                != Ok(Running)
            {
                assert!(
                    std::time::Instant::now() < until,
                    "resume did not take effect"
                );
                std::thread::park_timeout(Duration::from_millis(5));
            }
        }
        result => panic!("unexpected supervised resume outcome: {result:?}"),
    }
    assert_eq!(recovered.observe(instance).unwrap().state, Running);
    assert_eq!(reopened.force_stop(&run), Err(required));
    assert_eq!(
        reopened.observe(instance).unwrap(),
        Observation::new(Unknown, Some(run.generation))
    );
    recovered.pause(&run).unwrap();
    assert_eq!(recovered.force_stop(&run), Ok(StopOutcome::Stopped));
    recovered.acknowledge_exit(&run).unwrap();
    recovered.destroy(instance).unwrap();
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Operation {
    Probe,
    List,
    Prepare,
    Start,
    StartPaused,
    ContinuousNow,
    ArmDeadline,
    Pause,
    Resume,
    ForceStop,
    Observe,
    AcknowledgeExit,
    Destroy,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Injection {
    Before,
    After,
}

struct Instance {
    prepared: Prepared,
    spec: VmSpec,
    observation: Observation,
    supervisor_verifier: Option<[u8; 32]>,
    supervised: bool,
    deadline: Option<(u64, ContinuousInstant)>,
    stop_cut: Option<StopCut>,
}

struct State {
    instances: HashMap<Uuid, Instance>,
    /// Instances whose destroy was cut short, by ID.
    removing: HashMap<Uuid, Instance>,
    destroy_cut: bool,
    errors: HashMap<(Operation, Injection), DriverError>,
    cut: Option<LaunchCut>,
    now: ContinuousInstant,
}

impl Default for State {
    fn default() -> Self {
        Self {
            instances: HashMap::new(),
            removing: HashMap::new(),
            destroy_cut: false,
            errors: HashMap::new(),
            cut: None,
            now: ContinuousInstant::from_elapsed(Duration::ZERO),
        }
    }
}

#[derive(Clone)]
pub struct MemoryDriver {
    supervisor: Option<SupervisorToken>,
    installation: Uuid,
    state: Arc<Mutex<State>>,
}

impl MemoryDriver {
    pub fn scoped(&self, owner: &SupervisorToken) -> Self {
        Self {
            supervisor: Some(*owner),
            ..self.clone()
        }
    }
    pub fn new(installation: Uuid) -> Self {
        Self {
            installation,
            state: Arc::default(),
            supervisor: None,
        }
    }

    pub fn for_installation(&self, installation: Uuid) -> Self {
        Self {
            installation,
            state: self.state.clone(),
            supervisor: None,
        }
    }

    /// Advance the fixture's injected continuous clock, including simulated sleep.
    pub fn advance(&self, duration: Duration) {
        let mut state = self.state.lock().unwrap();
        state.now = state
            .now
            .checked_add(duration)
            .expect("fixture clock overflow");
        let now = state.now;
        for instance in state.instances.values_mut() {
            if instance.deadline.is_some_and(|(_, instant)| instant <= now)
                && matches!(
                    instance.observation.state,
                    VmState::Running | VmState::Paused | VmState::Suspended
                )
            {
                instance.observation.state = VmState::Stopped;
            }
        }
    }

    pub fn inject(&self, operation: Operation, point: Injection, error: DriverError) {
        self.state
            .lock()
            .unwrap()
            .errors
            .insert((operation, point), error);
    }

    pub fn interrupt_launch(&self, cut: LaunchCut) {
        self.state.lock().unwrap().cut = Some(cut);
    }

    /// The next destroy detaches its instance and then fails, as a crash
    /// after the detach would. A retried destroy finishes the removal.
    pub fn interrupt_destroy(&self) {
        self.state.lock().unwrap().destroy_cut = true;
    }

    pub fn interrupt_recovery(&self, handle: &InstanceHandle, cut: RecoveryCut) {
        let mut state = self.state.lock().unwrap();
        let instance = self
            .find(&mut state, handle)
            .expect("fixture owns instance");
        instance.observation.state = match cut {
            RecoveryCut::GuestExit => VmState::ExitedUnverified,
            _ => VmState::Stopped,
        };
    }

    fn perform<T>(&self, op: Operation, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut state = self.state.lock().unwrap();
        if let Some(error) = state.errors.remove(&(op, Injection::Before)) {
            return Err(error);
        }
        let result = f(&mut state)?;
        state
            .errors
            .remove(&(op, Injection::After))
            .map_or(Ok(result), Err)
    }

    fn find<'a>(&self, state: &'a mut State, handle: &InstanceHandle) -> Result<&'a mut Instance> {
        state
            .instances
            .get_mut(&handle.id)
            .filter(|instance| {
                handle.installation == self.installation && instance.prepared.instance == *handle
            })
            .ok_or(DriverError::Refused(ErrorCode::InstanceNotOwned))
    }

    fn mutate<T>(
        &self,
        operation: Operation,
        run: &RunRef,
        f: impl FnOnce(&mut Instance, ContinuousInstant) -> Result<T>,
    ) -> Result<T> {
        self.perform(operation, |state| {
            let now = state.now;
            let instance = self.find(state, &run.instance)?;
            if instance.observation.generation != Some(run.generation) {
                return Err(DriverError::Refused(ErrorCode::StaleRun));
            }
            authorize_supervisor(instance.supervisor_verifier, self.supervisor)?;
            f(instance, now)
        })
    }

    fn launch(
        &self,
        handle: &InstanceHandle,
        paused: bool,
        reserved: Option<Uuid>,
    ) -> Result<RunRef> {
        self.perform(
            if paused {
                Operation::StartPaused
            } else {
                Operation::Start
            },
            |state| {
                let instance = self.find(state, handle)?;
                authorize_supervisor(instance.supervisor_verifier, self.supervisor)?;
                if reserved.is_some() {
                    if instance.supervisor_verifier.is_none() {
                        return Err(DriverError::Refused(ErrorCode::SupervisorTokenRequired));
                    }
                    match instance.observation.state {
                        VmState::Stopped => {}
                        VmState::LaunchUnknown => {
                            return Err(DriverError::OutcomeUnknown(ErrorCode::LaunchPending))
                        }
                        VmState::Running | VmState::Paused | VmState::Suspended => {
                            return Err(DriverError::Refused(ErrorCode::InstanceAlreadyRunning))
                        }
                        _ => return Err(DriverError::Refused(ErrorCode::InstanceIsStopped)),
                    }
                }
                let cut = state.cut.take();
                let instance = self.find(state, handle)?;
                if self.supervisor.is_some() && !paused {
                    return Err(DriverError::Refused(ErrorCode::DeadlineRequired));
                }
                match instance.observation.state {
                    VmState::Stopped => {
                        let current = match cut {
                            Some(
                                LaunchCut::AfterIntent | LaunchCut::AfterSpawnBeforeProcessRecord,
                            ) => VmState::LaunchUnknown,
                            Some(LaunchCut::AfterIdentityBeforeExec) => VmState::ExitedUnverified,
                            _ if paused => VmState::Paused,
                            _ => VmState::Running,
                        };
                        let generation = reserved.unwrap_or_else(Uuid::new_v4);
                        instance.observation = Observation::new(current, Some(generation));
                        instance.supervised = paused;
                        instance.deadline = None;
                        instance.stop_cut = None;
                        if cut.is_some() {
                            return Err(DriverError::OutcomeUnknown(ErrorCode::InterruptedLaunch));
                        }
                    }
                    VmState::Running if paused => {
                        return Err(DriverError::Refused(ErrorCode::InstanceAlreadyRunning))
                    }
                    VmState::Paused if paused && !instance.supervised => {
                        return Err(DriverError::Refused(ErrorCode::DeadlineRequired))
                    }
                    VmState::Running | VmState::Paused | VmState::Suspended
                        if !paused && instance.supervised =>
                    {
                        return Err(DriverError::Refused(ErrorCode::DeadlineRequired))
                    }
                    VmState::Running | VmState::Paused | VmState::Suspended => {}
                    VmState::LaunchUnknown => {
                        return Err(DriverError::OutcomeUnknown(ErrorCode::LaunchPending))
                    }
                    _ => return Err(DriverError::Refused(ErrorCode::InstanceIsStopped)),
                }
                Ok(reference(handle, instance.observation))
            },
        )
    }
}

impl Driver for MemoryDriver {
    fn for_supervisor(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_> {
        Box::new(self.scoped(owner))
    }
    fn probe(&self) -> Result<Probe> {
        self.perform(Operation::Probe, |_| {
            Ok(Probe {
                architectures: vec![Architecture::X86_64, Architecture::Aarch64],
                accelerator_present: false,
                limits: Limits {
                    vcpus: 64,
                    memory_mib: 1 << 20,
                },
                supervised_deadlines: true,
                driver_version: env!("CARGO_PKG_VERSION").into(),
            })
        })
    }

    fn list(&self) -> Result<Vec<Prepared>> {
        self.perform(Operation::List, |state| {
            let mut list: Vec<_> = state
                .instances
                .values()
                .filter(|instance| instance.prepared.instance.installation == self.installation)
                .map(|instance| instance.prepared.clone())
                .collect();
            list.sort_by_key(|item| item.instance.id);
            Ok(list)
        })
    }

    fn prepare(&self, id: Uuid, spec: &VmSpec) -> Result<Prepared> {
        self.perform(Operation::Prepare, |state| {
            if state.removing.contains_key(&id) {
                return Err(DriverError::Refused(ErrorCode::InstanceStopIsInProgress));
            }
            if let Some(instance) = state.instances.get(&id) {
                if instance.prepared.instance.installation != self.installation
                    || instance.spec != *spec
                {
                    return Err(DriverError::Refused(
                        ErrorCode::InstanceOwnershipOrSpecDiffers,
                    ));
                }
                authorize_supervisor(instance.supervisor_verifier, self.supervisor)?;
                return Ok(instance.prepared.clone());
            }
            let prepared = Prepared {
                instance: InstanceHandle::issue(self.installation, id),
                serial_log: spec
                    .serial_log
                    .then(|| std::path::PathBuf::from(id.to_string()).join("serial.log")),
                agent_socket: spec
                    .agent_channel
                    .then(|| std::path::PathBuf::from(id.to_string()).join("agent.sock")),
            };
            state.instances.insert(
                id,
                Instance {
                    prepared: prepared.clone(),
                    spec: spec.clone(),
                    observation: Observation::new(VmState::Stopped, None),
                    supervisor_verifier: self.supervisor.as_ref().map(SupervisorToken::verifier),
                    supervised: false,
                    deadline: None,
                    stop_cut: None,
                },
            );
            Ok(prepared)
        })
    }

    fn start(&self, handle: &InstanceHandle) -> Result<RunRef> {
        self.launch(handle, false, None)
    }
    fn start_paused(&self, handle: &InstanceHandle) -> Result<RunRef> {
        self.launch(handle, true, None)
    }

    fn start_reserved_paused(&self, reserved: ReservedRun) -> Result<RunRef> {
        let run = reserved.reference();
        self.launch(&run.instance, true, Some(run.generation))
    }

    fn continuous_now(&self) -> Result<ContinuousInstant> {
        self.perform(Operation::ContinuousNow, |state| Ok(state.now))
    }

    fn arm_deadline(&self, run: &RunRef, instant: ContinuousInstant, epoch: u64) -> Result<()> {
        self.mutate(Operation::ArmDeadline, run, |instance, now| {
            if !matches!(
                instance.observation.state,
                VmState::Running | VmState::Paused | VmState::Suspended
            ) {
                return Err(DriverError::Refused(ErrorCode::NoLiveInstanceToArm));
            }
            if let Some((highest, deadline)) = instance.deadline {
                if epoch < highest {
                    return Err(DriverError::Refused(ErrorCode::DeadlineEpochStale));
                }
                if deadline <= now {
                    return Err(DriverError::Refused(
                        ErrorCode::DeadlineOrLaunchGenerationExpired,
                    ));
                }
            }
            instance.deadline = Some((epoch, instant));
            Ok(())
        })
    }

    fn pause(&self, run: &RunRef) -> Result<()> {
        self.mutate(Operation::Pause, run, |instance, _| {
            if !matches!(
                instance.observation.state,
                VmState::Running | VmState::Paused
            ) {
                return Err(DriverError::Refused(ErrorCode::InstanceIsStopped));
            }
            instance.observation.state = VmState::Paused;
            Ok(())
        })
    }

    fn resume(&self, run: &RunRef) -> Result<()> {
        self.mutate(Operation::Resume, run, |instance, now| {
            if !matches!(
                instance.observation.state,
                VmState::Running | VmState::Paused
            ) {
                return Err(DriverError::Refused(ErrorCode::InstanceIsStopped));
            }
            if instance.supervised && instance.deadline.is_none_or(|(_, instant)| instant <= now) {
                return Err(DriverError::Refused(ErrorCode::DeadlineRequired));
            }
            instance.observation.state = VmState::Running;
            Ok(())
        })
    }

    fn force_stop(&self, run: &RunRef) -> Result<StopOutcome> {
        self.mutate(Operation::ForceStop, run, |instance, _| {
            if instance.stop_cut == Some(StopCut::ObscureExit) {
                instance.observation.state = VmState::ExitedUnverified;
                return Err(DriverError::OutcomeUnknown(
                    ErrorCode::CannotVerifyWorkloadStop,
                ));
            }
            if instance.stop_cut == Some(StopCut::LoseHaltProof) {
                instance.observation.state = VmState::ExitedUnverified;
            }
            if instance.observation.state == VmState::ExitedUnverified {
                return Ok(StopOutcome::ExitedUnverified);
            }
            instance.observation.state = VmState::Stopped;
            Ok(StopOutcome::Stopped)
        })
    }

    fn observe(&self, handle: &InstanceHandle) -> Result<Observation> {
        self.perform(Operation::Observe, |state| match self.find(state, handle) {
            Ok(instance) if instance.stop_cut == Some(StopCut::ObscureExit) => Err(
                DriverError::OutcomeUnknown(ErrorCode::CannotVerifyWorkloadStop),
            ),
            Ok(instance)
                if instance.supervisor_verifier.is_some()
                    && instance.observation.state != VmState::Stopped
                    && authorize_supervisor(instance.supervisor_verifier, self.supervisor)
                        .is_err() =>
            {
                Ok(Observation::new(
                    VmState::Unknown,
                    instance.observation.generation,
                ))
            }
            Ok(instance) => Ok(instance.observation),
            Err(_) => Ok(Observation::new(VmState::NotOwned, None)),
        })
    }

    fn acknowledge_exit(&self, run: &RunRef) -> Result<()> {
        self.mutate(Operation::AcknowledgeExit, run, |instance, _| {
            if !matches!(
                instance.observation.state,
                VmState::ExitedUnverified | VmState::Stopped
            ) {
                return Err(DriverError::Refused(ErrorCode::ExitNotAcknowledgeable));
            }
            instance.observation.state = VmState::Stopped;
            Ok(())
        })
    }

    fn destroy(&self, handle: &InstanceHandle) -> Result<()> {
        self.perform(Operation::Destroy, |state| {
            if let Some(removing) = state.removing.get(&handle.id) {
                if handle.installation != self.installation || removing.prepared.instance != *handle
                {
                    return Err(DriverError::Refused(ErrorCode::InstanceNotOwned));
                }
                authorize_supervisor(removing.supervisor_verifier, self.supervisor)?;
                state.removing.remove(&handle.id);
                return Ok(());
            }
            let instance = self.find(state, handle)?;
            authorize_supervisor(instance.supervisor_verifier, self.supervisor)?;
            if !matches!(
                instance.observation.state,
                VmState::Stopped | VmState::ExitedUnverified
            ) {
                return Err(DriverError::Refused(
                    ErrorCode::InstanceStillHasALiveProcess,
                ));
            }
            let instance = state.instances.remove(&handle.id).expect("found above");
            if std::mem::take(&mut state.destroy_cut) {
                state.removing.insert(handle.id, instance);
                return Err(DriverError::OutcomeUnknown(
                    ErrorCode::CannotConfirmDurableInstanceDeletion,
                ));
            }
            Ok(())
        })
    }

    fn pending_removals(&self) -> Result<Vec<InstanceHandle>> {
        let state = self.state.lock().unwrap();
        let mut pending: Vec<_> = state
            .removing
            .values()
            .map(|instance| instance.prepared.instance.clone())
            .filter(|handle| handle.installation == self.installation)
            .collect();
        pending.sort_by_key(|handle| handle.id);
        Ok(pending)
    }

    fn stop_bound(&self) -> Duration {
        Duration::from_secs(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Boot, BootDisk, Network};

    impl Fixture for MemoryDriver {
        type Driver = Self;
        fn reopen(&self) -> Self {
            self.clone()
        }
        fn foreign(&self) -> Self {
            self.for_installation(Uuid::new_v4())
        }
        fn spec(&self, _: Uuid) -> VmSpec {
            VmSpec {
                architecture: Architecture::Aarch64,
                vcpus: 1,
                memory_mib: 512,
                disk: BootDisk {
                    base: "base".into(),
                    sha256: [0; 32],
                },
                boot: Boot::Efi,
                network: Network::None,
                serial_log: true,
                agent_channel: true,
                additional_devices: Vec::new(),
            }
        }
        fn interrupt_launch(&self, cut: LaunchCut) {
            self.interrupt_launch(cut);
        }
        fn interrupt_recovery(&self, handle: &InstanceHandle, cut: RecoveryCut) {
            self.interrupt_recovery(handle, cut);
        }
        fn interrupt_destroy(&self) -> bool {
            MemoryDriver::interrupt_destroy(self);
            true
        }

        fn set_stop_cut(&self, run: &RunRef, cut: Option<StopCut>) {
            self.find(&mut self.state.lock().unwrap(), &run.instance)
                .unwrap()
                .stop_cut = cut;
        }

        fn process_has_exited(&self, run: &RunRef) -> bool {
            let mut state = self.state.lock().unwrap();
            let instance = self.find(&mut state, &run.instance).unwrap();
            assert_eq!(instance.observation.generation, Some(run.generation));
            matches!(
                instance.observation.state,
                VmState::Stopped | VmState::ExitedUnverified
            )
        }
    }

    #[test]
    fn memory_conforms() {
        driver_conformance(&MemoryDriver::new(Uuid::new_v4()));
    }

    #[test]
    fn memory_reserved_start_requires_exact_supervisor_and_instance() {
        let driver = MemoryDriver::new(Uuid::new_v4());
        let scope = driver.scoped(&SupervisorToken::issue());
        let other_scope = driver.scoped(&SupervisorToken::issue());
        let id = Uuid::new_v4();
        let spec = driver.spec(id);
        let handle = scope.prepare(id, &spec).unwrap().instance;
        let ordinary = driver.prepare(Uuid::new_v4(), &spec).unwrap().instance;

        for (caller, target, code) in [
            (&driver, handle.clone(), ErrorCode::SupervisorTokenRequired),
            (
                &other_scope,
                handle.clone(),
                ErrorCode::SupervisorTokenMismatch,
            ),
            (
                &scope,
                InstanceHandle::issue(handle.installation, id),
                ErrorCode::InstanceNotOwned,
            ),
            (
                &driver,
                ordinary.clone(),
                ErrorCode::SupervisorTokenRequired,
            ),
            (&scope, ordinary.clone(), ErrorCode::SupervisorTokenMismatch),
        ] {
            assert_eq!(
                caller.start_reserved_paused(ReservedRun::new(target)),
                Err(DriverError::Refused(code))
            );
        }
        for handle in [&handle, &ordinary] {
            assert_eq!(
                driver.observe(handle).unwrap(),
                Observation::new(VmState::Stopped, None)
            );
        }
    }

    #[test]
    fn memory_reserved_start_rejects_conflict_and_stale_reference() {
        let driver = MemoryDriver::new(Uuid::new_v4());
        let scope = driver.scoped(&SupervisorToken::issue());
        let id = Uuid::new_v4();
        let handle = scope.prepare(id, &driver.spec(id)).unwrap().instance;
        let reserved = ReservedRun::new(handle.clone());
        let expected = reserved.reference().clone();
        let run = scope.start_reserved_paused(reserved).unwrap();
        assert_eq!(run, expected);
        assert_eq!(
            scope.resume(&run),
            Err(DriverError::Refused(ErrorCode::DeadlineRequired))
        );

        let competing = ReservedRun::new(handle.clone());
        let stale = competing.reference().clone();
        assert_ne!(stale.generation, run.generation);
        assert_eq!(
            scope.start_reserved_paused(competing),
            Err(DriverError::Refused(ErrorCode::InstanceAlreadyRunning))
        );
        assert_eq!(
            scope.force_stop(&stale),
            Err(DriverError::Refused(ErrorCode::StaleRun))
        );
        assert_eq!(
            scope.observe(&handle).unwrap(),
            Observation::new(VmState::Paused, Some(run.generation))
        );

        assert_eq!(scope.force_stop(&run), Ok(StopOutcome::Stopped));
        let next = ReservedRun::new(handle.clone());
        let expected = next.reference().clone();
        assert_eq!(scope.start_reserved_paused(next), Ok(expected.clone()));
        assert_eq!(
            scope.force_stop(&run),
            Err(DriverError::Refused(ErrorCode::StaleRun))
        );
        assert_eq!(scope.force_stop(&expected), Ok(StopOutcome::Stopped));
        assert_eq!(
            scope.observe(&handle).unwrap(),
            Observation::new(VmState::Stopped, Some(expected.generation))
        );
    }

    #[test]
    fn memory_reserved_start_can_halt_an_interrupted_launch() {
        let driver = MemoryDriver::new(Uuid::new_v4());
        let scope = driver.scoped(&SupervisorToken::issue());
        let id = Uuid::new_v4();
        let handle = scope.prepare(id, &driver.spec(id)).unwrap().instance;
        let reserved = ReservedRun::new(handle.clone());
        let run = reserved.reference().clone();

        driver.interrupt_launch(LaunchCut::AfterIntent);
        assert_eq!(
            scope.start_reserved_paused(reserved),
            Err(DriverError::OutcomeUnknown(ErrorCode::InterruptedLaunch))
        );
        assert_eq!(
            scope.observe(&handle).unwrap(),
            Observation::new(VmState::LaunchUnknown, Some(run.generation))
        );
        assert_eq!(
            scope.start_reserved_paused(ReservedRun::new(handle.clone())),
            Err(DriverError::OutcomeUnknown(ErrorCode::LaunchPending))
        );
        assert_eq!(scope.force_stop(&run), Ok(StopOutcome::Stopped));
        assert_eq!(
            scope.observe(&handle).unwrap(),
            Observation::new(VmState::Stopped, Some(run.generation))
        );
    }

    #[test]
    fn simulated_suspend_counts_toward_deadline() {
        let driver = MemoryDriver::new(Uuid::new_v4());
        let id = Uuid::new_v4();
        let prepared = driver.prepare(id, &driver.spec(id)).unwrap();
        let run = driver.start_paused(&prepared.instance).unwrap();
        let until = driver
            .continuous_now()
            .unwrap()
            .checked_add(Duration::from_secs(2))
            .unwrap();
        driver.arm_deadline(&run, until, 1).unwrap();
        driver.resume(&run).unwrap();
        driver.advance(Duration::from_secs(3));
        assert_eq!(
            driver.observe(&prepared.instance).unwrap().state,
            VmState::Stopped
        );
    }

    #[test]
    fn every_operation_accepts_before_and_after_failure_injection() {
        use Operation::*;
        for point in [Injection::Before, Injection::After] {
            for op in [
                Probe,
                List,
                Prepare,
                Start,
                StartPaused,
                ContinuousNow,
                ArmDeadline,
                Pause,
                Resume,
                ForceStop,
                Observe,
                AcknowledgeExit,
                Destroy,
            ] {
                let driver = MemoryDriver::new(Uuid::new_v4());
                let id = Uuid::new_v4();
                let spec = driver.spec(id);
                let instance = driver.prepare(id, &spec).unwrap().instance;
                let run = driver.start(&instance).unwrap();
                match op {
                    Start | StartPaused | Destroy => {
                        driver.force_stop(&run).unwrap();
                    }
                    Resume => driver.pause(&run).unwrap(),
                    AcknowledgeExit => driver.interrupt_recovery(&instance, RecoveryCut::GuestExit),
                    _ => {}
                }
                let before = driver.observe(&instance).unwrap();
                let until = driver
                    .continuous_now()
                    .unwrap()
                    .checked_add(Duration::from_secs(10))
                    .unwrap();
                let error = DriverError::OutcomeUnknown(ErrorCode::ScriptedFailure);
                driver.inject(op, point, error);
                let result = match op {
                    Probe => driver.probe().map(|_| ()),
                    List => driver.list().map(|_| ()),
                    Prepare => driver.prepare(Uuid::new_v4(), &spec).map(|_| ()),
                    Start => driver.start(&instance).map(|_| ()),
                    StartPaused => driver.start_paused(&instance).map(|_| ()),
                    ContinuousNow => driver.continuous_now().map(|_| ()),
                    ArmDeadline => driver.arm_deadline(&run, until, 2),
                    Pause => driver.pause(&run),
                    Resume => driver.resume(&run),
                    ForceStop => driver.force_stop(&run).map(|_| ()),
                    Observe => driver.observe(&instance).map(|_| ()),
                    AcknowledgeExit => driver.acknowledge_exit(&run),
                    Destroy => driver.destroy(&instance),
                };
                assert_eq!(result, Err(error), "{op:?} {point:?}");
                if point == Injection::Before {
                    assert_eq!(driver.observe(&instance).unwrap(), before);
                    assert_eq!(driver.list().unwrap().len(), 1);
                } else {
                    let state = driver.observe(&instance).unwrap().state;
                    match op {
                        Prepare => assert_eq!(driver.list().unwrap().len(), 2),
                        Start | Resume => assert_eq!(state, VmState::Running),
                        StartPaused | Pause => assert_eq!(state, VmState::Paused),
                        ForceStop | AcknowledgeExit => assert_eq!(state, VmState::Stopped),
                        Destroy => assert_eq!(state, VmState::NotOwned),
                        ArmDeadline => assert_eq!(
                            driver.arm_deadline(&run, until, 1),
                            Err(DriverError::Refused(ErrorCode::DeadlineEpochStale))
                        ),
                        _ => {}
                    }
                }
            }
        }
    }
}
