//! Android emulator leases against a host without devices. Names say which rule holds.
mod common;

use canaveral_mobile::*;
use common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

type Machine = Assignment<AndroidDevice>;

struct Lab {
    world: Arc<World>,
    driver: AndroidDriver,
}

fn device() -> AndroidDevice {
    AndroidDevice {
        system_image: "system-images;android-36;google_apis_playstore;arm64-v8a".into(),
        profile: "pixel_8".into(),
    }
}

fn config(world: &World) -> AndroidConfig {
    AndroidConfig {
        sdk: world.root.join("sdk"),
        storage: world.root.join("d"),
        journals: world.root.join("j"),
        environment: BTreeMap::from([
            ("HOME".into(), "/home/node".into()),
            ("ANDROID_SERIAL".into(), "emulator-5600".into()),
            ("ADB_SERVER_SOCKET".into(), "tcp:other:5037".into()),
        ]),
        isolation_ports: vec![8443],
        devices: vec![(device(), Arch::Arm64)],
    }
}

fn lab() -> Lab {
    let world = World::new();
    let driver = AndroidDriver::new(config(&world), world.clone(), world.clone()).unwrap();
    Lab { world, driver }
}

fn machine(lease: Uuid) -> Machine {
    Assignment {
        machine_id: Uuid::new_v4(),
        lease,
        context: "project/request/1".into(),
        arch: Arch::Arm64,
        device: device(),
        resources: RESOURCES,
    }
}

fn leased() -> (Machine, Uuid) {
    let lease = Uuid::new_v4();
    (machine(lease), lease)
}

impl Lab {
    fn run(&self, machine: &Machine, grant: Grant) -> Result<Report> {
        self.driver.reconcile(machine, Desired::Running, &|| grant)
    }

    /// Reconciles until the device is ready.
    fn ready(&self, machine: &Machine, grant: Grant) -> Report {
        for _ in 0..4 {
            let report = self.run(machine, grant).unwrap();
            if report.phase == Phase::Ready {
                return report;
            }
            assert_eq!(report.phase, Phase::Starting, "{}", report.detail);
        }
        panic!("the device never became ready");
    }

    fn file(&self, machine: &Machine, name: &str) -> PathBuf {
        self.world.storage(machine.machine_id).join(name)
    }

    fn record(&self, machine: &Machine, name: &str) -> Value {
        read(&self.file(machine, name))
    }

    fn ini(&self, machine: &Machine) -> PathBuf {
        self.world
            .root
            .join(format!("d/avds/{}.ini", machine.device_name()))
    }

    fn remove(&self, machine: &Machine) -> Result<()> {
        self.driver.remove(machine, Uuid::nil(), Ended::Released)
    }

    /// Ends the lease and removes the device; nothing of it may be left.
    fn finish(&self, machine: &Machine) {
        self.driver.stop(machine).unwrap();
        self.world.enforce();
        self.remove(machine).unwrap();
        self.assert_gone(machine);
    }

    fn assert_gone(&self, machine: &Machine) {
        assert!(!self.file(machine, "").exists());
        assert!(!self.ini(machine).exists());
        let left: Vec<_> = fs::read_dir(self.world.root.join("d"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.contains(&machine.machine_id.to_string()))
            .collect();
        assert_eq!(left, Vec::<String>::new());
    }
}

#[track_caller]
fn code<T: std::fmt::Debug>(result: Result<T>) -> Code {
    result.unwrap_err().code
}

// Lifecycle

#[test]
fn a_lease_boots_isolated_becomes_ready_and_leaves_nothing() {
    let lab = lab();
    let (mine, lease) = leased();
    let first = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(first.phase, Phase::Starting);

    let launch = lab.record(&mine, "launch.json");
    let argv: Vec<&str> = launch["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    let name = mine.device_name();
    assert_eq!(
        argv[1..9],
        ["-avd", &*name, "-port", "5554", "-cores", "2", "-memory", "4096"]
    );
    assert!(argv.ends_with(&LEASE_ISOLATION_ARGUMENTS));
    {
        let state = lab.world.state();
        let request = &state.processes[&lab.world.storage(mine.machine_id)].request;
        assert_eq!(request["leaseId"], json!(lease));
        assert_eq!(request["env"]["HOME"], "/home/node");
        // No inherited setting may point adb at another server or device.
        for env in &state.environments {
            assert!(!env.contains_key("ANDROID_SERIAL") && !env.contains_key("ADB_SERVER_SOCKET"));
        }
        assert!(request["env"]["ANDROID_AVD_HOME"]
            .as_str()
            .unwrap()
            .ends_with("/d/avds"));
    }
    let disk = fs::read_to_string(lab.file(&mine, "device.avd/config.ini")).unwrap();
    assert_eq!(disk, "hw.cpu.arch=arm64\ndisk.dataPartition.size=12G\n");

    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Ready, false));
    assert_eq!(
        lab.record(&mine, "lease-isolation.json")["ports"],
        json!([5037, 5554, 5555, 8443, 40000])
    );
    assert_eq!(
        lab.driver.serial(&mine).unwrap().as_deref(),
        Some("emulator-5554")
    );
    // The probe runs once per boot; the other checks run every time.
    lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(lab.world.calls("canaveral-isolation"), 1);

    let stopping = lab.driver.stop(&mine).unwrap();
    assert_eq!((stopping.phase, stopping.fenced), (Phase::Stopping, true));
    assert_eq!(code(lab.driver.serial(&mine)), Code::LeaseEnded);
    assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
    lab.world.enforce();
    assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Stopped);
    lab.finish(&mine);
    // Replays are harmless until the records are dropped, and after that too.
    lab.remove(&mine).unwrap();
    lab.driver.forget(&mine).unwrap();
    assert!(!lab.world.journal(mine.machine_id, "").exists());
    lab.remove(&mine).unwrap();
}

#[test]
fn offers_name_what_is_missing() {
    let lab = lab();
    let offers = lab.driver.offers().unwrap();
    assert_eq!(
        offers[0].missing,
        Some("The system image is not installed.")
    );
    let image = "sdk/system-images/android-36/google_apis_playstore/arm64-v8a";
    fs::create_dir_all(lab.world.root.join(image)).unwrap();
    assert_eq!(lab.driver.offers().unwrap()[0].missing, None);
    fs::remove_file(lab.world.root.join("sdk/emulator/emulator")).unwrap();
    assert_eq!(code(lab.driver.offers()), Code::ToolUnavailable);
    lab.world.state().platform = Platform::Other;
    assert_eq!(code(lab.driver.offers()), Code::ToolUnavailable);
}

#[test]
fn nothing_is_created_for_a_refused_launch() {
    let lab = lab();
    let (mine, lease) = leased();
    let fenced = Grant {
        fenced: true,
        ..grant(lease, 1, 240.0)
    };
    for (bad, expected) in [
        (fenced, Code::LeaseEnded),
        (grant(lease, 1, 1.0), Code::LeaseEnded),
        (grant(Uuid::new_v4(), 1, 240.0), Code::Ownership),
        (grant(lease, 0, 240.0), Code::Ownership),
        (grant(lease, 1, f64::NAN), Code::Ownership),
    ] {
        assert_eq!(code(lab.run(&mine, bad)), expected);
    }
    let mut other = mine.clone();
    other.device.profile = "pixel_9".into();
    assert_eq!(
        code(lab.run(&other, grant(lease, 1, 240.0))),
        Code::NotOffered
    );
    let mut other = mine.clone();
    other.device.profile = "--force".into();
    assert_eq!(
        code(lab.run(&other, grant(lease, 1, 240.0))),
        Code::InvalidSpec
    );
    assert!(!lab.world.root.join("d").exists());
    assert_eq!(lab.world.state().calls.len(), 0);
    assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Stopped);
    lab.remove(&mine).unwrap();
}

// Deadline, renewal and fence

#[test]
fn one_revision_only_shortens_and_a_newer_one_replaces() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 60.0));
    let deadline = || {
        lab.record(&mine, "lease-authorization.json")["deadline"]
            .as_f64()
            .unwrap()
    };
    assert_eq!(deadline(), 1059.75);
    let refresh = |grant: Grant| lab.driver.refresh(&mine, Desired::Running, &|| grant);

    // A repeated revision changes nothing, however much time it claims.
    refresh(grant(lease, 1, 600.0)).unwrap();
    assert_eq!(deadline(), 1059.75);
    refresh(grant(lease, 2, 120.0)).unwrap();
    assert_eq!(deadline(), 1119.75);
    assert_eq!(code(refresh(grant(lease, 1, 600.0))), Code::Ownership);
    assert_eq!(
        code(refresh(grant(Uuid::new_v4(), 2, 600.0))),
        Code::Ownership
    );
    assert_eq!(deadline(), 1119.75);

    lab.world.advance(119.0);
    assert!(lab.driver.serial(&mine).is_ok());
    lab.world.advance(1.0);
    assert_eq!(code(lab.driver.serial(&mine)), Code::LeaseEnded);
    let report = lab.run(&mine, grant(lease, 3, 600.0)).unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Failed, true));
    assert_eq!(lab.world.boots(), 1);
}

#[test]
fn time_lost_while_publishing_only_shortens_the_deadline() {
    let lab = lab();
    let (mine, lease) = leased();
    // The host sleeps for ten seconds between the clock sample and the grant.
    let slow = || {
        lab.world.state().continuous += 10.0;
        grant(lease, 1, 60.0)
    };
    lab.driver
        .reconcile(&mine, Desired::Running, &slow)
        .unwrap();
    let deadline = lab.record(&mine, "lease-authorization.json")["deadline"].as_f64();
    assert!(deadline.unwrap() < lab.world.state().continuous + 60.0 - 9.0);
}

#[test]
fn a_fence_is_final_and_needs_no_clock() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    let deadline = lab.record(&mine, "lease-authorization.json")["deadline"].clone();
    lab.world.state().supervising = false;
    let fenced = Grant {
        fenced: true,
        ..grant(lease, 1, 900.0)
    };
    let report = lab
        .driver
        .refresh(&mine, Desired::Running, &|| fenced)
        .unwrap();
    assert_eq!(report.unwrap().phase, Phase::Stopping);
    // Publishing the fence does not lengthen its own revision.
    let published = lab.record(&mine, "lease-authorization.json");
    assert_eq!(published["deadline"], deadline);
    assert_eq!(code(lab.driver.serial(&mine)), Code::LeaseEnded);
    // Not even a renewal lifts it.
    assert_eq!(
        code(lab.run(&mine, grant(lease, 2, 240.0))),
        Code::LeaseEnded
    );
    let published = lab.record(&mine, "lease-authorization.json");
    assert_eq!(
        (&published["fenced"], &published["revision"]),
        (&json!(true), &json!(2))
    );

    let (other, lease) = leased();
    lab.ready(&other, grant(lease, 1, 240.0));
    lab.world.state().clock_fails = true;
    assert!(lab.driver.stop(&other).is_err());
    assert_eq!(
        lab.record(&other, "lease-authorization.json")["fenced"],
        true
    );
    assert_eq!(code(lab.remove(&other)), Code::ObservationUnavailable);
}

#[test]
fn a_fence_does_not_wait_for_a_long_reconcile() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    let fenced = Grant {
        fenced: true,
        ..grant(lease, 1, 240.0)
    };
    let during = std::cell::Cell::new(false);
    // The grant is read while `reconcile` holds the assignment's lock.
    let report = lab.driver.reconcile(&mine, Desired::Running, &|| {
        if !during.replace(true) {
            assert_eq!(code(lab.driver.stop(&mine)), Code::Busy);
            assert_eq!(code(lab.remove(&mine)), Code::Busy);
            lab.driver
                .refresh(&mine, Desired::Running, &|| fenced)
                .unwrap();
        }
        grant(lease, 1, 240.0)
    });
    assert!(during.get());
    assert_eq!(code(report), Code::LeaseEnded);
    assert_eq!(
        lab.record(&mine, "lease-authorization.json")["fenced"],
        true
    );
}

#[test]
fn a_host_restart_ends_the_old_boot_and_its_deadline() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.world.state().supervising = false;
    lab.world.state().session = Uuid::new_v4().to_string();
    assert_eq!(code(lab.driver.serial(&mine)), Code::LeaseEnded);
    let renewed = lab
        .driver
        .refresh(&mine, Desired::Running, &|| grant(lease, 2, 240.0));
    assert_eq!(code(renewed), Code::Ownership);
}

#[test]
fn a_refresh_never_launches_and_never_recreates_storage() {
    let lab = lab();
    let (mine, lease) = leased();
    let refresh = || {
        lab.driver
            .refresh(&mine, Desired::Running, &|| grant(lease, 1, 240.0))
            .unwrap()
    };
    assert_eq!(refresh(), None);
    assert!(!lab.file(&mine, "").exists());
    // A launch that is still unconfirmed is settled by `reconcile`, not by the fence poll.
    lab.world.state().launching = Launching::Vanishes;
    assert_eq!(
        code(lab.run(&mine, grant(lease, 1, 240.0))),
        Code::LaunchUnknown
    );
    assert_eq!(refresh(), None);
    assert_eq!(lab.record(&mine, "launch.json")["stopProven"], false);
    lab.finish(&mine);
    assert_eq!(refresh(), None);
    assert!(!lab.file(&mine, "").exists());
}

// Uncertain launches and lost supervisors

#[test]
fn a_lost_supervisor_fences_at_once_and_holds_the_device_until_it_is_gone() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.world.kill_supervisor(mine.machine_id, true);
    assert_eq!(code(lab.driver.serial(&mine)), Code::LeaseEnded);
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Failed, true));
    assert_eq!(
        lab.record(&mine, "lease-authorization.json")["fenced"],
        true
    );
    assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
    assert!(lab.file(&mine, "device.avd").exists());
    lab.world.child_exits(mine.machine_id);
    lab.finish(&mine);
    assert_eq!(lab.world.boots(), 1);
}

#[test]
fn a_refused_launch_is_stopped_by_proof_and_never_repeated() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.world.state().launching = Launching::Refuses;
    let refused = lab.run(&mine, grant(lease, 1, 240.0)).unwrap_err();
    assert_eq!(
        (refused.code, refused.class()),
        (Code::LaunchRefused, Class::Failed)
    );
    lab.world.state().launching = Launching::Works;
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(report.phase, Phase::Failed);
    assert_eq!(lab.world.boots(), 0);
    lab.finish(&mine);
}

#[test]
fn an_unconfirmed_launch_is_settled_by_the_process_list() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.world.state().launching = Launching::Vanishes;
    let lost = lab.run(&mine, grant(lease, 1, 240.0)).unwrap_err();
    assert_eq!(lost.class(), Class::OutcomeUnknown);
    let storage = lab.world.storage(mine.machine_id);
    for trace in [
        format!("/sdk/emulator/qemu -avd {} -port 5554", mine.device_name()),
        format!("/bin/helper lease-supervise {}", storage.display()),
    ] {
        lab.world.state().extra_lines = vec![trace];
        assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Stopping);
        assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
    }
    lab.world.state().extra_lines.clear();
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(report.phase, Phase::Failed);
    // The proof is kept: a later process with the same name changes nothing.
    lab.world.state().extra_lines = vec![format!("-avd {}", mine.device_name())];
    assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Stopped);
    lab.finish(&mine);
}

#[test]
fn work_that_never_reached_a_launch_starts_again() {
    let lab = lab();
    let (mine, lease) = leased();
    let now = grant(lease, 1, 240.0);
    lab.world.state().avdmanager = Tool::Missing;
    assert_eq!(code(lab.run(&mine, now)), Code::ToolUnavailable);
    lab.world.state().avdmanager = Tool::Works;
    lab.world.state().clock_fails = true;
    assert_eq!(code(lab.run(&mine, now)), Code::ObservationUnavailable);
    assert!(!lab.file(&mine, "launch.json").exists());
    lab.world.state().clock_fails = false;
    // The port reservation of that attempt is a leftover, not an emulator.
    assert!(lab.file(&mine, "endpoint.json").exists());
    lab.ready(&mine, now);
    assert_eq!((lab.world.boots(), lab.world.calls("create avd")), (1, 2));
    lab.finish(&mine);
}

#[test]
fn an_unconfirmed_creation_is_never_repeated_and_is_removed_once_it_is_over() {
    for outcome in [Tool::Uncertain, Tool::Fails] {
        let lab = lab();
        let (mine, lease) = leased();
        lab.world.state().avdmanager = outcome;
        for _ in 0..2 {
            let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
            assert_eq!(report.phase, Phase::Failed);
        }
        assert_eq!((lab.world.calls("create avd"), lab.world.boots()), (1, 0));
        assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Stopped);
        // An avdmanager that still runs could write after the removal.
        let running = format!(
            "java AvdManagerCli create avd --name {}",
            mine.device_name()
        );
        lab.world.state().extra_lines = vec![running];
        assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed);
        lab.world.state().extra_lines.clear();
        lab.remove(&mine).unwrap();
        lab.assert_gone(&mine);
    }
}

#[test]
fn a_stop_receipt_counts_only_for_its_own_launch() {
    for (field, value) in [
        ("leaseId", json!(Uuid::new_v4())),
        ("machineId", json!(Uuid::new_v4())),
        ("bootId", json!(Uuid::new_v4())),
        ("childPid", json!(4242)),
        ("supervisorPid", json!(4242)),
        ("groupAbsent", json!(false)),
    ] {
        let lab = lab();
        let (mine, lease) = leased();
        lab.ready(&mine, grant(lease, 1, 240.0));
        lab.world.kill_supervisor(mine.machine_id, true);
        let mut receipt = lab.record(&mine, "lease-supervisor.json");
        receipt["groupAbsent"] = json!(true);
        receipt[field] = value;
        write(&lab.file(&mine, "lease-stopped.json"), &receipt);
        assert_eq!(code(lab.remove(&mine)), Code::StopUnconfirmed, "{field}");
    }
}

#[test]
fn a_contradictory_supervisor_record_stops_everything() {
    for field in ["leaseId", "bootId", "supervisorPid", "childPid"] {
        let lab = lab();
        let (mine, lease) = leased();
        lab.ready(&mine, grant(lease, 1, 240.0));
        lab.world.kill_supervisor(mine.machine_id, false);
        let wrong = match field {
            "supervisorPid" => json!(4242),
            "childPid" => json!(1),
            _ => json!(Uuid::new_v4()),
        };
        patch(&lab.file(&mine, "lease-supervisor.json"), field, wrong);
        assert_eq!(code(lab.remove(&mine)), Code::Ownership, "{field}");
        assert!(lab.file(&mine, "device.avd").exists());
    }
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    fs::write(lab.file(&mine, "lease-supervisor.json"), "{").unwrap();
    assert_eq!(code(lab.remove(&mine)), Code::Storage);
    // A supervisor record without its launch is not guessed at either.
    fs::remove_file(lab.file(&mine, "launch.json")).unwrap();
    fs::write(lab.file(&mine, "lease-supervisor.json"), "{}").unwrap();
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(report.phase, Phase::Unknown);
}

#[test]
fn storage_that_vanished_is_neither_stopped_nor_started_again() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    let aside = lab.world.root.join("unmounted");
    fs::rename(lab.file(&mine, ""), &aside).unwrap();
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Unknown, true));
    assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Unknown);
    assert_eq!(code(lab.remove(&mine)), Code::StorageMissing);
    assert_eq!(lab.world.boots(), 1);
    fs::rename(&aside, lab.world.storage(mine.machine_id)).unwrap();
    lab.finish(&mine);
}

// Readiness

#[test]
fn readiness_waits_for_every_answer() {
    let lab = lab();
    let (mine, lease) = leased();
    let now = grant(lease, 1, 240.0);
    lab.run(&mine, now).unwrap();
    type Change = fn(&mut common::State);
    let steps: [(Change, Change); 8] = [
        (|s| s.adb.clear(), |_| {}),
        (|s| s.booted = String::new(), |s| s.booted = "1".into()),
        (
            |s| s.packages = String::new(),
            |s| s.packages = "package:/x".into(),
        ),
        (
            |s| s.debuggable = String::new(),
            |s| s.debuggable = "0".into(),
        ),
        (
            |s| s.probe = None,
            |s| s.probe = Some("1 nc: Connection refused".into()),
        ),
        (
            |s| s.probe = Some("1 nc: unknown".into()),
            |s| s.probe = Some("1 nc: Connection refused".into()),
        ),
        (
            |s| s.mappings[0] = "error".into(),
            |s| s.mappings[0].clear(),
        ),
        (|s| s.adb_fails = true, |s| s.adb_fails = false),
    ];
    let connected = lab.world.state().adb.clone();
    for (index, (spoil, mend)) in steps.into_iter().enumerate() {
        spoil(&mut lab.world.state());
        let report = lab.run(&mine, now).unwrap();
        assert_eq!(
            (report.phase, report.fenced),
            (Phase::Starting, false),
            "{index}"
        );
        mend(&mut lab.world.state());
        lab.world.state().adb = connected.clone();
    }
    assert_eq!(lab.run(&mine, now).unwrap().phase, Phase::Ready);
}

#[test]
fn an_unsafe_guest_is_fenced_and_the_reason_is_kept() {
    type Change = fn(&mut common::State);
    let cases: [(Change, &str); 5] = [
        (|s| s.debuggable = "1".into(), "user builds"),
        (|s| s.probe = Some("0 ".into()), "loopback"),
        (|s| s.canary_hits = 1, "loopback"),
        (
            |s| s.mappings[0] = "host-1 tcp:8081 tcp:8081".into(),
            "port mapping",
        ),
        (
            |s| s.mappings[1] = "emulator-5554 tcp:1 tcp:2".into(),
            "port mapping",
        ),
    ];
    for (spoil, reason) in cases {
        let lab = lab();
        let (mine, lease) = leased();
        spoil(&mut lab.world.state());
        lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
        let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
        assert_eq!((report.phase, report.fenced), (Phase::Failed, true));
        assert!(report.detail.contains(reason), "{}", report.detail);
        assert_eq!(code(lab.driver.serial(&mine)), Code::LeaseEnded);
        lab.world.enforce();
        let later = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
        assert_eq!((later.phase, later.detail), (Phase::Failed, report.detail));
        lab.finish(&mine);
    }
}

#[test]
fn a_mapping_that_appears_later_ends_a_ready_lease() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    // Another emulator's mapping is none of this lease's business.
    lab.world.state().mappings[1] = "emulator-5600 tcp:1 tcp:2".into();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.world.state().mappings[0] = "host-1 tcp:8081 tcp:8081".into();
    let report = lab.run(&mine, grant(lease, 1, 240.0)).unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Failed, true));
}

#[test]
fn a_device_that_is_not_the_launched_one_is_never_controlled() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    let set = |status: &str, name: &str| {
        let entry = (status.to_owned(), name.to_owned());
        lab.world.state().adb.insert("emulator-5554".into(), entry);
    };
    set("device", "Pixel_API_36");
    assert_eq!(code(lab.driver.serial(&mine)), Code::Ownership);
    set("offline", &mine.device_name());
    assert_eq!(code(lab.driver.serial(&mine)), Code::CommandUnknown);
    set("device", &mine.device_name());
    assert!(lab.driver.serial(&mine).is_ok());
    // Another port, or a launch with other arguments, breaks the binding.
    write(&lab.file(&mine, "endpoint.json"), &json!({ "port": 5556 }));
    assert_eq!(code(lab.driver.serial(&mine)), Code::Ownership);
    write(&lab.file(&mine, "endpoint.json"), &json!({ "port": 5554 }));
    let mut launch = lab.record(&mine, "launch.json");
    launch["argv"].as_array_mut().unwrap().pop();
    write(&lab.file(&mine, "launch.json"), &launch);
    assert_eq!(code(lab.driver.serial(&mine)), Code::Ownership);
    let mut other = mine.clone();
    other.context = "project/request/2".into();
    assert_eq!(code(lab.driver.serial(&other)), Code::Ownership);
}

// Ports

#[test]
fn every_emulator_gets_its_own_port_pair() {
    let lab = lab();
    let port = |machine: &Machine| {
        lab.record(machine, "endpoint.json")["port"]
            .as_u64()
            .unwrap()
    };
    let foreign = ("device".to_owned(), "Pixel_API_36".to_owned());
    lab.world
        .state()
        .adb
        .insert("emulator-5554".into(), foreign);
    lab.world.state().busy_ports.insert(5557);
    let (one, lease) = leased();
    lab.run(&one, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(port(&one), 5558);
    // Reserved in storage, even while the emulator is not connected yet.
    lab.world.state().adb.clear();
    let (two, lease) = leased();
    lab.run(&two, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(port(&two), 5554);
    let (three, lease) = leased();
    lab.run(&three, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(port(&three), 5560);

    lab.world.state().busy_ports = (5554..=5681).collect();
    let (four, lease) = leased();
    let error = lab.run(&four, grant(lease, 1, 240.0)).unwrap_err();
    assert!(error.code == Code::NoPort && error.retryable());
    lab.world.state().busy_ports = (5554..5680).collect();
    lab.run(&four, grant(lease, 1, 240.0)).unwrap();
    assert_eq!(port(&four), 5680);
}

#[test]
fn a_foreign_entry_in_device_storage_stops_port_reservation() {
    let lab = lab();
    let (mine, lease) = leased();
    fs::create_dir_all(lab.world.root.join("d")).unwrap();
    fs::write(lab.world.storage(Uuid::new_v4()), "").unwrap();
    assert_eq!(
        code(lab.run(&mine, grant(lease, 1, 240.0))),
        Code::Ownership
    );
    assert_eq!(lab.world.boots(), 0);
}

// Device reuse

#[test]
fn a_device_is_never_handed_to_a_second_lease() {
    let lab = lab();
    let (first, lease) = leased();
    lab.ready(&first, grant(lease, 1, 240.0));
    fs::write(lab.file(&first, "device.avd/data"), "private").unwrap();
    let other = Uuid::new_v4();
    let second = Assignment {
        lease: other,
        ..first.clone()
    };
    let now = grant(other, 1, 240.0);
    assert_eq!(code(lab.run(&second, now)), Code::Ownership);
    assert_eq!(code(lab.driver.serial(&second)), Code::Ownership);
    assert_eq!(code(lab.driver.stop(&second)), Code::Ownership);
    assert_eq!(code(lab.remove(&second)), Code::Ownership);
    let refreshed = lab.driver.refresh(&second, Desired::Stopped, &|| now);
    assert_eq!(code(refreshed), Code::Ownership);
    // None of that reached the first lease.
    assert!(lab.driver.serial(&first).is_ok());

    lab.finish(&first);
    assert_eq!(code(lab.run(&second, now)), Code::LeaseEnded);
    let (next, lease) = leased();
    lab.ready(&next, grant(lease, 1, 240.0));
    assert!(!lab.file(&next, "device.avd/data").exists());
    assert_eq!(lab.world.boots(), 2);
}

// Removal

#[test]
fn a_removal_resumes_after_a_crash_at_every_step() {
    for step in 0..3 {
        let lab = lab();
        let (mine, lease) = leased();
        lab.ready(&mine, grant(lease, 1, 240.0));
        let storage = lab.world.storage(mine.machine_id);
        let aside = lab.world.root.join("aside");
        let copy = std::process::Command::new("cp")
            .args(["-Rp".as_ref(), storage.as_os_str(), aside.as_os_str()])
            .status();
        assert!(copy.unwrap().success());
        let ini = fs::read(lab.ini(&mine)).unwrap();
        lab.finish(&mine);
        // Put back what the interrupted removal had not deleted yet.
        let journal = lab.world.journal(mine.machine_id, "deletion.json");
        let quarantine = format!("d/.removing-{}-{}", mine.machine_id, Uuid::nil());
        let target = if step == 0 {
            storage
        } else {
            lab.world.root.join(quarantine)
        };
        fs::rename(&aside, &target).unwrap();
        use std::os::unix::fs::MetadataExt;
        let id = |path: &std::path::Path| {
            let found = fs::metadata(path).unwrap();
            json!(format!("{}/{}", found.dev(), found.ino()))
        };
        patch(&journal, "storage", id(&target));
        if step < 2 {
            fs::write(lab.ini(&mine), &ini).unwrap();
            patch(&journal, "registration", id(&lab.ini(&mine)));
        }
        patch(&journal, "state", json!("removing"));

        // While it is open, the device is stopped and can never start again.
        assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Stopped);
        assert_eq!(
            code(lab.run(&mine, grant(lease, 2, 240.0))),
            Code::LeaseEnded
        );
        assert_eq!(code(lab.driver.forget(&mine)), Code::RemovalIncomplete);
        let other = lab.driver.remove(&mine, Uuid::new_v4(), Ended::Released);
        assert_eq!(code(other), Code::Ownership);
        lab.remove(&mine).unwrap();
        lab.assert_gone(&mine);
        assert_eq!(lab.world.boots(), 1);
    }
}

#[test]
fn a_removal_never_deletes_what_was_swapped_in() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    lab.finish(&mine);
    let journal = lab.world.journal(mine.machine_id, "deletion.json");
    let storage = lab.world.storage(mine.machine_id);
    fs::create_dir(&storage).unwrap();
    fs::write(storage.join("precious"), "").unwrap();
    assert_eq!(code(lab.remove(&mine)), Code::StorageChanged);
    patch(&journal, "state", json!("removing"));
    patch(&journal, "storage", json!("1/1"));
    assert_eq!(code(lab.remove(&mine)), Code::StorageChanged);
    assert!(storage.join("precious").exists());
    fs::rename(&storage, lab.world.root.join("kept")).unwrap();
    fs::write(lab.ini(&mine), "path=/elsewhere").unwrap();
    patch(&journal, "registration", json!("1/1"));
    assert_eq!(code(lab.remove(&mine)), Code::StorageChanged);
    assert!(lab.ini(&mine).exists());
}

#[test]
fn a_foreign_virtual_device_is_not_removed() {
    let spoil: [fn(&Lab, &Machine); 5] = [
        |lab, mine| fs::write(lab.ini(mine), "path=/Users/someone/.android/avd/x.avd\n").unwrap(),
        |lab, mine| {
            let own = format!("path={}\n", lab.file(mine, "device.avd").display());
            fs::write(lab.ini(mine), format!("{own}path=/elsewhere\n")).unwrap();
        },
        |lab, mine| {
            patch(
                &lab.file(mine, "avd-created.json"),
                "fingerprint",
                json!("x"),
            )
        },
        |lab, mine| {
            patch(
                &lab.file(mine, "avd-create-started.json"),
                "name",
                json!("x"),
            )
        },
        |lab, mine| {
            let avd = lab.file(mine, "device.avd");
            fs::rename(&avd, lab.world.root.join("moved")).unwrap();
            std::os::unix::fs::symlink(lab.world.root.join("moved"), &avd).unwrap();
        },
    ];
    for (index, spoil) in spoil.into_iter().enumerate() {
        let lab = lab();
        let (mine, lease) = leased();
        lab.ready(&mine, grant(lease, 1, 240.0));
        lab.driver.stop(&mine).unwrap();
        lab.world.enforce();
        spoil(&lab, &mine);
        assert_eq!(code(lab.remove(&mine)), Code::Ownership, "{index}");
        assert!(lab.file(&mine, "launch.json").exists() && lab.ini(&mine).exists());
        assert!(!lab.world.journal(mine.machine_id, "deletion.json").exists());
    }
}

#[test]
fn a_withdrawn_offer_never_strands_a_lease() {
    let lab = lab();
    let (mine, lease) = leased();
    lab.ready(&mine, grant(lease, 1, 240.0));
    let mut withdrawn = config(&lab.world);
    withdrawn.devices.clear();
    let driver = AndroidDriver::new(withdrawn, lab.world.clone(), lab.world.clone()).unwrap();
    driver.stop(&mine).unwrap();
    lab.world.enforce();
    driver.remove(&mine, Uuid::nil(), Ended::Released).unwrap();
    lab.assert_gone(&mine);
}
