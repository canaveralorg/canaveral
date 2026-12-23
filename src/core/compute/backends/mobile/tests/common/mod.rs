//! A host without devices. It keeps the records the native supervisor keeps and answers
//! the tools from plain state, so a test can stop the world at any point.
#![allow(dead_code)]
use canaveral_mobile::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Launching {
    Works,
    /// Exit 75: nothing was spawned.
    Refuses,
    /// The answer is lost and nothing was recorded.
    Vanishes,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tool {
    Works,
    Missing,
    Fails,
    /// Creates its result and then loses the answer.
    Uncertain,
}

pub struct Process {
    pub request: Value,
    pub held: bool,
    pub alive: bool,
    pub supervisor: i32,
    pub child: i32,
    /// The terms its supervisor accepted last. Only its own poll changes them.
    pub revision: u64,
    pub deadline: f64,
    /// It decided to stop the device. It still holds its lock and has written nothing yet.
    pub stopping: bool,
}

/// Something that happens while the host waits for one answer.
type Hook = (String, Box<dyn FnOnce() + Send>);

pub struct State {
    pub continuous: f64,
    pub session: String,
    pub clock_fails: bool,
    pub platform: Platform,
    pub launching: Launching,
    /// Whether supervisors act on their authorization at all.
    pub supervising: bool,
    pub processes: BTreeMap<PathBuf, Process>,
    pub extra_lines: Vec<String>,
    pub busy_ports: BTreeSet<u16>,
    pub hook: Option<Hook>,
    pub calls: Vec<Vec<String>>,
    pub environments: Vec<BTreeMap<String, String>>,
    pub next_pid: i32,
    // Android
    pub avdmanager: Tool,
    pub adb: BTreeMap<String, (String, String)>,
    pub adb_fails: bool,
    pub booted: String,
    pub packages: String,
    pub debuggable: String,
    /// The answer per port, or no probe at all.
    pub probe: Option<String>,
    pub canary_hits: usize,
    pub mappings: [String; 2],
    // iOS
    pub create: Tool,
    pub delete: Tool,
    pub simulators: BTreeMap<PathBuf, Vec<Value>>,
    pub simctl_fails: bool,
    pub vm_stat: String,
    pub memory_pressure: &'static str,
    pub tree: TreeState,
    pub tree_observed: bool,
    /// The supervisor left its teardown marker, so recovery has to finish it.
    pub tree_pending: bool,
    pub recoveries: Vec<TreeProbe>,
    pub companion_udid: Option<String>,
}

pub struct World {
    pub root: PathBuf,
    state: Mutex<State>,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl World {
    pub fn new() -> Arc<Self> {
        // Short, because a simulator's socket path is bounded.
        let name = format!("cvm-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let root = fs::canonicalize("/tmp").unwrap().join(name);
        for dir in [
            "sdk/platform-tools",
            "sdk/emulator",
            "sdk/cmdline-tools/latest/bin",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "sdk/platform-tools/adb",
            "sdk/emulator/emulator",
            "sdk/cmdline-tools/latest/bin/avdmanager",
            "idb",
            "idb_companion",
        ] {
            fs::write(root.join(file), "").unwrap();
        }
        Arc::new(Self {
            root,
            state: Mutex::new(State {
                continuous: 1000.0,
                session: Uuid::new_v4().to_string(),
                clock_fails: false,
                platform: Platform::MacOs,
                launching: Launching::Works,
                supervising: true,
                processes: BTreeMap::new(),
                extra_lines: Vec::new(),
                busy_ports: BTreeSet::new(),
                hook: None,
                calls: Vec::new(),
                environments: Vec::new(),
                next_pid: 100_000,
                avdmanager: Tool::Works,
                adb: BTreeMap::new(),
                adb_fails: false,
                booted: "1".into(),
                packages: "package:/system/framework/framework-res.apk".into(),
                debuggable: "0".into(),
                probe: Some("1 nc: connect: Connection refused".into()),
                canary_hits: 0,
                mappings: [String::new(), String::new()],
                create: Tool::Works,
                delete: Tool::Works,
                simulators: BTreeMap::new(),
                simctl_fails: false,
                vm_stat: memory_pages(524_288, 0, 0),
                memory_pressure: "1",
                tree: TreeState::Present,
                tree_observed: true,
                tree_pending: true,
                recoveries: Vec::new(),
                companion_udid: None,
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn storage(&self, machine_id: Uuid) -> PathBuf {
        self.root.join("d").join(machine_id.to_string())
    }

    pub fn journal(&self, machine_id: Uuid, file: &str) -> PathBuf {
        self.root.join("j").join(machine_id.to_string()).join(file)
    }

    /// Time passes and the supervisors keep up with it.
    pub fn advance(&self, seconds: f64) {
        self.enforce();
        self.pass(seconds);
        self.enforce();
    }

    /// Time passes between two polls: no supervisor has looked since.
    pub fn pass(&self, seconds: f64) {
        self.state().continuous += seconds;
    }

    /// Every live supervisor reads its authorization once, by the native rules. One that
    /// decides to stop goes on holding its lock, and nothing on disk says so yet.
    pub fn poll(&self) {
        let mut state = self.state();
        if !state.supervising {
            return;
        }
        let (now, session) = (state.continuous, state.session.clone());
        for (storage, process) in &mut state.processes {
            if !process.held || process.stopping {
                continue;
            }
            let allowed = read(&storage.join("lease-authorization.json"));
            let record = read(&storage.join("lease-supervisor.json"));
            let (revision, deadline) = (allowed["revision"].as_u64(), allowed["deadline"].as_f64());
            let (Some(revision), Some(deadline)) = (revision, deadline) else {
                process.stopping = true;
                continue;
            };
            if revision > process.revision && now < process.deadline {
                (process.revision, process.deadline) = (revision, deadline);
            } else if revision == process.revision {
                process.deadline = process.deadline.min(deadline);
            }
            process.stopping = allowed["fenced"] != false
                || allowed["leaseId"] != record["leaseId"]
                || allowed["bootSessionID"] != *session
                || now >= process.deadline;
            if !process.stopping {
                enforced(storage, process);
            }
        }
    }

    /// One poll, and the end of every stop that it or an earlier one decided on.
    pub fn enforce(&self) {
        self.poll();
        let mut state = self.state();
        let stopping: Vec<PathBuf> = state
            .processes
            .iter()
            .filter(|(_, process)| process.held && process.stopping)
            .map(|(storage, _)| storage.clone())
            .collect();
        for storage in stopping {
            stop(&mut state, &storage, Some(true));
        }
    }

    /// Runs `then` once, right after the answer to the next call that contains `fragment`
    /// is known and before the host gets it. `supervise` and `lease-status` are calls too.
    pub fn during(&self, fragment: &str, then: impl FnOnce() + Send + 'static) {
        self.state().hook = Some((fragment.into(), Box::new(then)));
    }

    fn meanwhile(&self, call: &str) {
        let mut state = self.state();
        let due = state
            .hook
            .as_ref()
            .is_some_and(|(fragment, _)| call.contains(&**fragment));
        let hook = if due { state.hook.take() } else { None };
        drop(state);
        if let Some((_, then)) = hook {
            then();
        }
    }

    /// The supervisor is killed. `child_alive` says whether the device outlives it.
    pub fn kill_supervisor(&self, machine_id: Uuid, child_alive: bool) {
        let storage = self.storage(machine_id);
        stop(&mut self.state(), &storage, None);
        self.state().processes.get_mut(&storage).unwrap().alive = child_alive;
    }

    pub fn child_exits(&self, machine_id: Uuid) {
        let storage = self.storage(machine_id);
        self.state().processes.get_mut(&storage).unwrap().alive = false;
    }

    pub fn calls(&self, fragment: &str) -> usize {
        let state = self.state();
        let matching = state
            .calls
            .iter()
            .filter(|call| call.join(" ").contains(fragment));
        matching.count()
    }

    pub fn boots(&self) -> i32 {
        (self.state().next_pid - 100_000) / 2
    }

    pub fn set_simulator_state(&self, machine_id: Uuid, to: &str) {
        let set = self.storage(machine_id).join("device-set");
        for device in self.state().simulators.entry(set).or_default() {
            device["state"] = json!(to);
        }
    }
}

/// What the supervisor states about the terms it accepted.
fn enforced(storage: &Path, process: &Process) {
    write(
        &storage.join("lease-enforced.json"),
        &json!({
            "version": 1, "machineId": process.request["machineId"],
            "leaseId": process.request["leaseId"], "bootId": process.request["bootId"],
            "revision": process.revision, "deadline": process.deadline,
        }),
    );
}

/// Ends a supervisor; a receipt states whether its process group was proven absent.
fn stop(state: &mut State, storage: &Path, receipt: Option<bool>) {
    let process = state.processes.get_mut(storage).unwrap();
    process.held = false;
    let Some(proven) = receipt else { return };
    process.alive = false;
    let mut record = read(&storage.join("lease-supervisor.json"));
    record["groupAbsent"] = json!(proven);
    if !process.request["simulator"].is_null() {
        record["treeAbsent"] = json!(true);
        record["deviceState"] = json!("Shutdown");
        for device in state
            .simulators
            .entry(storage.join("device-set"))
            .or_default()
        {
            device["state"] = json!("Shutdown");
        }
        state.tree = TreeState::Absent;
    }
    write(&storage.join("lease-fenced.json"), &json!({ "version": 1 }));
    write(&storage.join("lease-stopped.json"), &record);
}

pub fn read(path: &Path) -> Value {
    fs::read(path).map_or(Value::Null, |data| serde_json::from_slice(&data).unwrap())
}

pub fn write(path: &Path, value: &Value) {
    fs::write(path, value.to_string()).unwrap();
}

/// Changes one field of a record on disk.
pub fn patch(path: &Path, key: &str, value: Value) {
    let mut record = read(path);
    record[key] = value;
    write(path, &record);
}

struct FakeCanary(usize);

impl Canary for FakeCanary {
    fn port(&self) -> u16 {
        40_000
    }
    fn connections(&self) -> usize {
        self.0
    }
}

impl Host for World {
    fn platform(&self) -> Platform {
        self.state().platform
    }

    fn supervise(
        &self,
        storage: &Path,
        request: &Value,
    ) -> std::result::Result<Supervised, LaunchFailure> {
        self.meanwhile("supervise");
        let mut state = self.state();
        let refused = Err(LaunchFailure {
            exit: Some(SUPERVISOR_REFUSED),
        });
        match state.launching {
            Launching::Works => {}
            Launching::Refuses => return refused,
            Launching::Vanishes => return Err(LaunchFailure { exit: None }),
        }
        // What the real supervisor checks before it spawns.
        let allowed = read(&storage.join("lease-authorization.json"));
        assert_eq!(allowed["bootId"], request["bootId"]);
        assert_eq!(allowed["leaseId"], request["leaseId"]);
        let deadline = allowed["deadline"].as_f64().unwrap();
        if allowed["fenced"] != false || state.continuous >= deadline {
            return refused;
        }
        let (supervisor, child) = (state.next_pid, state.next_pid + 1);
        state.next_pid += 2;
        let record = json!({
            "version": 1, "machineId": request["machineId"], "bootId": request["bootId"],
            "leaseId": request["leaseId"], "supervisorPid": supervisor, "childPid": child,
        });
        write(&storage.join("lease-supervisor.json"), &record);
        let args: Vec<&str> = request["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        if args[0] == "-avd" {
            let serial = format!("emulator-{}", args[3]);
            state.adb.insert(serial, ("device".into(), args[1].into()));
        }
        let process = Process {
            request: request.clone(),
            held: true,
            alive: true,
            supervisor,
            child,
            revision: allowed["revision"].as_u64().unwrap(),
            deadline,
            stopping: false,
        };
        enforced(storage, &process);
        state.processes.insert(storage.into(), process);
        Ok(Supervised {
            pid: child,
            supervisor_pid: supervisor,
        })
    }

    fn clock(&self) -> Result<ClockSample> {
        let state = self.state();
        if state.clock_fails {
            return Err(MobileError::new(Code::ObservationUnavailable, "clock"));
        }
        Ok(ClockSample {
            boot_session_id: state.session.clone(),
            continuous: state.continuous,
        })
    }

    fn supervisor(&self, storage: &Path) -> Result<SupervisorStatus> {
        let clock = self.clock()?;
        let state = match self.state().processes.get(storage) {
            Some(process) if process.held => SupervisorState::Held,
            Some(_) => SupervisorState::Free,
            None => SupervisorState::Absent,
        };
        self.meanwhile("lease-status");
        Ok(SupervisorStatus { clock, state })
    }

    fn simulator_tree(
        &self,
        storage: &Path,
        set: &Path,
        udid: &str,
        probe: TreeProbe,
    ) -> Result<SimulatorTree> {
        let mut state = self.state();
        if Uuid::try_parse(udid).is_ok_and(|udid| udid.is_nil()) {
            return Ok(SimulatorTree {
                tree: TreeState::Absent,
                observed: false,
                recovering: false,
            });
        }
        assert_eq!(set, storage.join("device-set"));
        state.recoveries.push(probe);
        Ok(SimulatorTree {
            tree: state.tree,
            observed: state.tree_observed,
            recovering: probe == TreeProbe::Recover && state.tree_pending,
        })
    }

    fn command_lines(&self) -> Result<Vec<String>> {
        let state = self.state();
        let mut lines = vec!["/sbin/launchd".to_owned()];
        lines.extend(state.extra_lines.clone());
        for (storage, process) in &state.processes {
            if process.held {
                lines.push(format!("helper lease-supervise {}", storage.display()));
            }
            if process.alive {
                lines.push(process.request["args"].to_string().replace("\",\"", " "));
            }
        }
        Ok(lines)
    }

    fn process_absent(&self, pid: i32) -> bool {
        let state = self.state();
        !state
            .processes
            .values()
            .any(|process| process.child == pid && process.alive)
    }

    fn group_absent(&self, pgid: i32) -> bool {
        self.process_absent(pgid)
    }

    fn port_pair_available(&self, console: u16) -> bool {
        let state = self.state();
        !state.busy_ports.contains(&console) && !state.busy_ports.contains(&(console + 1))
    }

    fn canary(&self) -> Result<Box<dyn Canary>> {
        Ok(Box::new(FakeCanary(self.state().canary_hits)))
    }
}

fn answer(text: impl Into<String>) -> std::result::Result<CommandOutput, RunFailure> {
    Ok(CommandOutput {
        status: Some(0),
        stdout: format!("{}\n", text.into()).into_bytes(),
    })
}

fn failure() -> std::result::Result<CommandOutput, RunFailure> {
    Ok(CommandOutput {
        status: Some(1),
        stdout: Vec::new(),
    })
}

impl CommandRunner for World {
    fn run(&self, command: &Command) -> std::result::Result<CommandOutput, RunFailure> {
        let mut state = self.state();
        state.calls.push(command.argv.clone());
        state.environments.push(command.env.clone());
        let argv: Vec<&str> = command.argv.iter().map(String::as_str).collect();
        let name = Path::new(argv[0]).file_name().unwrap().to_str().unwrap();
        let answer = match name {
            "avdmanager" => self.avdmanager(&state, &argv, command),
            "adb" => adb(&state, &argv[1..]),
            "xcrun" => simctl(&mut state, &argv[1..]),
            "vm_stat" => answer(state.vm_stat.clone()),
            "sysctl" => {
                assert_eq!(&argv[1..], ["-n", "kern.memorystatus_vm_pressure_level"]);
                answer(state.memory_pressure)
            }
            "idb" => {
                let set = Path::new(argv[2]).with_file_name("device-set");
                let device = state.simulators[&set][0].clone();
                let udid = state
                    .companion_udid
                    .clone()
                    .map_or(device["udid"].clone(), Value::from);
                answer(json!({ "udid": udid, "state": device["state"] }).to_string())
            }
            other => panic!("unexpected tool {other}"),
        };
        drop(state);
        self.meanwhile(&argv.join(" "));
        answer
    }
}

impl World {
    fn avdmanager(
        &self,
        state: &State,
        argv: &[&str],
        command: &Command,
    ) -> std::result::Result<CommandOutput, RunFailure> {
        assert_eq!(command.input, b"no\n");
        let [_, "create", "avd", "--name", name, "--package", _, "--device", _, "--path", path] =
            *argv
        else {
            panic!("unexpected arguments {argv:?}");
        };
        match state.avdmanager {
            Tool::Missing => return Err(RunFailure::NotStarted),
            Tool::Fails => return failure(),
            Tool::Works | Tool::Uncertain => {}
        }
        fs::create_dir(path).unwrap();
        fs::write(Path::new(path).join("config.ini"), "hw.cpu.arch=arm64").unwrap();
        let avds = Path::new(&command.env["ANDROID_AVD_HOME"]);
        fs::write(
            avds.join(format!("{name}.ini")),
            format!("avd.ini.encoding=UTF-8\npath={path}\n"),
        )
        .unwrap();
        if state.avdmanager == Tool::Uncertain {
            return Err(RunFailure::OutcomeUnknown);
        }
        answer("")
    }
}

fn adb(state: &State, args: &[&str]) -> std::result::Result<CommandOutput, RunFailure> {
    if state.adb_fails {
        return Err(RunFailure::OutcomeUnknown);
    }
    match args {
        ["start-server"] => return answer(""),
        ["devices"] => {
            let mut text = "List of devices attached\n".to_owned();
            for (serial, (status, _)) in &state.adb {
                text += &format!("{serial}\t{status}\n");
            }
            return answer(text);
        }
        _ => {}
    }
    let ["-s", serial, rest @ ..] = args else {
        panic!("adb without a serial: {args:?}");
    };
    match rest {
        ["emu", "avd", "name"] => answer(format!("{}\r\nOK", state.adb[*serial].1)),
        ["shell", "getprop", "sys.boot_completed"] => answer(&*state.booted),
        ["shell", "getprop", "ro.debuggable"] => answer(&*state.debuggable),
        ["shell", "pm", "path", "android"] => answer(&*state.packages),
        ["reverse", "--list"] => answer(&*state.mappings[0]),
        ["forward", "--list"] => answer(&*state.mappings[1]),
        ["shell", script] => {
            let Some(reply) = &state.probe else {
                return answer("canaveral-isolation-unavailable");
            };
            let ports = script.split("for p in ").nth(1).unwrap();
            let ports = ports.split(';').next().unwrap();
            let mut text = String::new();
            for port in ports.split(' ') {
                text += &format!("canaveral-isolation {port} {reply}\n");
            }
            answer(text + "canaveral-isolation-done")
        }
        other => panic!("unexpected adb {other:?}"),
    }
}

fn simctl(state: &mut State, args: &[&str]) -> std::result::Result<CommandOutput, RunFailure> {
    if state.simctl_fails {
        return Err(RunFailure::OutcomeUnknown);
    }
    let (set, rest) = match args {
        ["simctl", "--set", set, rest @ ..] => (PathBuf::from(set), rest),
        ["simctl", "list", "runtimes", "--json"] => {
            return answer(
                json!({ "runtimes": [
                    { "identifier": RUNTIME, "isAvailable": true,
                      "supportedDeviceTypes": [{ "identifier": PHONE }, { "identifier": PAD }] },
                    { "identifier": "com.apple.CoreSimulator.SimRuntime.iOS-26-0", "isAvailable": false },
                ]})
                .to_string(),
            )
        }
        ["simctl", "list", "devicetypes", "--json"] => {
            return answer(json!({ "devicetypes": [
                { "identifier": PHONE }, { "identifier": PAD },
                { "identifier": "com.apple.CoreSimulator.SimDeviceType.iPad-Pro" },
            ] }).to_string())
        }
        other => panic!("a simctl call without the lease's device set: {other:?}"),
    };
    let devices = state.simulators.entry(set.clone()).or_default();
    match rest {
        ["list", "devices", "--json"] => {
            let mut runtimes = BTreeMap::from([("empty".to_owned(), Vec::new())]);
            for device in devices {
                let runtime = device["runtime"].as_str().unwrap().to_owned();
                runtimes.entry(runtime).or_default().push(device.clone());
            }
            answer(json!({ "devices": runtimes }).to_string())
        }
        ["create", name, kind, runtime] => {
            match state.create {
                Tool::Missing => return Err(RunFailure::NotStarted),
                Tool::Fails => return failure(),
                _ => {}
            }
            let udid = Uuid::new_v4().to_string().to_uppercase();
            devices.push(json!({
                "udid": udid, "name": name, "state": "Shutdown", "isAvailable": true,
                "deviceTypeIdentifier": kind, "runtime": runtime,
                "dataPath": set.join(&udid).join("data"),
            }));
            if state.create == Tool::Uncertain {
                return Err(RunFailure::OutcomeUnknown);
            }
            answer(udid)
        }
        ["delete", udid] => {
            // `simctl` takes `all` and `unavailable` here as well.
            assert!(Uuid::try_parse(udid).is_ok(), "simctl delete {udid}");
            devices.retain(|device| device["udid"] != **udid);
            match state.delete {
                Tool::Uncertain => Err(RunFailure::OutcomeUnknown),
                _ => answer(""),
            }
        }
        ["bootstatus", _] | ["listapps", _] | ["spawn", _, "launchctl", "print", "system"] => {
            answer("ok")
        }
        // In particular `boot`, `shutdown` and `bootstatus -b`: only the supervisor may.
        other => panic!("unexpected simctl {other:?}"),
    }
}

pub const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
pub const PHONE: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17e";
pub const PAD: &str = "com.apple.CoreSimulator.SimDeviceType.iPad-mini";

pub fn memory_pages(free: u64, speculative: u64, file_backed: u64) -> String {
    format!(
        "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
         Pages free: {free}.\nPages speculative: {speculative}.\nFile-backed pages: {file_backed}.\n"
    )
}

pub const RESOURCES: Resources = Resources {
    cpu: 2,
    memory_mib: 4096,
    disk_gib: 12,
};

pub fn grant(lease: Uuid, revision: u64, remaining_seconds: f64) -> Grant {
    Grant {
        lease,
        revision,
        remaining_seconds,
        fenced: false,
    }
}
