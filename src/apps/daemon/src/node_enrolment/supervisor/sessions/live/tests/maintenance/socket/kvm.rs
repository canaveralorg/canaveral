//! The socket's maintenance phases on the native QEMU driver (D118, phase 1
//! item 10). The live session, its worker thread and its private socket are
//! the ones above; only the session's run factory and scope probe change.
//! The factory opens the native QEMU driver on the same inputs and in the
//! same way as the separate supervisor tests, on the session's real boot
//! clock. The store commits the offer and the activation and issues the
//! solicitation. Its gate counts the installed confirmation and still
//! refuses unqualified timing. Control then sends nothing more, and the same
//! generation must be observed running past the ordinary completion bound.
//! The durable report puts an upper bound on its last execution.
//!
//! Stand-ins: the maintenance clock bound is the fixture's test value, and
//! the controller clock samples are fixture values. The test relays every
//! message itself, standing in for the authenticated channels. The session
//! pins the kernel and initramfs to the bytes it reads at the start. Its spec
//! has no serial log, so no boot marker is read. With `CNV_QEMU_CGROUP`, the
//! scope probe reads the launch's own cgroup. Without it, the unscoped QEMU
//! fixture has no scope, and the probe stands in with the driver's `Stopped`
//! observation of the exact generation.
use super::*;
use crate::node_enrolment::control::renewal_tests::vm_placement_tests::process::kvm::{
    session_driver, session_media,
};
use canaveral_vm::{qemu::QemuDriver, Observation, RunRef, StopOutcome};

/// The fixture extension of the separate supervisor tests: 30 seconds past
/// the 90-second ordinary lease, measured from the maintenance request.
const EXTENSION: u64 = 120 * SECOND;

/// The slot the session's run factory opened: its directory and driver.
type Native = Arc<Mutex<Option<(PathBuf, QemuDriver)>>>;

/// Removes the session's private root only once the driver confirms an
/// empty inventory for the slot it opened; otherwise retains it.
struct Cleanup {
    root: Option<tempfile::TempDir>,
    native: Native,
}

impl Cleanup {
    /// Stop and destroy only the instances in the opened slot, through the
    /// token the slot's durable record names.
    fn dispose(&self) -> Result<(), &'static str> {
        // The factory and the run's scope probe own the only other copies.
        // The run can outlive the socket worker, especially on an early
        // panic. Leave the slot alone if it has not finished releasing it.
        let until = std::time::Instant::now() + DRIVER_BOUND * 2;
        while Arc::strong_count(&self.native) != 1 {
            if std::time::Instant::now() >= until {
                return Err("the session still owns the slot");
            }
            std::thread::sleep(POLL);
        }
        let Some((slot, driver)) = self
            .native
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return Ok(());
        };
        let prepared = driver.list().map_err(|_| "cannot list the slot")?;
        if prepared.is_empty() {
            return Ok(());
        }
        let token = canaveral_supervisor::FileStore::new(slot.join("authority"))
            .load()
            .map_err(|_| "cannot read the slot's supervisor record")?
            .supervisor_token;
        let scoped = driver.for_supervisor(&token);
        for prepared in prepared {
            let observed = scoped
                .observe(&prepared.instance)
                .map_err(|_| "cannot observe the instance")?;
            if observed.state != VmState::Stopped {
                let run = RunRef {
                    instance: prepared.instance.clone(),
                    generation: observed.generation.ok_or("no generation to stop")?,
                };
                if scoped.force_stop(&run).map_err(|_| "cannot stop the run")?
                    != StopOutcome::Stopped
                {
                    return Err("the run's stop is unverified");
                }
            }
            scoped
                .destroy(&prepared.instance)
                .map_err(|_| "cannot destroy the instance")?;
        }
        match driver.list() {
            Ok(left) if left.is_empty() => Ok(()),
            _ => Err("the slot still holds an instance"),
        }
    }

    fn finish(mut self) {
        let result = self.dispose();
        let root = self.root.take().unwrap();
        if let Err(reason) = result {
            panic!(
                "cleanup failed: {reason}, retained {}",
                root.keep().display()
            );
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let Some(root) = self.root.take() else {
            return;
        };
        if let Err(reason) = self.dispose() {
            eprintln!(
                "cleanup failed: {reason}, retained {}",
                root.keep().display()
            );
        }
    }
}

fn session_state(reply: Reply) -> (SessionView, Option<Deadline>) {
    match reply {
        Reply::Live { session, deadline } => (session, deadline),
        Reply::Observation(session) => (session, None),
        reply => panic!("expected an observation: {reply:?}"),
    }
}

fn pause(now: Instant, until: Instant) {
    std::thread::sleep(POLL.min(Duration::from_nanos(until.0.saturating_sub(now.0))));
}

#[test]
#[ignore = "requires an operator-approved Linux KVM host and pinned stateless guest"]
fn a_native_session_installs_a_store_activation_and_outlives_its_ordinary_lease_without_control() {
    use std::os::unix::fs::PermissionsExt;
    let runtime = runtime();
    let (_directory, store, subject, work) = runtime.block_on(placed_cluster_vm_store());
    let clock = BootClock::open().expect("open Linux boot clock");
    let now = || clock.sample_non_decreasing().expect("sample boot clock").1;

    // The live session runs the store's placed work on the native driver.
    let key = Key {
        installation: subject.installation_id,
        epoch: 1,
        work,
    };
    let mut fixture = Lifecycle::with_key(None, None, Some(key));
    // The session's own root stays with the cleanup; the socket gets another.
    let socket = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let cleanup = Cleanup {
        root: Some(std::mem::replace(&mut fixture.root, socket)),
        native: Native::default(),
    };
    // Drop the live session first even if setup fails before serve().
    let mut trial = fixture;
    trial.live.maintenance = Gate::qualified_for_test(Some(BOUND));
    let manifest = cleanup.root.as_ref().unwrap().path().join("placement.json");
    let mut pinned: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    pinned["images"][0]["media"] = session_media();
    private_file::write_durable(&manifest, &serde_json::to_vec(&pinned).unwrap(), true).unwrap();
    trial.live.manifest = Some(serde_json::from_value(pinned).unwrap());
    trial.spec.resources.memory_bytes = 1024 << 20;
    let opened = cleanup.native.clone();
    trial.live.new_run = Box::new(move |key, generation, spec, trust, root, probe| {
        let clock = Arc::new(BootClock::open().ok_or(io::ErrorKind::Unsupported)?);
        let driver = session_driver(root, key.installation);
        *opened.lock().unwrap() = Some((root.to_owned(), driver.clone()));
        spawn_run(
            key,
            generation,
            spec,
            trust,
            root,
            LaunchRuntime {
                clock: Arc::new(move || clock.sample_non_decreasing()),
                scope_empty: probe,
                rehearsal: None,
            },
            |root, applied, spec, trust| Device::prepare_with(root, applied, spec, trust, driver),
        )
    });
    let probed = cleanup.native.clone();
    let cgroup = std::env::var_os("CNV_QEMU_CGROUP").map(PathBuf::from);
    trial.live.scope_empty = Arc::new(move |generation: Uuid| {
        let Some((_, driver)) = probed.lock().unwrap().clone() else {
            return Ok(false);
        };
        let prepared = driver.list().map_err(io::Error::other)?;
        let [prepared] = &prepared[..] else {
            return Ok(false);
        };
        match &cgroup {
            Some(subtree) => crate::node_enrolment::supervisor::populated(
                &subtree.join(format!("{}-{generation}", prepared.instance.id)),
            )
            .map(|populated| !populated),
            None => Ok(driver
                .observe(&prepared.instance)
                .map_err(io::Error::other)?
                == Observation::new(VmState::Stopped, Some(generation))),
        }
    });

    // The store admits the exact execution the session prepared, and the
    // session launches it under the signed initial grant.
    let (exact, heartbeat) = trial.prepare(None);
    let generation = exact.execution.execution_generation;
    let host = exact.execution.node;
    assert_eq!(host, subject.actor());
    runtime.block_on(admit_heartbeat(&store, subject, heartbeat));
    let first_due = Instant(heartbeat.request.sent.0 + LEASE_DURATION_NS);
    let start = trial.start(exact, heartbeat, 5, first_due.0);
    trial.live.apply(start).unwrap();
    loop {
        let reply = trial.live.apply(Operation::Observe { exact }).unwrap();
        if session_state(reply).0.state == State::Running {
            break;
        }
        let at = now();
        assert!(at < first_due, "the session never reported Running");
        pause(at, first_due);
    }
    let ordinary = live_deadline(&mut trial, exact);
    let served = serve(&runtime, trial, exact);
    let client = &served.client;
    assert_eq!(served.durable(), Some(ordinary));

    // Request, then the store's committed offer, prepared over the socket.
    let request = runtime.block_on(client.maintenance_request(exact)).unwrap();
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();
    let committed = runtime
        .block_on(store.commit_maintenance_offer(
            authority,
            MaintenanceProposal {
                hosts: vec![MaintenanceHostRequests {
                    host,
                    challenges: vec![request.id],
                }],
                duration_ns: EXTENSION,
            },
        ))
        .unwrap()
        .unwrap();
    let offer = Offer::from_committed(&committed, host, request).unwrap();
    let prepared = runtime
        .block_on(client.prepare_maintenance(exact, offer.clone()))
        .unwrap();
    assert_eq!(prepared.position, log_id(committed.position));
    assert!(prepared.deadline.due > ordinary.complete_by);
    assert_eq!(served.deadline(&runtime, exact), ordinary);
    assert_eq!(served.durable(), Some(ordinary));

    // The host's acknowledgement activates the offer.
    let mut acknowledgements = MaintenanceAcknowledgements::new(committed.clone());
    assert_eq!(
        acknowledgements.record(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
            host,
            MaintenanceAcknowledgement {
                host,
                offer: committed.position,
                challenges: vec![prepared.request.id],
            },
        )),
        Ok(true)
    );
    let committed_activation = runtime
        .block_on(store.commit_maintenance_activation(authority, &acknowledgements))
        .unwrap()
        .unwrap();
    let activation = Activation::from_committed(&committed_activation, offer).unwrap();
    let applied = runtime.block_on(store.applied_maintenance()).unwrap();
    assert_eq!(
        applied.protected_executions().copied().collect::<Vec<_>>(),
        [exact.execution]
    );
    let mut gate = PlannedShutdownConfirmations::new(authority, &applied).unwrap();

    // The store's solicitation installs the deadline through the confirmed
    // arm, and the gate counts the reply relayed unchanged.
    let solicitation = gate.solicit(host, request.id, controller(10)).unwrap();
    let (echoed, confirmation) = runtime
        .block_on(client.answer_solicitation(exact, activation, solicitation))
        .unwrap();
    assert_eq!(echoed, solicitation);
    assert_eq!(confirmation.solicitation, solicitation.id);
    assert_eq!(confirmation.offer, committed.position);
    assert_eq!(confirmation.activation, committed_activation.position);
    assert_eq!(confirmation.request, request.id);
    assert_eq!(confirmation.deadline.sent, prepared.deadline.sent.0);
    assert_eq!(confirmation.deadline.due, prepared.deadline.due.0);
    assert_eq!(confirmation.execution.generation, generation);
    served.wait_deadline(&runtime, exact, prepared.deadline);
    assert_eq!(served.durable(), Some(prepared.deadline));
    assert_eq!(
        gate.record(
            AuthenticatedMaintenanceConfirmation::from_authenticated(host, echoed, confirmation),
            controller(20),
        ),
        Ok(true)
    );
    // No qualified shutdown timing exists, so the gate never clears.
    assert_eq!(
        gate.decide(authority, &applied, None, SECOND, controller(30)),
        Err(PlannedShutdownBlock::NoQualifiedTiming)
    );

    // Control sends nothing more. Past the ordinary completion bound the
    // session and the token-scoped QMP status show the same generation.
    let token = canaveral_supervisor::FileStore::new(served.authority.clone())
        .load()
        .unwrap()
        .supervisor_token;
    let (_, driver) = cleanup.native.lock().unwrap().clone().unwrap();
    let instances = driver.list().unwrap();
    let [instance] = &instances[..] else {
        panic!("expected the one prepared instance");
    };
    let scoped = driver.for_supervisor(&token);
    loop {
        let at = now();
        assert!(at < prepared.deadline.due, "missed the extended window");
        if at > ordinary.complete_by {
            break;
        }
        pause(at, ordinary.complete_by);
    }
    assert_eq!(
        scoped.observe(&instance.instance).unwrap(),
        Observation::new(VmState::Running, Some(generation))
    );
    let (session, deadline) = session_state(served.call(&runtime, Operation::Observe { exact }));
    let running = now();
    assert_eq!((session.exact, session.state), (exact, State::Running));
    assert_eq!(deadline, Some(prepared.deadline));
    assert!(running < prepared.deadline.due);

    // Check each observation against the installed window. The separate
    // watchdog fixture covers expiry with supervisor ticks withheld.
    let limit = Instant(prepared.deadline.complete_by.0 + DRIVER_BOUND.as_nanos() as u64);
    let stopped = loop {
        let (session, _) = session_state(served.call(&runtime, Operation::Observe { exact }));
        let at = now();
        assert_eq!(session.exact, exact);
        assert!(at <= limit, "the session confirmed no stop in time");
        if session.state == State::Stopped {
            assert!(at >= prepared.deadline.due, "observed an early stop");
            break at;
        }
        if at < prepared.deadline.due {
            assert_eq!(session.state, State::Running, "stopped before the deadline");
        }
        pause(at, limit);
    };
    let report = canaveral_supervisor::FileStore::new(served.authority.clone())
        .load()
        .unwrap()
        .last_report
        .expect("no durable report");
    assert_eq!(report.inventory.generation(), Some(generation));
    let by = report.inventory.last_execution_by().expect("no halt proof");
    assert!(by >= prepared.deadline.due && by <= prepared.deadline.complete_by);
    assert_eq!(
        driver.observe(&instance.instance).unwrap(),
        Observation::new(VmState::Stopped, Some(generation))
    );
    // Both request times let the lab recompute the rounded boot deadlines.
    eprintln!(
        "live session QEMU confirmations 1 gate no_qualified_timing ordinary sent {} due {} complete_by {} maintenance sent {} due {} complete_by {} running {} last_execution_by {} stopped {}",
        ordinary.sent.0,
        ordinary.due.0,
        ordinary.complete_by.0,
        prepared.deadline.sent.0,
        prepared.deadline.due.0,
        prepared.deadline.complete_by.0,
        running.0,
        by.0,
        stopped.0
    );

    drop(served);
    cleanup.finish();
    runtime.block_on(async {
        std::sync::Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    });
}
