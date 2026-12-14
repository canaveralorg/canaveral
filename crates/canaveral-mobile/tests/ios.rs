//! iOS simulator leases against a host without CoreSimulator. Names say which rule holds.
mod common;

use canaveral_mobile::*;
use common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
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
        self.driver.stop(machine).unwrap().phase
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
    assert_eq!(lab.run(&mine, now).unwrap().phase, Phase::Ready);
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
    let open = driver(&world, true);
    assert_eq!(open.offers().unwrap()[0].missing, None);
    world.state().platform = Platform::Linux;
    assert_eq!(code(open.offers()), Code::ToolUnavailable);
    assert_eq!(
        code(open.reconcile(&mine, Desired::Running, &now)),
        Code::NotOffered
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
        image(RUNTIME, "com.apple.CoreSimulator.SimDeviceType.iPad"),
    ];
    let driver = IosDriver::new(config, world.clone(), world.clone()).unwrap();
    let missing: Vec<_> = driver.offers().unwrap().iter().map(|o| o.missing).collect();
    let runtime = Some("The iOS runtime is not installed or not available.");
    assert_eq!(
        missing,
        [runtime, runtime, Some("The device type is not installed.")]
    );
    fs::remove_file(world.root.join("idb_companion")).unwrap();
    assert_eq!(code(driver.offers()), Code::ToolUnavailable);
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
        lab.remove(&mine).unwrap();
        assert_eq!(lab.simulators(&mine), 0);
        assert!(!lab.file(&mine, "").exists());
    }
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
