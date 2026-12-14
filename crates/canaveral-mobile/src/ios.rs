//! iOS simulator leases: one simulator per device, in a private CoreSimulator device set.
//!
//! Isolation class: `shared-host`. A simulator app is an ordinary process of the Mac
//! account that runs this host, with that account's network and files. Nothing here
//! separates it from the host or from other simulators. That is why a lease needs the
//! operator's explicit opt-in per image, and why it is for trusted code only.
use crate::android::{removed, text_output};
use crate::assignment::{offered, Desired, Device, Ended, Offer, Phase, Report};
use crate::error::refuse;
use crate::host::{
    Command, CommandRunner, Host, Platform, SupervisorState, SupervisorStatus, TreeProbe, TreeState,
};
use crate::lease::{self, Grant, GrantSource, Launch, SupervisorRecord};
use crate::removal::Removal;
use crate::store::{exists, private_dir, read, remove_file, save, Binding, Layout, Stored};
use crate::{Arch, Assignment, Code, IosDevice, MobileError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// The only isolation class a simulator lease runs in. Every surface has to show it.
pub const IOS_LEASE_ISOLATION: &str = "shared-host";

/// macOS limits a Unix socket path to 104 bytes, terminator included.
const COMPANION_SOCKET_BYTES: usize = 100;
/// Without the supervisor's own receipt a stop counts only after the device stayed shut
/// down, with no process of its tree, for this long and over this many looks.
const SETTLE_SECONDS: f64 = 5.0;
const SETTLE_SAMPLES: u64 = 3;
const COMMAND: Duration = Duration::from_secs(60);
const BOOT_STATUS: Duration = Duration::from_secs(20);

const CREATE_STARTED: &str = "create-started.json";
const CREATED: &str = "simulator.json";
const READY: &str = "lease-ready.json";
const OBSERVATION: &str = "lease-stop-observation.json";
const TREE_SEEN: &str = "lease-tree-observed.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IosImage {
    pub device: IosDevice,
    pub arch: Arch,
    /// The operator accepts that leases of this image share the host's account, files and
    /// network. Without it the image is never leased.
    pub shared_host: bool,
}

#[derive(Clone, Debug)]
pub struct IosConfig {
    /// Device storage. Keep it short: each device's control socket lives in it.
    pub storage: PathBuf,
    /// Removal journals. They outlive the storage they describe.
    pub journals: PathBuf,
    /// Absolute, because the supervisor runs it with a cleared environment.
    pub xcrun: PathBuf,
    pub idb: PathBuf,
    pub idb_companion: PathBuf,
    /// The base environment for the tools and the control companion. Keep it minimal.
    pub environment: BTreeMap<String, String>,
    pub images: Vec<IosImage>,
}

/// How to address one leased simulator. Every `simctl` call must name the device set and
/// every `idb` call the companion; the account's default set is never used for a lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimulatorTarget {
    pub udid: String,
    pub device_set: PathBuf,
    pub companion: PathBuf,
}

pub struct IosDriver {
    config: IosConfig,
    layout: Layout,
    commands: Arc<dyn CommandRunner>,
    host: Arc<dyn Host>,
}

type Machine = Assignment<IosDevice>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Creation {
    /// CoreSimulator's own spelling. `simctl` and `idb` compare it case-sensitively.
    #[serde(default)]
    udid: Option<String>,
    name: String,
    fingerprint: String,
    device_set: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadyReceipt {
    boot_id: Uuid,
    isolation: String,
    network_isolation: String,
}

/// The native supervisor reads this file when a recovery finishes.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Observation {
    version: u8,
    boot_id: Uuid,
    #[serde(rename = "bootSessionID")]
    boot_session_id: String,
    since: f64,
    samples: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Simulator {
    #[serde(skip)]
    runtime: String,
    udid: String,
    name: String,
    state: String,
    #[serde(default)]
    is_available: bool,
    #[serde(default)]
    device_type_identifier: String,
    #[serde(default)]
    data_path: Option<PathBuf>,
}

/// How far a stop is established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// The supervisor is alive and owns the deadline.
    Held,
    /// Positive evidence that the simulator is shut down and stays shut down.
    Proven,
    /// The supervisor ended with a receipt, but the stop is not confirmed.
    Ended,
    /// The supervisor is gone without a receipt and the evidence is incomplete.
    Lost,
}

fn same_udid(one: &str, two: &str) -> bool {
    matches!((Uuid::try_parse(one), Uuid::try_parse(two)), (Ok(one), Ok(two)) if one == two)
}

fn simulators(listing: &str) -> Result<Vec<Simulator>> {
    let malformed = || MobileError::new(Code::CommandUnknown, "Malformed simulator inventory.");
    let value: Value = serde_json::from_str(listing).map_err(|_| malformed())?;
    let mut found = Vec::new();
    for (runtime, entries) in value["devices"].as_object().ok_or_else(malformed)? {
        for entry in entries.as_array().ok_or_else(malformed)? {
            let simulator: Simulator =
                serde_json::from_value(entry.clone()).map_err(|_| malformed())?;
            found.push(Simulator {
                runtime: runtime.clone(),
                ..simulator
            });
        }
    }
    Ok(found)
}

impl IosDriver {
    pub fn new(
        config: IosConfig,
        commands: Arc<dyn CommandRunner>,
        host: Arc<dyn Host>,
    ) -> Result<Self> {
        for tool in [&config.xcrun, &config.idb, &config.idb_companion] {
            if !tool.is_absolute() {
                return refuse(Code::InvalidSpec, "Simulator tool paths must be absolute.");
            }
        }
        for image in &config.images {
            image.device.validate(image.arch)?;
        }
        let layout = Layout::new(config.storage.clone(), config.journals.clone())?;
        // `idb` reads an address with a colon as host and port.
        let socket = layout.device(Uuid::nil()).join("idb.sock");
        let socket = socket.to_string_lossy();
        if socket.len() > COMPANION_SOCKET_BYTES || socket.contains(':') {
            return refuse(
                Code::InvalidSpec,
                "The simulator storage path cannot hold a control socket; use a shorter one without a colon.",
            );
        }
        Ok(Self {
            config,
            layout,
            commands,
            host,
        })
    }

    fn environment(&self) -> BTreeMap<String, String> {
        let mut env = self.config.environment.clone();
        // These would point idb at another companion.
        env.retain(|key, _| !key.starts_with("IDB_"));
        for key in ["LC_ALL", "LANG"] {
            env.insert(key.into(), "C".into());
        }
        env
    }

    fn run(&self, argv: Vec<String>, timeout: Duration) -> Result<String> {
        let command = Command {
            argv,
            env: self.environment(),
            input: Vec::new(),
            timeout,
        };
        text_output(self.commands.run(&command))
    }

    /// `set` is absent only for the host-wide runtime and device type listings.
    fn simctl(&self, set: Option<&Path>, args: &[&str], timeout: Duration) -> Result<String> {
        let mut argv = self.simctl_tool();
        if let Some(set) = set {
            argv.extend(["--set".into(), set.to_string_lossy().into_owned()]);
        }
        argv.extend(args.iter().map(|arg| arg.to_string()));
        self.run(argv, timeout)
    }

    fn simctl_tool(&self) -> Vec<String> {
        vec![
            self.config.xcrun.to_string_lossy().into_owned(),
            "simctl".into(),
        ]
    }

    fn inventory(&self, set: &Path) -> Result<Vec<Simulator>> {
        simulators(&self.simctl(Some(set), &["list", "devices", "--json"], COMMAND)?)
    }

    fn set(storage: &Path) -> PathBuf {
        storage.join("device-set")
    }

    fn companion(storage: &Path) -> PathBuf {
        storage.join("idb.sock")
    }

    /// Which opted-in images this host can run now.
    pub fn offers(&self) -> Result<Vec<Offer<IosDevice>>> {
        if self.host.platform() != Platform::MacOs {
            return refuse(Code::ToolUnavailable, "iOS simulators need a Mac host.");
        }
        for tool in [&self.config.idb, &self.config.idb_companion] {
            if !tool.is_file() {
                return refuse(
                    Code::ToolUnavailable,
                    "idb and idb_companion are not installed.",
                );
            }
        }
        // A supervisor that cannot list a simulator's processes could never prove a stop.
        let nobody = self.layout.device(Uuid::nil());
        let tree = self.host.simulator_tree(
            &nobody,
            &Self::set(&nobody),
            &Uuid::nil().to_string(),
            TreeProbe::Observe,
        );
        if tree.map(|found| found.tree) != Ok(TreeState::Absent) {
            return refuse(
                Code::ToolUnavailable,
                "The native supervisor cannot list a simulator's processes.",
            );
        }
        let listed = |what: &str| -> Result<Vec<Value>> {
            let value: Value =
                serde_json::from_str(&self.simctl(None, &["list", what, "--json"], COMMAND)?)
                    .unwrap_or_default();
            value[what].as_array().cloned().ok_or_else(|| {
                MobileError::new(
                    Code::CommandUnknown,
                    "Malformed simulator runtime inventory.",
                )
            })
        };
        let (runtimes, types) = (listed("runtimes")?, listed("devicetypes")?);
        let opted_in = self.config.images.iter().filter(|image| image.shared_host);
        Ok(opted_in
            .map(|image| Offer {
                device: image.device.clone(),
                arch: image.arch,
                missing: if !runtimes.iter().any(|runtime| {
                    runtime["identifier"] == *image.device.runtime && runtime["isAvailable"] == true
                }) {
                    Some("The iOS runtime is not installed or not available.")
                } else if !types
                    .iter()
                    .any(|kind| kind["identifier"] == *image.device.device_type)
                {
                    Some("The device type is not installed.")
                } else {
                    None
                },
            })
            .collect())
    }

    /// The operator's opt-in, judged again here and not only by the host that calls.
    fn require_offered(&self, machine: &Machine) -> Result<()> {
        if self.host.platform() != Platform::MacOs {
            return refuse(Code::NotOffered, "iOS simulators need a Mac host.");
        }
        let opted_in = self.config.images.iter().filter(|image| image.shared_host);
        offered(opted_in.map(|image| (&image.device, image.arch)), machine)
    }

    fn binding(&self, machine: &Machine) -> Binding {
        machine.binding(serde_json::json!({
            "storage": self.config.storage, "xcrun": self.config.xcrun,
        }))
    }

    fn removal<'a>(&'a self, binding: &'a Binding) -> Removal<'a> {
        Removal {
            layout: &self.layout,
            binding,
            registration: None,
        }
    }

    /// Brings the simulator one step closer to what is desired and reports where it is.
    /// The caller repeats it; every step starts again from the records.
    pub fn reconcile(
        &self,
        machine: &Machine,
        desired: Desired,
        grant: GrantSource,
    ) -> Result<Report> {
        machine.validate()?;
        let _lock = self.layout.lock(machine.machine_id)?;
        let binding = self.binding(machine);
        if self.removal(&binding).begun()? {
            return removed(desired);
        }
        let storage = match (self.layout.find(&binding)?, desired) {
            (Stored::Present(storage), _) => storage,
            (Stored::Never, Desired::Stopped) => {
                return Ok(Report::fenced(
                    Phase::Stopped,
                    "The simulator was never started.",
                ))
            }
            (Stored::Missing, _) => {
                return Ok(Report::fenced(
                    Phase::Unknown,
                    "The simulator's storage is gone without a removal; inspect the host.",
                ))
            }
            (Stored::Never, Desired::Running) => {
                self.require_offered(machine)?;
                lease::require_current(&grant(), machine.lease)?;
                self.layout.open(&binding)?
            }
        };
        let stopping = desired == Desired::Stopped;
        let Some(launch) = lease::launch(&storage)? else {
            if exists(&storage.join(lease::SUPERVISOR))? {
                return Ok(Report::new(
                    Phase::Unknown,
                    "A supervisor record exists without a launch; inspect the host.",
                ));
            }
            if stopping {
                return Ok(Report::fenced(
                    Phase::Stopped,
                    "The simulator was never started.",
                ));
            }
            return self.launch(machine, &binding, &storage, grant);
        };
        if stopping {
            // First, so that access ends even when nothing else here can be answered.
            lease::fence(&storage)?;
        }
        let ended = if stopping {
            Phase::Stopping
        } else {
            Phase::Failed
        };
        match self.stop_state(machine, &storage)? {
            Stop::Proven if stopping => Ok(Report::fenced(
                Phase::Stopped,
                "The simulator is proven stopped.",
            )),
            Stop::Proven => Ok(Report::fenced(
                Phase::Failed,
                "The simulator stopped; a lease is never relaunched.",
            )),
            Stop::Ended => Ok(Report::fenced(
                ended,
                "The supervisor ended and its stop is not confirmed yet; removal waits.",
            )),
            Stop::Lost => {
                lease::fence(&storage)?;
                Ok(Report::fenced(
                    ended,
                    "The lease supervisor is gone without a stop receipt. Access is fenced; removal waits until the simulator's processes are proven absent.",
                ))
            }
            Stop::Held if stopping => Ok(Report::fenced(
                Phase::Stopping,
                "Access is fenced; the supervisor's stop proof is pending.",
            )),
            Stop::Held => {
                lease::refresh(&*self.host, &storage, grant, false)?;
                self.readiness(machine, &binding, &storage, &launch)
            }
        }
    }

    // Provisioning and launch

    fn launch(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Path,
        grant: GrantSource,
    ) -> Result<Report> {
        self.require_offered(machine)?;
        lease::require_current(&grant(), machine.lease)?;
        let Some(udid) = self.provision(machine, binding, storage)? else {
            return Ok(Report::new(
                Phase::Failed,
                "Creating the simulator did not complete and is never repeated; remove the device.",
            ));
        };
        let (set, companion) = (Self::set(storage), Self::companion(storage));
        let argv = vec![
            self.config.idb_companion.to_string_lossy().into_owned(),
            "--udid".into(),
            udid.clone(),
            "--device-set-path".into(),
            set.to_string_lossy().into_owned(),
            "--grpc-domain-sock".into(),
            companion.to_string_lossy().into_owned(),
            "--only".into(),
            "simulator".into(),
            "--log-level".into(),
            "info".into(),
        ];
        lease::start(
            &*self.host,
            storage,
            Launch {
                version: 3,
                boot_id: Uuid::new_v4(),
                machine_id: machine.machine_id,
                lease_id: machine.lease,
                fingerprint: binding.fingerprint.clone(),
                argv,
                pid: None,
                supervisor_pid: None,
                refused: false,
                stop_proven: false,
            },
            &self.environment(),
            Some(serde_json::json!({
                "tool": self.simctl_tool(), "deviceSet": set, "udid": udid,
            })),
            grant,
        )?;
        Ok(Report::new(
            Phase::Starting,
            "The simulator is booting under its native supervisor.",
        ))
    }

    /// Creates the private device set and its one simulator, once. `None` when an earlier
    /// creation never confirmed its outcome; removal takes away whatever it left.
    fn provision(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Path,
    ) -> Result<Option<String>> {
        let set = Self::set(storage);
        if !exists(&storage.join(CREATED))? {
            let intent = storage.join(CREATE_STARTED);
            if exists(&intent)? || exists(&set)? {
                return Ok(None);
            }
            let mut creation = Creation {
                udid: None,
                name: machine.device_name(),
                fingerprint: binding.fingerprint.clone(),
                device_set: set.clone(),
            };
            save(&intent, &creation)?;
            private_dir(&set)?;
            let args = [
                "create",
                &creation.name,
                &machine.device.device_type,
                &machine.device.runtime,
            ];
            match self.simctl(Some(&set), &args, COMMAND) {
                Ok(udid) if Uuid::try_parse(&udid).is_ok() && udid.len() == 36 => {
                    creation.udid = Some(udid)
                }
                // It never ran, so the attempt is withdrawn. The new set is still empty.
                Err(error) if error.code == Code::ToolUnavailable => {
                    let _ = std::fs::remove_dir(&set);
                    remove_file(&intent)?;
                    return Err(error);
                }
                _ => return Ok(None),
            }
            save(&storage.join(CREATED), &creation)?;
        }
        let device = self.simulator(machine, binding, storage)?;
        // Only the supervisor ever boots a leased simulator.
        if device.state != "Shutdown" {
            return refuse(
                Code::Ownership,
                "A new simulator must be shut down before its supervised boot.",
            );
        }
        Ok(Some(device.udid))
    }

    /// The single simulator of the lease's own device set, matching its creation receipt
    /// and the assignment. Anything else in the set is an ownership error.
    fn simulator(&self, machine: &Machine, binding: &Binding, storage: &Path) -> Result<Simulator> {
        let foreign = || {
            refuse(
                Code::Ownership,
                "The device set does not hold exactly its own simulator.",
            )
        };
        let set = Self::set(storage);
        let Some(Creation {
            udid: Some(udid),
            fingerprint,
            device_set,
            ..
        }) = read::<Creation>(&storage.join(CREATED))?
        else {
            return foreign();
        };
        if fingerprint != binding.fingerprint || device_set != set {
            return foreign();
        }
        let mut found = self.inventory(&set)?;
        let Some(device) = found.pop().filter(|_| found.is_empty()) else {
            return foreign();
        };
        let outside = |path: &PathBuf| !path.starts_with(&set) || *path == set;
        if !same_udid(&device.udid, &udid)
            || device.name != machine.device_name()
            || device.runtime != machine.device.runtime
            || device.device_type_identifier != machine.device.device_type
            || !device.is_available
            || device.data_path.as_ref().is_some_and(outside)
        {
            return foreign();
        }
        Ok(Simulator { udid, ..device })
    }

    // Stop proof

    fn stop_state(&self, machine: &Machine, storage: &Path) -> Result<Stop> {
        let record: Option<SupervisorRecord> = read(&storage.join(lease::SUPERVISOR))?;
        let Some(launch) = lease::launch(storage)? else {
            // Only a supervisor boots a leased simulator and none was ever asked to. If a
            // device set exists, CoreSimulator still has to report everything in it shut down.
            if record.is_some() {
                return Ok(Stop::Lost);
            }
            let set = Self::set(storage);
            let quiet = !exists(&set)?
                || self
                    .inventory(&set)
                    .is_ok_and(|found| found.iter().all(|device| device.state == "Shutdown"));
            return Ok(if quiet { Stop::Proven } else { Stop::Lost });
        };
        if launch.machine_id != machine.machine_id || launch.lease_id != machine.lease {
            return refuse(Code::Ownership, "The launch belongs to another lease.");
        }
        if launch.stop_proven {
            return Ok(Stop::Proven);
        }
        let status = self.host.supervisor(storage)?;
        if status.state == SupervisorState::Held {
            return Ok(Stop::Held);
        }
        let owned = |record: &SupervisorRecord| {
            record.machine_id == launch.machine_id
                && record.lease_id == launch.lease_id
                && record.boot_id == launch.boot_id
        };
        let receipt =
            read::<SupervisorRecord>(&storage.join(lease::STOPPED))?.filter(|found| owned(found));
        if let Some(record) = &record {
            if !owned(record)
                || record.child_pid <= 1
                || launch
                    .supervisor_pid
                    .is_some_and(|pid| pid != record.supervisor_pid)
                || receipt.as_ref().is_some_and(|receipt| {
                    receipt.child_pid != record.child_pid
                        || receipt.supervisor_pid != record.supervisor_pid
                })
            {
                return refuse(
                    Code::Ownership,
                    "The supervisor record is another launch's.",
                );
            }
        }
        // Recovery takes the supervisor's own lock. Fence first, so that nobody takes the
        // recovery for a supervisor that still enforces the lease.
        if record.is_some() && receipt.is_none() {
            lease::fence(storage)?;
        }
        let proven = self
            .stop_evidence(storage, &launch, record.as_ref(), receipt.as_ref(), &status)
            // An unanswered question is a negative answer.
            .unwrap_or(false);
        if !proven {
            return Ok(if receipt.is_some() {
                Stop::Ended
            } else {
                Stop::Lost
            });
        }
        save(
            &storage.join(lease::LAUNCH),
            &Launch {
                stop_proven: true,
                ..launch
            },
        )?;
        Ok(Stop::Proven)
    }

    /// With the supervisor's receipt: it must itself state the proof, and a fresh look must
    /// agree. Without it: the companion must be gone, the tree must have been seen while it
    /// ran unless no boot was ever issued, and everything must stay quiet for a while.
    fn stop_evidence(
        &self,
        storage: &Path,
        launch: &Launch,
        record: Option<&SupervisorRecord>,
        receipt: Option<&SupervisorRecord>,
        status: &SupervisorStatus,
    ) -> Result<bool> {
        let set = Self::set(storage);
        let udid = launch.argv.get(2).cloned().unwrap_or_default();
        let observation = storage.join(OBSERVATION);
        let tree = |probe| self.host.simulator_tree(storage, &set, &udid, probe);
        // Every negative look starts the settling period again.
        let restart = || remove_file(&observation).map(|()| false);
        let attested = receipt.is_some_and(|receipt| {
            receipt.group_absent
                && receipt.tree_absent
                && matches!(receipt.device_state.as_deref(), Some("Shutdown" | "absent"))
        });
        let look = || -> Result<bool> {
            // The helper has to see an orphaned tree before it disappears, to tell a lost
            // running supervisor from an interrupted teardown.
            let recovering = match (record, receipt) {
                (Some(_), None) => Some(tree(TreeProbe::Recover)?),
                _ => None,
            };
            if !attested {
                let gone = match record {
                    Some(record) => {
                        self.host.process_absent(record.child_pid)
                            && self.host.group_absent(record.child_pid)
                    }
                    None => {
                        let supervisor = format!("lease-supervise {}", storage.display());
                        let companion = Self::companion(storage).to_string_lossy().into_owned();
                        !self
                            .host
                            .command_lines()?
                            .iter()
                            .any(|line| line.contains(&supervisor) || line.contains(&companion))
                    }
                };
                if !gone {
                    return restart();
                }
            }
            let tree_now = match recovering {
                Some(found) => found,
                None => tree(TreeProbe::Observe)?,
            };
            let quiet = tree_now.tree == TreeState::Absent && self.is_shut_down(&set, &udid)?;
            if attested {
                return Ok(quiet);
            }
            // Seeing the tree once shows that this simulator is visible in the process table
            // at all. It is kept, so a late boot that was shut down by hand can be proven.
            let seen = storage.join(TREE_SEEN);
            if tree_now.observed && !exists(&seen)? {
                save(
                    &seen,
                    &serde_json::json!({ "version": 1, "bootId": launch.boot_id }),
                )?;
            }
            // The boot is issued only after the supervisor's record exists.
            if !quiet || record.is_some() && !exists(&seen)? {
                return restart();
            }
            if !settled(&observation, launch.boot_id, status)? {
                return Ok(false);
            }
            if !tree_now.recovering {
                return Ok(true);
            }
            let finished = tree(TreeProbe::Finish)?;
            if finished.tree == TreeState::Absent && finished.observed {
                return Ok(true);
            }
            restart()
        };
        look().or_else(|_| restart())
    }

    /// CoreSimulator reports the device `Shutdown`, or no longer lists it.
    fn is_shut_down(&self, set: &Path, udid: &str) -> Result<bool> {
        let found = self.inventory(set)?;
        let mut own = found.iter().filter(|device| same_udid(&device.udid, udid));
        Ok(match (own.next(), own.next()) {
            (None, _) => true,
            (Some(device), None) => device.state == "Shutdown",
            _ => false,
        })
    }

    // Access and readiness

    /// This assignment's own booted simulator, for one command. Ask again before every use:
    /// this is the check that ends access when the lease does.
    pub fn target(&self, machine: &Machine) -> Result<SimulatorTarget> {
        let binding = self.binding(machine);
        let Stored::Present(storage) = self.layout.find(&binding)? else {
            return lease::ended("The simulator does not exist.");
        };
        lease::require_access(&*self.host, &storage, lease::launch(&storage)?.as_ref())?;
        let device = self.simulator(machine, &binding, &storage)?;
        if device.state != "Booted" {
            return refuse(Code::CommandUnknown, "The simulator is not booted.");
        }
        Ok(SimulatorTarget {
            udid: device.udid,
            device_set: Self::set(&storage),
            companion: Self::companion(&storage),
        })
    }

    /// Ready means booted, the only device of its set, and answering through the install
    /// service, the launch service and the lease's own control companion.
    fn readiness(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Path,
        launch: &Launch,
    ) -> Result<Report> {
        let waiting = |detail: &str| Ok(Report::new(Phase::Starting, detail));
        let refused = |detail: &str| {
            lease::fence(storage)?;
            Ok(Report::fenced(Phase::Failed, detail))
        };
        lease::require_access(&*self.host, storage, Some(launch))?;
        let device = match self.simulator(machine, binding, storage) {
            Ok(device) => device,
            // A set that is no longer exactly this lease's is never handed out.
            Err(error) if error.code == Code::Ownership => return refused(
                "The device set no longer holds exactly its own simulator; the lease was fenced.",
            ),
            Err(_) => return waiting("Waiting for the simulator."),
        };
        if device.state != "Booted" {
            return waiting("Waiting for the simulator to boot.");
        }
        let receipt = storage.join(READY);
        let ready = || Ok(Report::new(Phase::Ready, "The simulator is ready."));
        if read::<ReadyReceipt>(&receipt)?.is_some_and(|found| found.boot_id == launch.boot_id) {
            return ready();
        }
        let set = Self::set(storage);
        let udid = &*device.udid;
        let services = || -> Result<bool> {
            // Never `bootstatus -b`: that would boot the device, which only the supervisor may.
            self.simctl(Some(&set), &["bootstatus", udid], BOOT_STATUS)?;
            let listed = self.simctl(Some(&set), &["listapps", udid], COMMAND)?;
            let launchd = ["spawn", udid, "launchctl", "print", "system"];
            Ok(!listed.is_empty() && !self.simctl(Some(&set), &launchd, COMMAND)?.is_empty())
        };
        if !services().unwrap_or(false) {
            return waiting("Waiting for the simulator's install and launch services.");
        }
        let described = self.run(
            vec![
                self.config.idb.to_string_lossy().into_owned(),
                "--companion".into(),
                Self::companion(storage).to_string_lossy().into_owned(),
                "describe".into(),
                "--json".into(),
            ],
            COMMAND,
        );
        let described: Value = described
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        match described["udid"].as_str() {
            None => return waiting("Waiting for the control companion."),
            Some(found) if !same_udid(found, udid) => {
                return refused(
                    "The control companion answered for another device; the lease was fenced.",
                )
            }
            Some(_) if described["state"] != "Booted" => {
                return waiting("Waiting for the control companion to see the simulator.")
            }
            Some(_) => {}
        }
        save(
            &receipt,
            &ReadyReceipt {
                boot_id: launch.boot_id,
                isolation: IOS_LEASE_ISOLATION.into(),
                network_isolation: "none".into(),
            },
        )?;
        ready()
    }

    // Fencing and removal

    /// Applies a changed grant without waiting for the assignment's lock. See
    /// `AndroidDriver::refresh`.
    pub fn refresh(
        &self,
        machine: &Machine,
        desired: Desired,
        grant: GrantSource,
    ) -> Result<Option<Report>> {
        let stopping = desired == Desired::Stopped;
        let Stored::Present(storage) = self.layout.find(&self.binding(machine))? else {
            return Ok(None);
        };
        let Some(launch) = lease::launch(&storage)? else {
            return Ok(None);
        };
        if !exists(&storage.join(lease::SUPERVISOR))? && !launch.refused && !launch.stop_proven {
            return Ok(None);
        }
        if let Ok(_lock) = self.layout.lock(machine.machine_id) {
            if self.stop_state(machine, &storage)? == Stop::Proven {
                return Ok(Some(Report::fenced(
                    Phase::Stopped,
                    "The simulator is proven stopped.",
                )));
            }
        }
        Ok(
            lease::refresh(&*self.host, &storage, grant, stopping)?.then(|| {
                Report::fenced(
                    Phase::Stopping,
                    "Access is fenced; the supervisor's stop proof is pending.",
                )
            }),
        )
    }

    /// Fences the simulator and reports whether it is proven stopped. It needs neither a
    /// grant nor the opt-in, so withdrawing the opt-in never strands a lease.
    pub fn stop(&self, machine: &Machine) -> Result<Report> {
        let refused = || Grant {
            lease: Uuid::nil(),
            revision: 0,
            remaining_seconds: 0.0,
            fenced: true,
        };
        self.reconcile(machine, Desired::Stopped, &refused)
    }

    /// Deletes the simulator through CoreSimulator and then its storage, after its stop is
    /// proven. Repeat it with the same request until it succeeds.
    pub fn remove(&self, machine: &Machine, request: Uuid, ended: Ended) -> Result<()> {
        let _lock = self.layout.lock(machine.machine_id)?;
        let binding = self.binding(machine);
        let removal = self.removal(&binding);
        if removal.resume(request)? {
            return Ok(());
        }
        let storage =
            match self.layout.find(&binding)? {
                Stored::Never => {
                    let path = self.layout.device(machine.machine_id);
                    return removal.remove(request, ended, exists(&path)?);
                }
                Stored::Missing => return refuse(
                    Code::StorageMissing,
                    "The simulator's storage is gone without a removal; its stop cannot be proven.",
                ),
                Stored::Present(storage) => storage,
            };
        lease::fence(&storage)?;
        if self.stop_state(machine, &storage)? != Stop::Proven {
            return refuse(
                Code::StopUnconfirmed,
                "The simulator is not proven stopped; nothing was removed.",
            );
        }
        self.empty_set(machine, &Self::set(&storage))?;
        removal.remove(request, ended, true)
    }

    /// Nothing else creates devices in this set, so one with another name means that the
    /// set is not what this lease made.
    fn empty_set(&self, machine: &Machine, set: &Path) -> Result<()> {
        if !exists(set)? {
            return Ok(());
        }
        let incomplete = |_| {
            MobileError::new(
                Code::RemovalIncomplete,
                "The simulator's deletion is unconfirmed; the removal is resumed later.",
            )
        };
        let found = self.inventory(set).map_err(incomplete)?;
        if found
            .iter()
            .any(|device| device.name != machine.device_name())
        {
            return refuse(
                Code::Ownership,
                "The device set holds a simulator this lease did not create; nothing was removed.",
            );
        }
        if found.iter().any(|device| device.state != "Shutdown") {
            return refuse(Code::StopUnconfirmed, "The simulator is not shut down.");
        }
        for device in &found {
            self.simctl(Some(set), &["delete", &device.udid], COMMAND)
                .map_err(incomplete)?;
        }
        if self.inventory(set).map_err(incomplete)?.is_empty() {
            Ok(())
        } else {
            refuse(
                Code::RemovalIncomplete,
                "The simulator's deletion is unconfirmed; the removal is resumed later.",
            )
        }
    }

    /// Drops the records of a finished removal. Until then a replay is recognized.
    pub fn forget(&self, machine: &Machine) -> Result<()> {
        let _lock = self.layout.lock(machine.machine_id)?;
        let binding = self.binding(machine);
        self.removal(&binding).forget()
    }
}

/// Counts consecutive quiet looks on the host's continuous clock.
fn settled(path: &Path, boot_id: Uuid, status: &SupervisorStatus) -> Result<bool> {
    let now = status.clock.continuous;
    let previous = read::<Observation>(path)?.filter(|previous| {
        previous.boot_id == boot_id
            && previous.boot_session_id == status.clock.boot_session_id
            && now >= previous.since
    });
    let observation = match previous {
        Some(previous) => Observation {
            samples: previous.samples + 1,
            ..previous
        },
        None => Observation {
            version: 1,
            boot_id,
            boot_session_id: status.clock.boot_session_id.clone(),
            since: now,
            samples: 1,
        },
    };
    save(path, &observation)?;
    Ok(now - observation.since >= SETTLE_SECONDS && observation.samples >= SETTLE_SAMPLES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inventory_is_complete_or_an_error() {
        let one = r#"{"devices":{"r":[{"udid":"U","name":"n","state":"Shutdown"}],"s":[]}}"#;
        let found = simulators(one).unwrap();
        assert_eq!((found.len(), &*found[0].runtime), (1, "r"));
        for bad in [
            "",
            "{}",
            r#"{"devices":[]}"#,
            r#"{"devices":{"r":{}}}"#,
            r#"{"devices":{"r":[{"udid":"U","name":"n"}]}}"#,
        ] {
            assert_eq!(simulators(bad).err().unwrap().code, Code::CommandUnknown);
        }
    }

    #[test]
    fn udids_compare_without_case_and_never_by_accident() {
        let udid = "0A1B2C3D-0000-4000-8000-00000000000A";
        assert!(same_udid(udid, &udid.to_lowercase()));
        assert!(!same_udid("", ""));
        assert!(!same_udid(udid, "0A1B2C3D-0000-4000-8000-00000000000B"));
    }
}
