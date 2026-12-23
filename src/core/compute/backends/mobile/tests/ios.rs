//! iOS simulator leases against a host without CoreSimulator. Names say which rule holds.
mod common;

use canaveral_mobile::*;
use common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use uuid::Uuid;

type Machine = Assignment<IosDevice>;

struct Lab {
    world: Arc<World>,
    driver: IosDriver,
}

fn device() -> IosDevice {
    IosDevice {
        runtime: RUNTIME.into(),
        device_type: PHONE.into(),
    }
}

fn config(world: &World, shared_host: bool) -> IosConfig {
    IosConfig {
        storage: world.root.join("d"),
        journals: world.root.join("j"),
        xcrun: "/usr/bin/xcrun".into(),
        idb: world.root.join("idb"),
        idb_companion: world.root.join("idb_companion"),
        environment: BTreeMap::from([
            ("HOME".into(), "/Users/node".into()),
            ("IDB_COMPANION".into(), "other:10882".into()),
        ]),
        images: vec![IosImage {
            device: device(),
            arch: Arch::Arm64,
            shared_host,
        }],
    }
}

fn driver(world: &Arc<World>, shared_host: bool) -> IosDriver {
    IosDriver::new(config(world, shared_host), world.clone(), world.clone()).unwrap()
}

fn lab() -> Lab {
    let world = World::new();
    let driver = driver(&world, true);
    Lab { world, driver }
}

fn leased() -> (Machine, Uuid) {
    let lease = Uuid::new_v4();
    let machine = Assignment {
        machine_id: Uuid::new_v4(),
        lease,
        context: "project/request/1".into(),
        arch: Arch::Arm64,
        device: device(),
        resources: RESOURCES,
    };
    (machine, lease)
}

impl Lab {
    fn run(&self, machine: &Machine, grant: Grant) -> Result<Report> {
        self.driver.reconcile(machine, Desired::Running, &|| grant)
    }

    /// Launches, lets the supervisor's boot finish and reconciles until ready.
    fn ready(&self, machine: &Machine, grant: Grant) {
        let report = self.run(machine, grant).unwrap();
        assert_eq!(report.phase, Phase::Starting, "{}", report.detail);
        self.world.set_simulator_state(machine.machine_id, "Booted");
        let report = self.run(machine, grant).unwrap();
        assert_eq!(report.phase, Phase::Ready, "{}", report.detail);
    }

    fn file(&self, machine: &Machine, name: &str) -> PathBuf {
        self.world.storage(machine.machine_id).join(name)
    }

    fn record(&self, machine: &Machine, name: &str) -> Value {
        read(&self.file(machine, name))
    }

    fn remove(&self, machine: &Machine) -> Result<()> {
        self.driver.remove(machine, Uuid::nil(), Ended::Expired)
    }

    fn phase(&self, machine: &Machine) -> Phase {
        let report = self.driver.stop(machine).unwrap();
        // Every report of a simulator has to say what it shares.
        assert_eq!(report.isolation, IsolationClass::SharedHost);
        report.phase
    }

    fn refresh(&self, machine: &Machine, grant: Grant) -> Result<Option<Report>> {
        self.driver.refresh(machine, Desired::Running, &|| grant)
    }

    /// Looks at a device that is quiet until that has lasted long enough.
    fn settle(&self, machine: &Machine) {
        for _ in 0..2 {
            assert_eq!(self.phase(machine), Phase::Stopping);
            self.world.advance(2.5);
        }
        assert_eq!(self.phase(machine), Phase::Stopped);
    }

    /// Another thread of the host stops the device while it waits for `call`. Returns the
    /// number of commands that had been sent by then.
    fn stop_during(&self, call: &str, machine: &Machine) -> Arc<AtomicUsize> {
        let (world, machine) = (self.world.clone(), machine.clone());
        let sent = Arc::new(AtomicUsize::new(0));
        let count = sent.clone();
        self.world.during(call, move || {
            let report = driver(&world, true).stop(&machine).unwrap();
            assert!(report.fenced, "{}", report.detail);
            count.store(world.state().calls.len(), Ordering::SeqCst);
        });
        sent
    }

    /// The supervisor dies; the device it left is shut down and every process is gone.
    fn lose_supervisor(&self, machine: &Machine) {
        self.world.kill_supervisor(machine.machine_id, false);
        self.world
            .set_simulator_state(machine.machine_id, "Shutdown");
        self.world.state().tree = TreeState::Absent;
    }

    fn simulators(&self, machine: &Machine) -> usize {
        let set = self.file(machine, "device-set");
        self.world.state().simulators.get(&set).map_or(0, Vec::len)
    }
}

#[track_caller]
fn code<T: std::fmt::Debug>(result: Result<T>) -> Code {
    result.unwrap_err().code
}

// Lifecycle

#[test]
fn a_lease_gets_its_own_device_set_and_leaves_nothing() {
    let lab = lab();
    let (mine, lease) = leased();
    let now = grant(lease, 1, 240.0);
    assert_eq!(lab.run(&mine, now).unwrap().phase, Phase::Starting);
    let set = lab.file(&mine, "device-set");
    let socket = lab.file(&mine, "idb.sock");
    let udid = lab.record(&mine, "simulator.json")["udid"].clone();
    // CoreSimulator's spelling is kept, because its tools compare it with case.
    assert_eq!(
        udid.as_str().unwrap(),
        udid.as_str().unwrap().to_uppercase()
    );
    {
        let state = lab.world.state();
        let request = &state.processes[&lab.world.storage(mine.machine_id)].request;
        assert_eq!(
            request["args"],
            json!([
                "--udid",
                udid,
                "--device-set-path",
                set,
                "--grpc-domain-sock",
                socket,
                "--only",
                "simulator",
                "--log-level",
                "info"
            ])
        );
        assert_eq!(
            request["simulator"],
            json!({ "tool": ["/usr/bin/xcrun", "simctl"], "deviceSet": set, "udid": udid })
        );
        assert!(request["env"]["IDB_COMPANION"].is_null());
    }
    let waiting = lab.run(&mine, now).unwrap();
    assert_eq!(waiting.phase, Phase::Starting);
    assert_eq!(code(lab.driver.target(&mine)), Code::CommandUnknown);
    lab.world.set_simulator_state(mine.machine_id, "Booted");
    let report = lab.run(&mine, now).unwrap();
    assert_eq!(report.phase, Phase::Ready);
    assert_eq!(report.isolation, IsolationClass::SharedHost);
    assert_eq!(json!(report.isolation), "shared-host");
    let ready = lab.record(&mine, "lease-ready.json");
    assert_eq!(
        (&ready["isolation"], &ready["networkIsolation"]),
        (&json!("shared-host"), &json!("none"))
    );
    let target = lab.driver.target(&mine).unwrap();
    assert_eq!(
        (json!(target.udid), target.device_set, target.companion),
        (udid, set, socket)
    );

    assert_eq!(lab.phase(&mine), Phase::Stopping);
    assert_eq!(code(lab.driver.target(&mine)), Code::LeaseEnded);
    assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
    lab.world.enforce();
    assert_eq!(lab.phase(&mine), Phase::Stopped);
    assert_eq!(lab.simulators(&mine), 1);
    lab.remove(&mine).unwrap();
    assert_eq!(lab.simulators(&mine), 0);
    assert_eq!(fs::read_dir(lab.world.root.join("d")).unwrap().count(), 0);
    lab.remove(&mine).unwrap();
    assert_eq!(code(lab.run(&mine, now)), Code::LeaseEnded);
    lab.driver.forget(&mine).unwrap();
}

#[test]
fn a_lease_needs_a_mac_and_the_operators_opt_in() {
    let world = World::new();
    let (mine, lease) = leased();
    let now = || grant(lease, 1, 240.0);
    let closed = driver(&world, false);
    assert_eq!(closed.offers().unwrap(), vec![]);
    assert_eq!(
        code(closed.reconcile(&mine, Desired::Running, &now)),
        Code::NotOffered
    );
    assert!(world.state().calls.is_empty());
    let open = driver(&world, true);
    let offer = &open.offers().unwrap()[0];
    assert_eq!(
        (offer.missing, offer.isolation),
        (None, IsolationClass::SharedHost)
    );
    world.state().platform = Platform::Linux;
    assert_eq!(code(open.offers()), Code::ToolUnavailable);
    assert_eq!(
        code(open.reconcile(&mine, Desired::Running, &now)),
        Code::ToolUnavailable
    );
    assert!(!world.root.join("d").exists());
}

#[test]
fn a_withdrawn_opt_in_never_strands_a_lease() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    let closed = driver(&lab.world, false);
    assert_eq!(closed.stop(&mine).unwrap().phase, Phase::Stopping);
    lab.world.enforce();
    closed.remove(&mine, Uuid::nil(), Ended::Released).unwrap();
}

#[test]
fn a_withdrawn_opt_in_closes_control_and_ends_renewal() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    let closed = driver(&lab.world, false);
    let deadline = || lab.record(&mine, "lease-authorization.json")["deadline"].clone();
    let refresh = |now: Grant| closed.refresh(&mine, Desired::Running, &|| now);
    assert_eq!(code(closed.target(&mine)), Code::NotOffered);
    let report = closed.reconcile(&mine, Desired::Running, &|| grant(lease, 2, 600.0));
    assert_eq!(code(report), Code::NotOffered);
    assert_eq!(code(refresh(grant(lease, 2, 600.0))), Code::NotOffered);
    assert_eq!(deadline(), 1239.75);
    // What takes time away still applies.
    assert_eq!(code(refresh(grant(lease, 2, 100.0))), Code::NotOffered);
    assert_eq!(deadline(), 1099.75);
    // The operator can change their mind while the lease lasts.
    assert!(lab.driver.target(&mine).is_ok());
    let fenced = Grant {
        fenced: true,
        ..grant(lease, 2, 100.0)
    };
    assert!(refresh(fenced).unwrap().unwrap().fenced);
    assert_eq!(code(lab.driver.target(&mine)), Code::LeaseEnded);
}

#[test]
fn offers_name_what_is_missing() {
    let world = World::new();
    let mut config = config(&world, true);
    let image = |runtime: &str, kind: &str| IosImage {
        device: IosDevice {
            runtime: runtime.into(),
            device_type: kind.into(),
        },
        arch: Arch::Arm64,
        shared_host: true,
    };
    config.images = vec![
        image("com.apple.CoreSimulator.SimRuntime.iOS-26-0", PHONE),
        image("com.apple.CoreSimulator.SimRuntime.iOS-25-0", PHONE),
        image(
            RUNTIME,
            "com.apple.CoreSimulator.SimDeviceType.iPad-Unknown",
        ),
        image(RUNTIME, "com.apple.CoreSimulator.SimDeviceType.iPad-Pro"),
        image(RUNTIME, PAD),
    ];
    let driver = IosDriver::new(config, world.clone(), world.clone()).unwrap();
    let missing: Vec<_> = driver.offers().unwrap().iter().map(|o| o.missing).collect();
    let runtime = Some("The iOS runtime is not installed or not available.");
    assert_eq!(
        missing,
        [
            runtime,
            runtime,
            Some("The device type is not installed."),
            Some("The iOS runtime does not list support for that device type."),
            None,
        ]
    );
    fs::remove_file(world.root.join("idb_companion")).unwrap();
    assert_eq!(code(driver.offers()), Code::ToolUnavailable);
}

#[test]
fn unavailable_selection_lists_usable_pairs_before_provisioning() {
    let world = World::new();
    let (mut mine, lease) = leased();
    mine.device.device_type = "com.apple.CoreSimulator.SimDeviceType.iPad-Pro".into();
    let mut config = config(&world, true);
    config.images.push(IosImage {
        device: mine.device.clone(),
        arch: mine.arch,
        shared_host: true,
    });
    let driver = IosDriver::new(config, world.clone(), world.clone()).unwrap();
    let error = driver
        .reconcile(&mine, Desired::Running, &|| grant(lease, 1, 240.0))
        .unwrap_err();
    assert_eq!(error.code, Code::NotOffered);
    assert!(error.message.contains("does not list support"));
    assert!(error
        .message
        .contains(&format!("Available pairs: {PHONE} / {RUNTIME}")));
    assert!(!world.storage(mine.machine_id).exists());
    assert_eq!(world.calls(" create "), 0);
    assert_eq!(world.boots(), 0);
}

#[test]
fn memory_admission_waits_before_provisioning_but_never_blocks_cleanup() {
    let world = World::new();
    let (mut mine, lease) = leased();
    mine.device.device_type = PAD.into();
    let mut config = config(&world, true);
    config.images[0].device = mine.device.clone();
    let driver = IosDriver::new(config.clone(), world.clone(), world.clone()).unwrap();
    let lab = Lab { world, driver };
    let now = grant(lease, 1, 240.0);
    let needed = u64::from(mine.resources.memory_mib) * 64;

    lab.world.state().vm_stat = "malformed".into();
    assert_eq!(code(lab.run(&mine, now)), Code::ObservationUnavailable);
    let free = needed / 4;
    let speculative = free / 2;
    let file_backed = (needed - free) * 2 + speculative;
    // At this boundary, counting speculative pages twice would admit the lease.
    lab.world.state().vm_stat = memory_pages(free, speculative, file_backed - 1);
    let error = lab.run(&mine, now).unwrap_err();
    assert_eq!(error.code, Code::NoMemory);
    assert!(error.retryable());
    assert!(!lab.world.storage(mine.machine_id).exists());
    assert_eq!(lab.world.calls(" create "), 0);

    lab.world.state().vm_stat = memory_pages(free, speculative, file_backed);
    for (pressure, level) in [("2\n", "warning"), ("4\n", "critical")] {
        lab.world.state().memory_pressure = pressure;
        let error = lab.run(&mine, now).unwrap_err();
        assert_eq!(error.code, Code::NoMemory);
        assert!(error.message.contains(level));
    }
    lab.world.state().memory_pressure = "unknown";
    assert_eq!(code(lab.run(&mine, now)), Code::ObservationUnavailable);
    assert_eq!(lab.world.calls(" create "), 0);

    lab.world.state().memory_pressure = "1\n";
    lab.ready(&mine, now);
    let target = lab.driver.target(&mine).unwrap();
    let data = target.device_set.join(target.udid).join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("app-state"), "fixture").unwrap();

    // A restarted driver finds the same lease and removes its data after its deadline.
    let driver = IosDriver::new(config, lab.world.clone(), lab.world.clone()).unwrap();
    let lab = Lab { driver, ..lab };
    lab.world.state().vm_stat = memory_pages(0, 0, 0);
    lab.world.state().memory_pressure = "4\n";
    assert_eq!(lab.run(&mine, now).unwrap().phase, Phase::Ready);
    assert_eq!(lab.world.boots(), 1);
    lab.world.advance(241.0);
    lab.world.enforce();
    lab.remove(&mine).unwrap();
    assert_eq!(lab.simulators(&mine), 0);
    assert!(!data.exists());
    assert!(!lab.world.storage(mine.machine_id).exists());
}

#[test]
fn workers_take_a_new_memory_sample_only_after_the_previous_boot_is_ready() {
    let lab = lab();
    let (first, first_lease) = leased();
    let (next, next_lease) = leased();
    let (ended, _) = leased();
    let next_grant = grant(next_lease, 1, 240.0);
    lab.world.during(" create ", {
        let world = lab.world.clone();
        let next = next.clone();
        move || {
            let worker = Lab {
                driver: driver(&world, true),
                world,
            };
            // The first worker has sampled memory but has not written a launch yet.
            let error = worker.run(&next, next_grant).unwrap_err();
            assert_eq!(error.code, Code::Busy);
            assert!(error.retryable());
            assert_eq!(worker.world.calls("vm_stat"), 1);
            assert!(worker.driver.stop(&ended).unwrap().fenced);
            worker.remove(&ended).unwrap();
        }
    });
    let first_grant = grant(first_lease, 1, 240.0);
    assert_eq!(lab.run(&first, first_grant).unwrap().phase, Phase::Starting);

    // The supervisor returned and the starting worker can go away.
    let lab = Lab {
        driver: driver(&lab.world, true),
        ..lab
    };
    assert_eq!(code(lab.run(&next, next_grant)), Code::Busy);
    assert_eq!(lab.world.calls("vm_stat"), 1);
    assert!(!lab.world.storage(next.machine_id).exists());
    assert_eq!(lab.world.boots(), 1);

    lab.world.set_simulator_state(first.machine_id, "Booted");
    assert_eq!(lab.run(&first, first_grant).unwrap().phase, Phase::Ready);
    lab.world.state().vm_stat = memory_pages(0, 0, 0);
    assert_eq!(code(lab.run(&next, next_grant)), Code::NoMemory);
    assert_eq!(lab.world.calls("vm_stat"), 2);
    assert_eq!(lab.world.boots(), 1);
    lab.world.state().vm_stat = memory_pages(524_288, 0, 0);
    assert_eq!(lab.run(&next, next_grant).unwrap().phase, Phase::Starting);
    assert_eq!(lab.world.boots(), 2);
}

#[test]
fn an_uncertain_boot_holds_off_new_starts_until_stop_is_proven() {
    let lab = lab();
    let (first, first_lease) = leased();
    let (next, next_lease) = leased();
    lab.world.state().launching = Launching::Vanishes;
    assert_eq!(
        code(lab.run(&first, grant(first_lease, 1, 240.0))),
        Code::LaunchUnknown
    );
    let lab = Lab {
        driver: driver(&lab.world, true),
        ..lab
    };
    let next_grant = grant(next_lease, 1, 240.0);
    assert_eq!(code(lab.run(&next, next_grant)), Code::Busy);
    assert_eq!(lab.world.calls("vm_stat"), 1);
    assert_eq!(lab.phase(&first), Phase::Stopping);
    assert_eq!(code(lab.run(&next, next_grant)), Code::Busy);
    lab.world.state().tree = TreeState::Absent;
    lab.world.state().tree_observed = false;
    lab.settle(&first);
    // Stop proof suffices while the old storage still exists.
    assert!(lab.world.storage(first.machine_id).exists());
    lab.world.state().launching = Launching::Works;
    assert_eq!(lab.run(&next, next_grant).unwrap().phase, Phase::Starting);
    assert_eq!(lab.world.calls("vm_stat"), 2);
    lab.remove(&first).unwrap();
}

#[test]
fn configuration_that_cannot_work_is_refused() {
    let world = World::new();
    let build = |change: fn(&mut IosConfig)| {
        let mut config = config(&world, true);
        change(&mut config);
        IosDriver::new(config, world.clone(), world.clone()).map(|_| ())
    };
    assert!(build(|_| {}).is_ok());
    for change in [
        (|c: &mut IosConfig| c.storage = format!("/{}", "x".repeat(60)).into()) as fn(&mut _),
        |c| c.storage = "/a:b".into(),
        |c| c.xcrun = "xcrun".into(),
        |c| c.idb_companion = "idb_companion".into(),
        |c| c.images[0].device.runtime = "iOS 27".into(),
    ] {
        assert_eq!(code(build(change)), Code::InvalidSpec);
    }
}

// Uncertain work

#[test]
fn an_unconfirmed_creation_is_never_repeated_and_is_removed() {
    for (outcome, left) in [(Tool::Uncertain, 1), (Tool::Fails, 0)] {
        let lab = lab();
        let (mine, lease) = leased();
        lab.world.state().create = outcome;
        for _ in 0..2 {
            let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
            assert_eq!(report.phase, Phase::Failed);
        }
        assert_eq!((lab.world.calls(" create "), lab.world.boots()), (1, 0));
        assert_eq!(lab.simulators(&mine), left);
        // CoreSimulator can still be at work for a client that is gone, so the set has to
        // stay as it is for a while, and no client may be left.
        let client = format!(
            "xcrun simctl --set {} create",
            lab.file(&mine, "device-set").display()
        );
        for _ in 0..3 {
            lab.world.state().extra_lines = vec![client.clone()];
            assert_eq!(lab.phase(&mine), Phase::Stopping);
            lab.world.state().extra_lines.clear();
            assert_eq!(lab.phase(&mine), Phase::Stopping);
            assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
            lab.world.advance(6.0);
        }
        lab.remove(&mine).unwrap();
        assert_eq!(lab.simulators(&mine), 0);
        assert!(!lab.file(&mine, "").exists());
    }
}

#[test]
fn a_stop_is_reported_only_with_the_proof_that_a_removal_needs() {
    let lab = lab();
    let (mine, lease) = leased();
    // The simulator exists and its launch never got as far as a record.
    lab.world.during(" create ", {
        let world = lab.world.clone();
        move || world.state().clock_fails = true
    });
    assert_eq!(
        code(lab.run(&mine, grant(lease, 1, 240.0))),
        Code::ObservationUnavailable
    );
    lab.world.state().clock_fails = false;
    assert!(!lab.file(&mine, "launch.json").exists() && lab.simulators(&mine) == 1);
    lab.world.set_simulator_state(mine.machine_id, "Booted");
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
    lab.world.set_simulator_state(mine.machine_id, "Shutdown");
    lab.world.state().simctl_fails = true;
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
    lab.world.state().simctl_fails = false;
    assert_eq!(lab.phase(&mine), Phase::Stopped);
    lab.remove(&mine).unwrap();
}

#[test]
fn a_creation_that_never_started_is_tried_again() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.world.state().create = Tool::Missing;
    assert_eq!(
        code(lab.run(&mine, grant(lease, 1, 240.0))),
        Code::ToolUnavailable
    );
    lab.world.state().create = Tool::Works;
    lab.ready(&mine, grant(lease, 1, 240.0));
}

#[test]
fn an_unconfirmed_launch_needs_a_quiet_host_for_a_while() {
    let lab = lab();
    let (mine, lease) = leased();
    {
        let mut state = lab.world.state();
        state.launching = Launching::Vanishes;
        state.tree = TreeState::Absent;
        // The boot follows the supervisor's record, so without one no tree was ever due.
        state.tree_observed = false;
    }
    assert_eq!(
        code(lab.run(&mine, grant(lease, 1, 240.0))),
        Code::LaunchUnknown
    );
    let storage = lab.file(&mine, "");
    for trace in ["lease-supervise ", "idb_companion --grpc-domain-sock "] {
        let path = storage.to_string_lossy();
        let path = path.trim_end_matches('/');
        let line = if trace.starts_with("lease") {
            format!("{trace}{path}")
        } else {
            format!("{trace}{path}/idb.sock")
        };
        lab.world.state().extra_lines = vec![line];
        for _ in 0..4 {
            assert_eq!(lab.phase(&mine), Phase::Stopping);
            lab.world.advance(3.0);
        }
    }
    lab.world.state().extra_lines.clear();
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    lab.world.advance(6.0);
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    assert_eq!(lab.phase(&mine), Phase::Stopped);
    lab.remove(&mine).unwrap();
}

#[test]
fn a_lost_supervisor_is_settled_only_after_a_quiet_period() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.lose_supervisor(&mine);
    lab.world.state().recoveries.clear();
    assert_eq!(code(lab.driver.target(&mine)), Code::LeaseEnded);
    let lost = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!((lost.phase, lost.fenced), (Phase::Failed, true));
    assert_eq!(
        lab.record(&mine, "lease-authorization.json")["fenced"],
        true
    );
    // Enough time, but not enough looks.
    lab.world.advance(5.0);
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    // One look that is not quiet starts the count again.
    lab.world.state().tree = TreeState::Present;
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    assert!(!lab.file(&mine, "lease-stop-observation.json").exists());
    lab.world.state().tree = TreeState::Absent;
    for _ in 0..4 {
        lab.world.advance(1.0);
        assert_eq!(lab.phase(&mine), Phase::Stopping);
    }
    let observation = lab.record(&mine, "lease-stop-observation.json");
    assert_eq!(observation["samples"], 4);
    assert_eq!(
        observation["bootId"],
        lab.record(&mine, "launch.json")["bootId"]
    );
    // A host restart makes earlier looks worthless.
    lab.world.state().session = Uuid::new_v4().to_string();
    lab.world.advance(1.0);
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    lab.world.advance(5.0);
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    assert!(!lab.world.state().recoveries.contains(&TreeProbe::Finish));
    assert_eq!(lab.phase(&mine), Phase::Stopped);
    assert_eq!(
        lab.world.state().recoveries.last(),
        Some(&TreeProbe::Finish)
    );
    lab.remove(&mine).unwrap();
    assert_eq!(lab.world.boots(), 1);
}

#[test]
fn every_open_question_keeps_a_lost_simulator() {
    type Change = fn(&Lab, &Machine);
    let doubts: [Change; 8] = [
        |lab, _| lab.world.state().tree = TreeState::Unknown,
        // A tree that was never seen proves nothing about a simulator that booted.
        |lab, _| lab.world.state().tree_observed = false,
        |lab, _| {
            let mut state = lab.world.state();
            (state.tree_observed, state.tree_pending) = (false, false);
        },
        |lab, _| lab.world.state().simctl_fails = true,
        |lab, mine| lab.world.set_simulator_state(mine.machine_id, "Booted"),
        |lab, mine| {
            lab.world
                .set_simulator_state(mine.machine_id, "Shutting Down")
        },
        |lab, mine| lab.world.kill_supervisor(mine.machine_id, true),
        |lab, mine| lab.world.set_simulator_state(mine.machine_id, "Booting"),
    ];
    for (index, doubt) in doubts.into_iter().enumerate() {
        let lab = lab();
        let (mine, lease) = leased();
        lab.ready(&mine, grant(lease, 1, 240.0));
        lab.lose_supervisor(&mine);
        doubt(&lab, &mine);
        for _ in 0..5 {
            lab.world.advance(3.0);
            assert_eq!(lab.phase(&mine), Phase::Stopping, "{index}");
        }
        assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed, "{index}");
        assert_eq!(lab.simulators(&mine), 1);
    }
}

#[test]
fn a_tree_seen_once_stays_seen() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.lose_supervisor(&mine);
    // It booted late, was seen running, and somebody shut it down by hand.
    lab.world.state().tree = TreeState::Present;
    assert_eq!(lab.phase(&mine), Phase::Stopping);
    lab.world.state().tree = TreeState::Absent;
    for _ in 0..2 {
        assert_eq!(lab.phase(&mine), Phase::Stopping);
        lab.world.advance(2.5);
    }
    assert_eq!(lab.phase(&mine), Phase::Stopped);
}

#[test]
fn a_receipt_must_state_the_proof_and_a_fresh_look_must_agree() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.world.advance(240.0);
    assert!(lab.file(&mine, "lease-stopped.json").exists());
    lab.world.set_simulator_state(mine.machine_id, "Booted");
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Failed, true));
    assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
    lab.world.set_simulator_state(mine.machine_id, "Shutdown");
    assert_eq!(lab.phase(&mine), Phase::Stopped);

    for (field, value) in [
        ("treeAbsent", json!(false)),
        ("groupAbsent", json!(false)),
        ("deviceState", json!("Booted")),
    ] {
        let lab = lab_stopped();
        patch(&lab.1.file(&lab.0, "lease-stopped.json"), field, value);
        let (mine, lab) = lab;
        // Without the attestation the host's own settling period decides.
        assert_eq!(lab.phase(&mine), Phase::Stopping, "{field}");
        lab.world.advance(5.0);
        assert_eq!(lab.phase(&mine), Phase::Stopping, "{field}");
        assert_eq!(lab.phase(&mine), Phase::Stopped, "{field}");
    }
}

/// A lease that its supervisor stopped at the deadline, before the host looked.
fn lab_stopped() -> (Machine, Lab) {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.world.advance(240.0);
    (mine, lab)
}

#[test]
fn another_launchs_records_are_never_used() {
    let (mine, lab) = lab_stopped();
    patch(
        &lab.file(&mine, "lease-stopped.json"),
        "childPid",
        json!(4242),
    );
    assert_eq!(code(lab.remove(&mine)), Code::Ownership);
    let (mine, lab) = lab_stopped();
    patch(
        &lab.file(&mine, "lease-supervisor.json"),
        "bootId",
        json!(Uuid::new_v4()),
    );
    assert_eq!(code(lab.remove(&mine)), Code::Ownership);
    assert_eq!(lab.simulators(&mine), 1);
}

#[test]
fn a_fence_reaches_a_lease_whose_host_cannot_answer() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.world.state().clock_fails = true;
    assert_eq!(code(lab.driver.stop(&mine)), Code::ObservationUnavailable);
    assert_eq!(
        lab.record(&mine, "lease-authorization.json")["fenced"],
        true
    );
}

#[test]
fn a_fence_before_the_launch_is_final_too() {
    let lab = lab();
    let (mine, lease) = leased();
    assert_eq!(lab.phase(&mine), Phase::Stopped);
    assert_eq!(
        code(lab.run(&mine, grant(lease, 1, 240.0))),
        Code::LeaseEnded
    );
    assert_eq!(lab.world.state().calls.len(), 0);
    for (call, expected) in [
        (" create ", Code::LeaseEnded),
        ("supervise", Code::LaunchRefused),
    ] {
        let (mine, lease) = leased();
        lab.stop_during(call, &mine);
        assert_eq!(code(lab.run(&mine, grant(lease, 1, 240.0))), expected);
        assert_eq!(lab.world.boots(), 0, "{call}");
    }
}

#[test]
fn a_fence_during_a_command_ends_what_the_command_was_for() {
    for call in ["list devices", "lease-status"] {
        let lab = lab();
        let (mine, lease) = leased();
        lab.ready(&mine, grant(lease, 1, 240.0));
        lab.stop_during(call, &mine);
        assert_eq!(code(lab.driver.target(&mine)), Code::LeaseEnded, "{call}");
    }
    for call in [
        "list devices",
        "bootstatus",
        "listapps",
        "launchctl",
        "describe",
    ] {
        let lab = lab();
        let (mine, lease) = leased();
        lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
        lab.world.set_simulator_state(mine.machine_id, "Booted");
        let sent = lab.stop_during(call, &mine);
        let report = lab.run(&mine, grant(lease, 1, 240.0));
        assert_eq!(code(report), Code::LeaseEnded, "{call}");
        let after = lab.world.state().calls.len() - sent.load(Ordering::SeqCst);
        assert_eq!(after, 0, "{call}");
    }
}

#[test]
fn a_renewal_the_supervisor_did_not_accept_opens_nothing() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 60.0));
    lab.world.pass(59.0);
    assert_eq!(lab.refresh(&mine, grant(lease, 2, 600.0)).unwrap(), None);
    lab.world.pass(1.0);
    for _ in 0..2 {
        assert!(lab.driver.target(&mine).is_err());
        let report = lab.run(&mine, grant(lease, 2, 600.0)).unwrap();
        assert_eq!(report.phase, Phase::Starting);
        lab.world.poll();
    }
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 60.0));
    lab.world.pass(60.0);
    assert_eq!(
        code(lab.refresh(&mine, grant(lease, 2, 600.0))),
        Code::LeaseEnded
    );
    assert_eq!(code(lab.driver.target(&mine)), Code::LeaseEnded);
}

#[test]
fn renewal_and_fence_follow_the_grant() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 60.0));
    let refresh = |desired, grant: Grant| lab.driver.refresh(&mine, desired, &|| grant).unwrap();
    assert_eq!(refresh(Desired::Running, grant(lease, 2, 120.0)), None);
    lab.world.advance(90.0);
    assert!(lab.driver.target(&mine).is_ok());
    let ending = refresh(Desired::Stopped, grant(lease, 2, 30.0)).unwrap();
    assert_eq!(ending.phase, Phase::Stopping);
    lab.world.enforce();
    let ended = refresh(Desired::Stopped, grant(lease, 2, 30.0)).unwrap();
    assert_eq!(ended.phase, Phase::Stopped);
}

// Ownership

#[test]
fn a_device_set_that_is_not_exactly_the_leases_own_is_fenced() {
    type Change = fn(&mut Vec<Value>);
    let changes: [Change; 8] = [
        |set| set.push(set[0].clone()),
        |set| set.clear(),
        |set| set[0]["udid"] = json!(Uuid::new_v4()),
        |set| set[0]["name"] = json!("iPhone 17e"),
        |set| set[0]["runtime"] = json!("com.apple.CoreSimulator.SimRuntime.iOS-26-0"),
        |set| set[0]["deviceTypeIdentifier"] = json!("other"),
        |set| set[0]["isAvailable"] = json!(false),
        |set| set[0]["dataPath"] = json!("/Users/someone/Library/Developer/CoreSimulator/x"),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let lab = lab();
        let (mine, lease) = leased();
        lab.ready(&mine, grant(lease, 1, 240.0));
        let set = lab.file(&mine, "device-set");
        change(lab.world.state().simulators.get_mut(&set).unwrap());
        assert_eq!(code(lab.driver.target(&mine)), Code::Ownership, "{index}");
        let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
        assert_eq!(
            (report.phase, report.fenced),
            (Phase::Failed, true),
            "{index}"
        );
        assert_eq!(code(lab.driver.target(&mine)), Code::LeaseEnded, "{index}");
    }
}

#[test]
fn a_companion_that_controls_another_device_is_fenced() {
    let lab = lab();
    let (mine, lease) = leased();
    let now = grant(lease, 1, 240.0);
    lab.run(&mine, now).unwrap();
    lab.world.set_simulator_state(mine.machine_id, "Booted");
    lab.world.state().companion_udid = Some(Uuid::new_v4().to_string());
    let report = lab.run(&mine, now).unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Failed, true));
}

#[test]
fn a_foreign_simulator_in_the_set_is_never_deleted() {
    let (mine, lab) = lab_stopped();
    let set = lab.file(&mine, "device-set");
    let mut foreign = lab.world.state().simulators[&set][0].clone();
    foreign["udid"] = json!(Uuid::new_v4());
    foreign["name"] = json!("iPhone 17e");
    lab.world
        .state()
        .simulators
        .get_mut(&set)
        .unwrap()
        .push(foreign);
    assert_eq!(code(lab.remove(&mine)), Code::Ownership);
    assert_eq!(lab.simulators(&mine), 2);
    assert_eq!(lab.world.calls(" delete "), 0);
    lab.world.state().simulators.get_mut(&set).unwrap().pop();
    // A listing that fails proves nothing, and the removal is simply repeated.
    lab.phase(&mine);
    lab.world.state().simctl_fails = true;
    let error = lab.remove(&mine).unwrap_err();
    assert!(error.code == Code::RemovalIncomplete && error.retryable());
    assert!(set.exists());
    lab.world.state().simctl_fails = false;
    lab.remove(&mine).unwrap();
}

#[test]
fn a_removal_is_on_record_before_anything_is_deleted() {
    let (mine, lab) = lab_stopped();
    let journal = lab.world.journal(mine.machine_id, "deletion.json");
    assert_eq!(lab.phase(&mine), Phase::Stopped);
    let on_record = journal.clone();
    lab.world.during(" delete ", move || {
        assert_eq!(read(&on_record)["request"], json!(Uuid::nil()));
    });
    // The simulator is deleted and the host never learns it.
    lab.world.state().delete = Tool::Uncertain;
    assert_eq!(code(lab.remove(&mine)), Code::RemovalIncomplete);
    assert_eq!(lab.simulators(&mine), 0);
    lab.world.state().delete = Tool::Works;
    let other = lab.driver.remove(&mine, Uuid::new_v4(), Ended::Expired);
    assert_eq!(code(other), Code::Ownership);
    assert!(lab.file(&mine, "device-set").exists());
    lab.remove(&mine).unwrap();
    assert!(!lab.file(&mine, "").exists());
    assert_eq!(lab.world.calls(" delete "), 1);
}

#[test]
fn only_the_simulator_this_lease_created_is_deleted() {
    type Change = fn(&Lab, &Machine, &mut Vec<Value>);
    let changes: [Change; 10] = [
        // The same name does not make it the same simulator.
        |_, _, set| set[0]["udid"] = json!(Uuid::new_v4()),
        |_, _, set| {
            let mut twin = set[0].clone();
            twin["udid"] = json!(Uuid::new_v4());
            set.push(twin);
        },
        |_, _, set| set.push(set[0].clone()),
        // Words that `simctl delete` understands.
        |_, _, set| set[0]["udid"] = json!("all"),
        |lab, mine, set| {
            set[0]["udid"] = json!("all");
            fs::remove_file(lab.file(mine, "simulator.json")).unwrap();
        },
        |_, _, set| set[0]["runtime"] = json!("com.apple.CoreSimulator.SimRuntime.iOS-26-0"),
        |_, _, set| set[0]["dataPath"] = json!("/Users/someone/Library/Developer/x"),
        |lab, mine, _| {
            let receipt = lab.file(mine, "simulator.json");
            patch(&receipt, "fingerprint", json!("x"));
        },
        |lab, mine, _| {
            let receipt = lab.file(mine, "simulator.json");
            patch(&receipt, "deviceSet", json!("/elsewhere"));
        },
        |lab, mine, _| {
            for receipt in ["simulator.json", "create-started.json"] {
                fs::remove_file(lab.file(mine, receipt)).unwrap();
            }
        },
    ];
    for (index, change) in changes.into_iter().enumerate() {
        for resumed in [false, true] {
            let (mine, lab) = lab_stopped();
            assert_eq!(lab.phase(&mine), Phase::Stopped);
            if resumed {
                // Its own simulator's deletion failed, and then the set changed.
                let set = lab.file(&mine, "device-set");
                let own = lab.world.state().simulators[&set].clone();
                lab.world.state().delete = Tool::Uncertain;
                assert_eq!(code(lab.remove(&mine)), Code::RemovalIncomplete);
                lab.world.state().delete = Tool::Works;
                lab.world.state().simulators.insert(set, own);
            }
            let deleted = lab.world.calls(" delete ");
            let set = lab.file(&mine, "device-set");
            change(
                &lab,
                &mine,
                lab.world.state().simulators.get_mut(&set).unwrap(),
            );
            let left = lab.simulators(&mine);
            assert_eq!(code(lab.remove(&mine)), Code::Ownership, "{index}");
            assert_eq!(lab.world.calls(" delete "), deleted, "{index}");
            assert_eq!(lab.simulators(&mine), left);
            assert!(set.exists());
            let journal = lab.world.journal(mine.machine_id, "deletion.json");
            assert_eq!(journal.exists(), resumed, "{index}");
        }
    }
}

#[test]
fn an_unconfirmed_creation_removes_at_most_the_one_device_it_asked_for() {
    for (other, expected) in [("second", 2), ("type", 1)] {
        let lab = lab();
        let (mine, lease) = leased();
        lab.world.state().create = Tool::Uncertain;
        lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
        let set = lab.file(&mine, "device-set");
        {
            let mut state = lab.world.state();
            let devices = state.simulators.get_mut(&set).unwrap();
            if other == "second" {
                let mut twin = devices[0].clone();
                twin["udid"] = json!(Uuid::new_v4());
                devices.push(twin);
            } else {
                devices[0]["deviceTypeIdentifier"] = json!("other");
            }
        }
        lab.settle(&mine);
        assert_eq!(code(lab.remove(&mine)), Code::Ownership, "{other}");
        assert_eq!(lab.simulators(&mine), expected);
    }
}

#[test]
fn a_device_set_that_is_not_a_private_directory_is_never_emptied() {
    let replace: [fn(&Path, &Path); 2] = [
        |set, elsewhere| {
            fs::rename(set, elsewhere).unwrap();
            std::os::unix::fs::symlink(elsewhere, set).unwrap();
        },
        |set, _| {
            let open = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            fs::set_permissions(set, open).unwrap();
        },
    ];
    for replace in replace {
        let (mine, lab) = lab_stopped();
        assert_eq!(lab.phase(&mine), Phase::Stopped);
        replace(
            &lab.file(&mine, "device-set"),
            &lab.world.root.join("elsewhere"),
        );
        assert_eq!(code(lab.remove(&mine)), Code::Ownership);
        assert_eq!(lab.world.calls(" delete "), 0);
    }
}

#[test]
fn storage_that_vanished_is_neither_stopped_nor_started_again() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    fs::rename(lab.file(&mine, ""), lab.world.root.join("unmounted")).unwrap();
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(report.phase, Phase::Unknown);
    assert_eq!(code(lab.remove(&mine)), Code::StorageMissing);
    assert_eq!(lab.world.boots(), 1);
}
