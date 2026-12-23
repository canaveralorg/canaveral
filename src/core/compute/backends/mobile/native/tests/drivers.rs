//! The mobile drivers against the real lease supervisor. The emulator, simulator and SDK
//! tools are shell scripts; the supervisor, its clock, locks, signals, process table and
//! records are the real ones. No device is booted.
use canaveral_mobile::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const RESOURCES: Resources = Resources {
    cpu: 2,
    memory_mib: 4096,
    disk_gib: 12,
};

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        // Short, because a simulator's socket path is bounded.
        let name = format!("cvn-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let root = fs::canonicalize("/tmp").unwrap().join(name);
        fs::create_dir_all(root.join("run")).unwrap();
        Self(root)
    }

    fn script(&self, path: &str, body: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn file(&self, machine_id: Uuid, name: &str) -> PathBuf {
        self.0.join("d").join(machine_id.to_string()).join(name)
    }

    fn record(&self, machine_id: Uuid, name: &str) -> Value {
        fs::read(self.file(machine_id, name))
            .map_or(Value::Null, |data| serde_json::from_slice(&data).unwrap())
    }

    fn pid(&self, machine_id: Uuid, key: &str) -> i32 {
        self.record(machine_id, "lease-supervisor.json")[key]
            .as_i64()
            .unwrap() as i32
    }
}

impl Drop for Root {
    /// A failed test must not leave a stand-in running. Every one of them names this root.
    fn drop(&mut self) {
        let listed = std::process::Command::new("/bin/ps")
            .args(["-axww", "-o", "pid=,command="])
            .output()
            .unwrap();
        let root = format!("{}/", self.0.display());
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            let (pid, command) = line.trim().split_once(' ').unwrap_or_default();
            if let (true, Ok(pid)) = (command.contains(&root), pid.parse::<i32>()) {
                kill(pid, libc::SIGKILL);
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn kill(pid: i32, signal: i32) {
    unsafe { libc::kill(pid, signal) };
}

fn gone(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == -1 }
}

#[track_caller]
fn eventually(limit: u64, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(limit);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn host() -> Arc<NativeHost> {
    let helper = env!("CARGO_BIN_EXE_canaveral-mobile-native");
    Arc::new(NativeHost::new(helper.into()).unwrap())
}

fn environment() -> BTreeMap<String, String> {
    BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())])
}

/// A grant that runs out by itself, as a real lease does.
fn until(lease: Uuid, revision: u64, end: Instant) -> impl Fn() -> Grant {
    move || Grant {
        lease,
        revision,
        remaining_seconds: end.saturating_duration_since(Instant::now()).as_secs_f64(),
        fenced: false,
    }
}

fn after(seconds: u64) -> Instant {
    Instant::now() + Duration::from_secs(seconds)
}

// Android

const EMULATOR: &str = r#"#!/bin/sh
run=$(dirname "$0")/../../run
echo "$2" > "$run/$4.name"
/bin/sh -c 'sleep 600; :' "$0" &
echo $! > "$run/$4.child"
echo $$ > "$run/$4.pid"
wait
"#;

const ADB: &str = r#"#!/bin/sh
run=$(dirname "$0")/../../run
case "$*" in
  devices)
    echo "List of devices attached"
    for file in "$run"/*.pid; do
      [ -f "$file" ] && kill -0 "$(cat "$file")" 2>/dev/null && printf 'emulator-%s\tdevice\n' "$(basename "$file" .pid)"
    done
    exit 0 ;;
  *"emu avd name") cat "$run/${2#emulator-}.name"; echo OK ;;
  *sys.boot_completed) echo 1 ;;
  *ro.debuggable) echo 0 ;;
  *"pm path android") echo package:/system/framework/framework-res.apk ;;
  *--list) ;;
  *canaveral-isolation*)
    for port in $(printf %s "$*" | sed -n 's/.*for p in \([0-9 ]*\);.*/\1/p'); do
      echo "canaveral-isolation $port 1 nc: connect: Connection refused"
    done
    echo canaveral-isolation-done ;;
  *) exit 64 ;;
esac
"#;

const AVDMANAGER: &str = r#"#!/bin/sh
mkdir "${10}" && echo hw.cpu.arch=arm64 > "${10}/config.ini" && echo "path=${10}" > "$ANDROID_AVD_HOME/$4.ini"
"#;

struct Android {
    root: Root,
    driver: AndroidDriver,
}

fn android() -> Android {
    let root = Root::new();
    root.script("sdk/emulator/emulator", EMULATOR);
    root.script("sdk/platform-tools/adb", ADB);
    root.script("sdk/cmdline-tools/latest/bin/avdmanager", AVDMANAGER);
    let config = AndroidConfig {
        sdk: root.0.join("sdk"),
        storage: root.0.join("d"),
        journals: root.0.join("j"),
        environment: environment(),
        isolation_ports: vec![],
        devices: vec![(android_device(), Arch::Arm64)],
    };
    let driver = AndroidDriver::new(config, Arc::new(ProcessRunner), host()).unwrap();
    Android { root, driver }
}

fn android_device() -> AndroidDevice {
    AndroidDevice {
        system_image: "system-images;android-36;google_apis_playstore;arm64-v8a".into(),
        profile: "pixel_8".into(),
    }
}

fn emulator(lease: Uuid) -> Assignment<AndroidDevice> {
    Assignment {
        machine_id: Uuid::new_v4(),
        lease,
        context: String::new(),
        arch: Arch::Arm64,
        device: android_device(),
        resources: RESOURCES,
    }
}

impl Android {
    fn ready(&self, machine: &Assignment<AndroidDevice>, grant: GrantSource) {
        eventually(20, "the emulator is ready", || {
            let report = self
                .driver
                .reconcile(machine, Desired::Running, grant)
                .unwrap();
            report.phase == Phase::Ready
        });
    }

    /// The emulator and the process it started.
    fn processes(&self, machine: &Assignment<AndroidDevice>) -> [i32; 2] {
        let port = self.root.record(machine.machine_id, "endpoint.json")["port"].clone();
        ["pid", "child"].map(|kind| {
            let file = self.root.0.join(format!("run/{port}.{kind}"));
            fs::read_to_string(file).unwrap().trim().parse().unwrap()
        })
    }

    fn remove(&self, machine: &Assignment<AndroidDevice>) -> Result<()> {
        self.driver.remove(machine, Uuid::nil(), Ended::Released)
    }
}

#[test]
fn an_emulator_ends_at_its_renewed_deadline_without_its_host() {
    let lab = android();
    let lease = Uuid::new_v4();
    let mine = emulator(lease);
    let first = after(4);
    lab.ready(&mine, &until(lease, 1, first));
    let processes = lab.processes(&mine);
    assert_eq!(lab.root.pid(mine.machine_id, "childPid"), processes[0]);
    let renewed = after(8);
    let refreshed = lab
        .driver
        .refresh(&mine, Desired::Running, &until(lease, 2, renewed));
    assert_eq!(refreshed.unwrap(), None);

    // From here the host does nothing at all. The supervisor alone decides.
    std::thread::sleep((first + Duration::from_secs(1)).saturating_duration_since(Instant::now()));
    assert!(
        !gone(processes[0]),
        "the renewal did not reach the supervisor"
    );
    eventually(15, "the deadline stops the emulator", || {
        processes.iter().all(|pid| gone(*pid))
    });
    assert!(Instant::now() + Duration::from_secs(1) > renewed);
    let stopped = || lab.root.record(mine.machine_id, "lease-stopped.json");
    eventually(10, "the supervisor writes its receipt", || {
        !stopped().is_null()
    });
    assert_eq!(
        (&stopped()["reason"], &stopped()["groupAbsent"]),
        (&json!("expired"), &json!(true))
    );

    assert_eq!(lab.driver.stop(&mine).unwrap().phase, Phase::Stopped);
    lab.remove(&mine).unwrap();
    assert!(!lab.root.file(mine.machine_id, "").exists());
}

#[test]
fn a_renewal_the_supervisor_sees_too_late_opens_nothing() {
    let lab = android();
    let lease = Uuid::new_v4();
    let mine = emulator(lease);
    let first = after(6);
    lab.ready(&mine, &until(lease, 1, first));
    let processes = lab.processes(&mine);
    // It is alive and holds its lock, but it does not get to run for a while.
    let supervisor = lab.root.pid(mine.machine_id, "supervisorPid");
    kill(supervisor, libc::SIGSTOP);
    let renewal = until(lease, 2, after(120));
    let refresh = || lab.driver.refresh(&mine, Desired::Running, &renewal);
    assert_eq!(refresh().unwrap(), None);
    assert!(lab.driver.serial(&mine).is_ok());
    std::thread::sleep(first.saturating_duration_since(Instant::now()));
    assert!(lab.driver.serial(&mine).is_err());
    let report = lab.driver.reconcile(&mine, Desired::Running, &renewal);
    assert_ne!(report.unwrap().phase, Phase::Ready);
    kill(supervisor, libc::SIGCONT);
    eventually(15, "the first deadline stops the emulator", || {
        assert!(lab.driver.serial(&mine).is_err());
        processes.iter().all(|pid| gone(*pid))
    });
    eventually(10, "the stop is proven", || lab.remove(&mine).is_ok());
}

#[test]
fn a_fence_stops_the_emulator_and_proves_it() {
    let lab = android();
    let lease = Uuid::new_v4();
    let mine = emulator(lease);
    lab.ready(&mine, &until(lease, 1, after(120)));
    let processes = lab.processes(&mine);
    assert_eq!(lab.remove(&mine).unwrap_err().code, Code::StopUnconfirmed);
    assert_eq!(lab.driver.serial(&mine).unwrap_err().code, Code::LeaseEnded);
    eventually(15, "the fence stops the emulator", || {
        lab.remove(&mine).is_ok()
    });
    assert!(processes.iter().all(|pid| gone(*pid)));
}

#[test]
fn a_killed_supervisor_fences_the_lease_until_its_emulator_is_gone() {
    let lab = android();
    let lease = Uuid::new_v4();
    let mine = emulator(lease);
    let grant = until(lease, 1, after(120));
    lab.ready(&mine, &grant);
    let [leader, child] = lab.processes(&mine);
    kill(
        lab.root.pid(mine.machine_id, "supervisorPid"),
        libc::SIGKILL,
    );
    eventually(10, "the kernel releases the lock", || {
        lab.driver
            .serial(&mine)
            .is_err_and(|error| error.code == Code::LeaseEnded)
    });
    let report = lab
        .driver
        .reconcile(&mine, Desired::Running, &grant)
        .unwrap();
    assert_eq!((report.phase, report.fenced), (Phase::Failed, true));
    // Its leader is gone, but the group still has a member.
    kill(leader, libc::SIGKILL);
    eventually(10, "the leader ends", || gone(leader));
    assert_eq!(lab.remove(&mine).unwrap_err().code, Code::StopUnconfirmed);
    kill(-leader, libc::SIGKILL);
    eventually(10, "the group ends", || gone(child));
    lab.remove(&mine).unwrap();
}

#[test]
fn the_supervisors_refusal_proves_that_nothing_started() {
    let lab = android();
    let lease = Uuid::new_v4();
    let mine = emulator(lease);
    let grant = until(lease, 1, after(120));
    // Storage exists, and then a record of an earlier launch turns up in it.
    let tool = lab.root.0.join("sdk/cmdline-tools/latest/bin/avdmanager");
    fs::rename(&tool, tool.with_extension("away")).unwrap();
    let missing = lab
        .driver
        .reconcile(&mine, Desired::Running, &grant)
        .unwrap_err();
    assert_eq!(missing.code, Code::ToolUnavailable);
    fs::rename(tool.with_extension("away"), &tool).unwrap();
    fs::write(lab.root.file(mine.machine_id, "lease-fenced.json"), "{}").unwrap();
    let refused = lab
        .driver
        .reconcile(&mine, Desired::Running, &grant)
        .unwrap_err();
    assert_eq!(refused.code, Code::LaunchRefused);
    assert_eq!(fs::read_dir(lab.root.0.join("run")).unwrap().count(), 0);
    lab.remove(&mine).unwrap();
}

// iOS

#[cfg(target_os = "macos")]
mod ios {
    use super::*;

    const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
    const PHONE: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17e";

    /// `boot` leaves a `launchd_sim` that is no child of the supervisor, as CoreSimulator does.
    const XCRUN: &str = r#"#!/bin/bash
if [ "$#" = 4 ] && [ "$1 $2 $4" = "simctl list --json" ]; then
  case "$3" in
    runtimes)
      printf '{"runtimes":[{"identifier":"%s","isAvailable":true,"supportedDeviceTypes":[{"identifier":"%s"}]}]}\n' \
        "$FIXTURE_IOS_RUNTIME" "$FIXTURE_IOS_DEVICE_TYPE"
      exit 0 ;;
    devicetypes)
      printf '{"devicetypes":[{"identifier":"%s"}]}\n' "$FIXTURE_IOS_DEVICE_TYPE"
      exit 0 ;;
  esac
fi
[ "$1 $2" = "simctl --set" ] || exit 64
root=$(/usr/bin/dirname "$0") set=$3 verb=$4
shift 4
running() { [ -s "$set/$1.pid" ] && kill -0 "$(<"$set/$1.pid")" 2>/dev/null; }
case "$verb" in
  create)
    udid=$(/usr/bin/uuidgen)
    /bin/mkdir "$set/$udid"
    echo 'trap "kill \$!; exit 0" TERM; echo $$ > "$1"; /bin/sleep 600 & wait' > "$set/$udid/launchd.sh"
    printf '%s\n' "$1" "$2" "$3" > "$set/$udid.device"
    echo "$udid" ;;
  list)
    printf '{"devices":{"none":[]'
    for file in "$set"/*.device; do
      [ -f "$file" ] || continue
      udid=$(/usr/bin/basename "$file" .device) state=Shutdown
      running "$udid" && state=Booted
      { read -r name; read -r kind; read -r runtime; } < "$file"
      printf ',"%s":[{"udid":"%s","name":"%s","state":"%s","isAvailable":true,"deviceTypeIdentifier":"%s","dataPath":"%s"}]' \
        "$runtime" "$udid" "$name" "$state" "$kind" "$set/$udid/data"
    done
    echo '}}' ;;
  boot)
    echo boot >> "$root/run/boots"
    set -m
    (exec -a launchd_sim /bin/bash "$set/$1/launchd.sh" "$set/$1.pid") < /dev/null > /dev/null 2>&1 &
    disown
    for _ in {1..100}; do running "$1" && exit 0; /bin/sleep 0.05; done
    exit 1 ;;
  shutdown)
    running "$1" || exit 1
    kill "$(<"$set/$1.pid")"
    for _ in {1..100}; do running "$1" || exit 0; /bin/sleep 0.05; done
    exit 1 ;;
  delete) /bin/rm -rf "$set/$1" "$set/$1".* ;;
  bootstatus) [ $# = 1 ] && running "$1" ;;
  listapps | spawn) echo ok ;;
  *) exit 64 ;;
esac
"#;

    const COMPANION: &str = "#!/bin/bash\ntrap 'kill $!; exit 0' TERM\n/bin/sleep 600 &\nwait\n";

    const IDB: &str = r#"#!/bin/bash
set=$(/usr/bin/dirname "$2")/device-set
printf '{"udid":"%s","state":"Booted"}' "$(/usr/bin/basename "$set"/*.device .device)"
"#;

    struct Ios {
        root: Root,
        driver: IosDriver,
    }

    type Machine = Assignment<IosDevice>;

    /// Keep simulator admission deterministic while using real processes for the SDK
    /// stand-ins and the native supervisor.
    struct IosCommands;

    impl CommandRunner for IosCommands {
        fn run(&self, command: &Command) -> std::result::Result<CommandOutput, RunFailure> {
            let args = command.argv.iter().map(String::as_str).collect::<Vec<_>>();
            let stdout = match args.as_slice() {
                ["/usr/bin/vm_stat"] => concat!(
                    "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n",
                    "Pages free: 65536.\n",
                    "Pages speculative: 32768.\n",
                    "File-backed pages: 557056.\n",
                ),
                ["/usr/sbin/sysctl", "-n", "kern.memorystatus_vm_pressure_level"] => "1\n",
                ["/usr/bin/vm_stat" | "/usr/sbin/sysctl", ..] => {
                    panic!("unexpected admission command: {args:?}")
                }
                _ => return ProcessRunner.run(command),
            };
            Ok(CommandOutput {
                status: Some(0),
                stdout: stdout.as_bytes().to_vec(),
            })
        }
    }

    fn lab() -> Ios {
        let root = Root::new();
        let device = IosDevice {
            runtime: RUNTIME.into(),
            device_type: PHONE.into(),
        };
        let mut environment = environment();
        environment.extend([
            ("FIXTURE_IOS_RUNTIME".into(), RUNTIME.into()),
            ("FIXTURE_IOS_DEVICE_TYPE".into(), PHONE.into()),
        ]);
        let config = IosConfig {
            storage: root.0.join("d"),
            journals: root.0.join("j"),
            xcrun: root.script("xcrun", XCRUN),
            idb: root.script("idb", IDB),
            idb_companion: root.script("idb_companion", COMPANION),
            environment,
            images: vec![IosImage {
                device,
                arch: Arch::Arm64,
                shared_host: true,
            }],
        };
        let driver = IosDriver::new(config, Arc::new(IosCommands), host()).unwrap();
        Ios { root, driver }
    }

    fn simulator(lease: Uuid) -> Machine {
        Assignment {
            machine_id: Uuid::new_v4(),
            lease,
            context: String::new(),
            arch: Arch::Arm64,
            device: IosDevice {
                runtime: RUNTIME.into(),
                device_type: PHONE.into(),
            },
            resources: RESOURCES,
        }
    }

    impl Ios {
        fn ready(&self, machine: &Machine, grant: GrantSource) {
            eventually(30, "the simulator is ready", || {
                let report = self
                    .driver
                    .reconcile(machine, Desired::Running, grant)
                    .unwrap();
                assert_ne!(report.phase, Phase::Failed, "{}", report.detail);
                report.phase == Phase::Ready
            });
        }

        fn launchd(&self, machine: &Machine) -> i32 {
            let udid = self.driver.target(machine).unwrap().udid;
            let file = self
                .root
                .file(machine.machine_id, &format!("device-set/{udid}.pid"));
            fs::read_to_string(file).unwrap().trim().parse().unwrap()
        }

        fn removed(&self, machine: &Machine) -> bool {
            match self.driver.remove(machine, Uuid::nil(), Ended::Expired) {
                Ok(()) => true,
                Err(error) if error.code == Code::StopUnconfirmed => false,
                Err(error) => panic!("{error}"),
            }
        }

        fn boots(&self) -> usize {
            let file = self.root.0.join("run/boots");
            fs::read_to_string(file).unwrap().lines().count()
        }
    }

    #[test]
    fn a_simulator_ends_at_its_deadline_without_its_host() {
        let lab = lab();
        let lease = Uuid::new_v4();
        let mine = simulator(lease);
        lab.ready(&mine, &until(lease, 1, after(8)));
        let launchd = lab.launchd(&mine);
        eventually(30, "the deadline shuts the simulator down", || {
            gone(launchd)
        });
        let stopped = || lab.root.record(mine.machine_id, "lease-stopped.json");
        eventually(40, "the supervisor proves the stop", || {
            !stopped().is_null()
        });
        for (field, value) in [
            ("reason", json!("expired")),
            ("groupAbsent", json!(true)),
            ("treeAbsent", json!(true)),
            ("deviceState", json!("Shutdown")),
        ] {
            assert_eq!(stopped()[field], value, "{field}");
        }
        assert!(lab.removed(&mine));
        assert!(!lab.root.file(mine.machine_id, "").exists());
        assert_eq!(lab.boots(), 1);
    }

    #[test]
    fn a_killed_supervisor_is_recovered_once_the_simulator_stays_down() {
        let lab = lab();
        let lease = Uuid::new_v4();
        let mine = simulator(lease);
        lab.ready(&mine, &until(lease, 1, after(120)));
        let launchd = lab.launchd(&mine);
        let companion = lab.root.pid(mine.machine_id, "childPid");
        // The supervisor has to have recorded the tree it watches.
        eventually(10, "the tree is recorded", || {
            lab.root.record(mine.machine_id, "lease-tree.json") != Value::Null
        });
        kill(
            lab.root.pid(mine.machine_id, "supervisorPid"),
            libc::SIGKILL,
        );
        eventually(10, "access ends with the supervisor", || {
            lab.driver
                .target(&mine)
                .is_err_and(|error| error.code == Code::LeaseEnded)
        });
        // The simulator still runs: nothing is removed and nothing is signalled.
        assert!(!lab.removed(&mine));
        assert!(!gone(launchd) && !gone(companion));
        kill(launchd, libc::SIGTERM);
        kill(-companion, libc::SIGTERM);
        let down = Instant::now();
        eventually(60, "the stop is proven", || lab.removed(&mine));
        assert!(down.elapsed() >= Duration::from_secs(5));
        assert_eq!(lab.boots(), 1);
    }
}
