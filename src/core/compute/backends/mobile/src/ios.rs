//! iOS simulator leases: one simulator per device, in a private CoreSimulator device set.
//!
//! Isolation class: `shared-host`. A simulator app is an ordinary process of the Mac
//! account that runs this host, with that account's network and files. Nothing here
//! separates it from the host or from other simulators. That is why a lease needs the
//! operator's explicit opt-in per image, and why it is for trusted code only.
use crate::android::{no_grant, removed, text_output, PENDING, WORKING};
use crate::assignment::{offered, Desired, Device, Ended, Offer, Phase, Report};
use crate::error::refuse;
use crate::host::{
    ClockSample, Command, CommandRunner, Host, Platform, SupervisorState, SupervisorStatus,
    TreeProbe, TreeState,
};
use crate::lease::{self, GrantSource, Launch, Lease, SupervisorRecord};
use crate::removal::Removal;
use crate::store::{
    entries, optional_private_child, private_child, private_dir, read_at, recheck_private,
    remove_empty_child, remove_file_at, root_directory, save_at, Binding, Directory, FileLock,
    Layout, Stored,
};
use crate::{
    Arch, Assignment, Code, IosDevice, IsolationClass, MobileError, NativeHost, ProcessRunner,
    Result,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// macOS limits a Unix socket path to 104 bytes, terminator included.
const COMPANION_SOCKET_BYTES: usize = 100;
/// Without the supervisor's own receipt a stop counts only after the device stayed shut
/// down, with no process of its tree, for this long and over this many looks.
const SETTLE_SECONDS: f64 = 5.0;
const SETTLE_SAMPLES: u64 = 3;
const COMMAND: Duration = Duration::from_secs(60);
const BOOT_STATUS: Duration = Duration::from_secs(20);
const MEMORY_STATUS: Duration = Duration::from_secs(5);

const DEVICE_SET: &str = "device-set";
const START_LOCK: &str = "ios-start.lock";
const CREATE_STARTED: &str = "create-started.json";
const CREATED: &str = "simulator.json";
const READY: &str = "lease-ready.json";
const OBSERVATION: &str = "lease-stop-observation.json";
const CREATE_OBSERVATION: &str = "create-observation.json";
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
    /// Removal journals. They outlive the storage they describe. Workers on the same
    /// host share both roots to serialize simulator starts.
    pub journals: PathBuf,
    /// Absolute, because the supervisor runs it with a cleared environment.
    pub xcrun: PathBuf,
    pub idb: PathBuf,
    pub idb_companion: PathBuf,
    /// The base environment for the tools and the control companion. Keep it minimal.
    pub environment: BTreeMap<String, String>,
    /// Empty unless the operator has configured images. Only explicit opt-ins are offered.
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
    isolation: IsolationClass,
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

fn report(phase: Phase, detail: impl Into<String>) -> Report {
    Report::new::<IosDevice>(phase, detail)
}

fn fenced(phase: Phase, detail: impl Into<String>) -> Report {
    Report::fenced::<IosDevice>(phase, detail)
}

/// A single simulator's identity, and never one of the words `simctl` takes instead of
/// one, such as `all` or `booted`.
fn is_udid(text: &str) -> bool {
    text.len() == 36 && Uuid::try_parse(text).is_ok()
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

fn missing_image(device: &IosDevice, runtimes: &[Value], types: &[Value]) -> Option<&'static str> {
    let runtime = runtimes
        .iter()
        .find(|runtime| runtime["identifier"] == device.runtime && runtime["isAvailable"] == true);
    let Some(runtime) = runtime else {
        return Some("The iOS runtime is not installed or not available.");
    };
    if !types
        .iter()
        .any(|kind| kind["identifier"] == device.device_type)
    {
        return Some("The device type is not installed.");
    }
    if !runtime["supportedDeviceTypes"]
        .as_array()
        .is_some_and(|supported| {
            supported
                .iter()
                .any(|kind| kind["identifier"] == device.device_type)
        })
    {
        return Some("The iOS runtime does not list support for that device type.");
    }
    None
}

/// XNU counts speculative pages in the free total. Subtract them from the file-backed
/// count before crediting half of the remaining cache, leaving room for pages that are
/// busy or need writeback. Inactive, purgeable and compressed pages get no separate credit.
fn available_memory_mib(output: &str) -> Option<u64> {
    let mut lines = output.lines();
    let (_, page_size) = lines.next()?.split_once("(page size of ")?;
    let page_size: u64 = page_size.strip_suffix(" bytes)")?.parse().ok()?;
    if page_size == 0 {
        return None;
    }
    let pages = |label| -> Option<u64> {
        lines
            .clone()
            .find_map(|line| line.strip_prefix(label))?
            .trim()
            .strip_suffix('.')?
            .parse()
            .ok()
    };
    let free = pages("Pages free:")?;
    let speculative = pages("Pages speculative:")?;
    let file_backed = pages("File-backed pages:")?;
    let cache_credit = file_backed.saturating_sub(speculative) / 2;
    free.checked_add(cache_credit)?
        .checked_mul(page_size)
        .map(|bytes| bytes >> 20)
}

impl IosDriver {
    /// Wires the installed deadline supervisor and device tools into the lease driver.
    /// The caller must enforce trusted, single-organisation placement and account for
    /// the memory reserved by pending and running assignments across workers.
    pub fn native(config: IosConfig, helper: PathBuf) -> Result<Self> {
        Self::new(
            config,
            Arc::new(ProcessRunner),
            Arc::new(NativeHost::new(helper)?),
        )
    }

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

    /// `simctl` on the lease's held device set. CoreSimulator takes it by path, so the path
    /// must still name the held set at every call.
    fn simctl_in(&self, set: &Directory, args: &[&str], timeout: Duration) -> Result<String> {
        self.simctl(Some(set.checked_path()?), args, timeout)
    }

    fn inventory(&self, set: &Directory) -> Result<Vec<Simulator>> {
        simulators(&self.simctl_in(set, &["list", "devices", "--json"], COMMAND)?)
    }

    /// The lease's device set, held and checked.
    fn device_set(storage: &Directory) -> Result<Directory> {
        storage.child(DEVICE_SET)
    }

    fn set(storage: &Path) -> PathBuf {
        storage.join(DEVICE_SET)
    }

    fn companion(storage: &Path) -> PathBuf {
        storage.join("idb.sock")
    }

    /// Which opted-in images this host can run now.
    pub fn offers(&self) -> Result<Vec<Offer<IosDevice>>> {
        if !self.config.images.iter().any(|image| image.shared_host) {
            return Ok(Vec::new());
        }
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
                isolation: IosDevice::ISOLATION,
                missing: missing_image(&image.device, &runtimes, &types),
            })
            .collect())
    }

    /// Checks live availability before any creation. Diagnostics list only exact,
    /// available pairs the operator is willing to lease.
    pub fn select(&self, device: &IosDevice, arch: Arch) -> Result<()> {
        device.validate(arch)?;
        let offers = self.offers()?;
        let reason = match offers
            .iter()
            .find(|offer| offer.arch == arch && offer.device == *device)
        {
            Some(Offer { missing: None, .. }) => return Ok(()),
            Some(Offer {
                missing: Some(reason),
                ..
            }) => *reason,
            None => "This host has not opted in to leasing the requested image.",
        };
        let available = offers
            .iter()
            .filter(|offer| offer.arch == arch && offer.missing.is_none())
            .map(|offer| format!("{} / {}", offer.device.device_type, offer.device.runtime))
            .collect::<BTreeSet<_>>();
        let available = if available.is_empty() {
            "none".into()
        } else {
            available.into_iter().collect::<Vec<_>>().join(", ")
        };
        refuse(
            Code::NotOffered,
            format!("{reason} Available pairs: {available}."),
        )
    }

    fn require_memory(&self, required_mib: u32) -> Result<()> {
        let output = self.run(vec!["/usr/bin/vm_stat".into()], MEMORY_STATUS);
        let available = output
            .ok()
            .and_then(|output| available_memory_mib(&output))
            .ok_or_else(|| {
                MobileError::new(
                    Code::ObservationUnavailable,
                    "Cannot estimate available host memory.",
                )
            })?;
        if available < u64::from(required_mib) {
            return refuse(
                Code::NoMemory,
                format!("Simulator requires {required_mib} MiB; estimated available memory is {available} MiB."),
            );
        }
        let pressure = self.run(
            vec![
                "/usr/sbin/sysctl".into(),
                "-n".into(),
                "kern.memorystatus_vm_pressure_level".into(),
            ],
            MEMORY_STATUS,
        );
        // The sysctl returns the dispatch memory-pressure bit values.
        match pressure.as_deref().map(str::trim) {
            Ok("1") => Ok(()),
            Ok("2") => refuse(Code::NoMemory, "Host memory pressure is at warning level."),
            Ok("4") => refuse(Code::NoMemory, "Host memory pressure is at critical level."),
            _ => refuse(
                Code::ObservationUnavailable,
                "Cannot read host memory pressure.",
            ),
        }
    }

    /// Hold this across the memory sample and launch intent. A kernel lock alone
    /// would let another worker sample before the detached boot takes its memory.
    /// After handoff or a worker crash, existing launch records keep the next
    /// start waiting until readiness or a proven stop.
    fn lock_start(&self) -> Result<FileLock> {
        let journals = private_dir(&self.layout.journals)?;
        let guard = FileLock::now_at(&journals, START_LOCK, "Another simulator is starting.")?;
        let Some(root) = root_directory(&self.layout.storage, false)? else {
            return Ok(guard);
        };
        let unavailable = || {
            MobileError::new(
                Code::ObservationUnavailable,
                "Cannot inspect pending simulator starts.",
            )
        };
        for entry in entries(&root).map_err(|_| unavailable())? {
            let entry = entry.map_err(|_| unavailable())?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let Ok(id) = Uuid::try_parse(name) else {
                continue;
            };
            let Some(file) = optional_private_child(&root, name)? else {
                // Removal can take the name away independently, after proving the stop.
                continue;
            };
            let storage = Directory {
                file,
                path: self.layout.storage.join(name),
            };
            let pending = match lease::launch(&storage)? {
                Some(launch) if launch.machine_id != id => {
                    return refuse(Code::Ownership, "The launch belongs to another device.");
                }
                Some(launch) => {
                    !launch.refused && !launch.stop_proven && !Self::was_ready(&storage, &launch)?
                }
                None => storage.exists(lease::SUPERVISOR)?,
            };
            if pending {
                return refuse(Code::Busy, "A previous simulator start is still settling.");
            }
        }
        Ok(guard)
    }

    fn was_ready(storage: &Directory, launch: &Launch) -> Result<bool> {
        Ok(storage
            .read::<ReadyReceipt>(READY)?
            .is_some_and(|receipt| receipt.boot_id == launch.boot_id))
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

    fn lease<'a>(&'a self, machine: &Machine, binding: &'a Binding) -> Lease<'a> {
        Lease {
            host: &*self.host,
            layout: &self.layout,
            binding,
            id: machine.lease,
        }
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
    ///
    /// `Stopped` fences before anything else, also while another call works on the device.
    pub fn reconcile(
        &self,
        machine: &Machine,
        desired: Desired,
        grant: GrantSource,
    ) -> Result<Report> {
        let binding = self.binding(machine);
        let lease = self.lease(machine, &binding);
        let closed = match desired {
            Desired::Stopped => lease.fence(),
            Desired::Running => Ok(()),
        };
        machine.validate()?;
        let _lock = match self.layout.lock(machine.machine_id) {
            Err(error) if error.code == Code::Busy && desired == Desired::Stopped => {
                closed?;
                return Ok(fenced(Phase::Stopping, WORKING));
            }
            lock => lock?,
        };
        if self.removal(&binding).begun()? {
            return removed::<IosDevice>(desired);
        }
        closed?;
        let admit = || -> Result<FileLock> {
            lease.require_current(&grant())?;
            self.select(&machine.device, machine.arch)?;
            let guard = self.lock_start()?;
            self.require_memory(machine.resources.memory_mib)?;
            lease.require_current(&grant())?;
            Ok(guard)
        };
        let (storage, start_guard) = match (self.layout.find(&binding)?, desired) {
            (Stored::Present(storage), _) => (storage, None),
            (Stored::Never(_), Desired::Stopped) => {
                return Ok(fenced(Phase::Stopped, "The simulator was never started."))
            }
            (Stored::Missing, _) => {
                return Ok(fenced(
                    Phase::Unknown,
                    "The simulator's storage is gone without a removal; inspect the host.",
                ))
            }
            (Stored::Never(_), Desired::Running) => {
                let guard = admit()?;
                (self.layout.open(&binding)?, Some(guard))
            }
        };
        let stopping = desired == Desired::Stopped;
        let Some(launch) = lease::launch(&storage)? else {
            if storage.exists(lease::SUPERVISOR)? {
                return Ok(report(
                    Phase::Unknown,
                    "A supervisor record exists without a launch; inspect the host.",
                ));
            }
            if stopping {
                // The same proof that the removal asks for.
                return Ok(match self.stop_state(machine, &binding, &storage)? {
                    Stop::Proven => fenced(Phase::Stopped, "The simulator was never started."),
                    _ => fenced(
                        Phase::Stopping,
                        "The simulator's creation is unconfirmed or its device set is not quiet yet; removal waits.",
                    ),
                });
            }
            let _guard = match start_guard {
                None if !storage.exists(CREATE_STARTED)? || storage.exists(CREATED)? => {
                    Some(admit()?)
                }
                // A creation with no receipt never starts again.
                other => other,
            };
            return self.launch(machine, &binding, &storage, grant);
        };
        let ended = if stopping {
            Phase::Stopping
        } else {
            Phase::Failed
        };
        match self.stop_state(machine, &binding, &storage)? {
            Stop::Proven if stopping => {
                Ok(fenced(Phase::Stopped, "The simulator is proven stopped."))
            }
            Stop::Proven => Ok(fenced(
                Phase::Failed,
                "The simulator stopped; a lease is never relaunched.",
            )),
            Stop::Ended => Ok(fenced(
                ended,
                "The supervisor ended and its stop is not confirmed yet; removal waits.",
            )),
            Stop::Lost => {
                lease.fence()?;
                Ok(fenced(
                    ended,
                    "The lease supervisor is gone without a stop receipt. Access is fenced; removal waits until the simulator's processes are proven absent.",
                ))
            }
            Stop::Held if stopping => Ok(fenced(Phase::Stopping, PENDING)),
            Stop::Held => {
                let offer = self.require_offered(machine);
                if lease.refresh(&storage, grant, offer.is_ok())? {
                    return lease::ended("The lease is fenced.");
                }
                offer?;
                self.readiness(machine, &lease, &storage, &launch)
            }
        }
    }

    // Provisioning and launch

    fn launch(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
        grant: GrantSource,
    ) -> Result<Report> {
        self.require_offered(machine)?;
        let lease = self.lease(machine, binding);
        lease.require_current(&grant())?;
        // The device set that provisioning checked is the one the supervisor gets.
        let Some((udid, held)) = self.provision(machine, binding, storage)? else {
            return Ok(report(
                Phase::Failed,
                "Creating the simulator did not complete and is never repeated; remove the device.",
            ));
        };
        let companion = Self::companion(&storage.path);
        let set = held.path.clone();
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
        lease.start(
            storage,
            &[&held],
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
        Ok(report(
            Phase::Starting,
            "The simulator is booting under its native supervisor.",
        ))
    }

    /// Creates the private device set and its one simulator, once. Returns the simulator and
    /// the device set it was checked in. `None` when an earlier creation never confirmed its
    /// outcome; removal takes away whatever it left.
    fn provision(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
    ) -> Result<Option<(String, Directory)>> {
        let set = Self::set(&storage.path);
        let mut held = None;
        if !storage.exists(CREATED)? {
            if storage.exists(CREATE_STARTED)? || storage.exists(DEVICE_SET)? {
                return Ok(None);
            }
            let mut creation = Creation {
                udid: None,
                name: machine.device_name(),
                fingerprint: binding.fingerprint.clone(),
                device_set: set.clone(),
            };
            let parent = &storage.file;
            save_at(parent, CREATE_STARTED.as_ref(), &creation)?;
            let directory = private_child(parent, DEVICE_SET)?;
            let args = [
                "create",
                &creation.name,
                &machine.device.device_type,
                &machine.device.runtime,
            ];
            if let Err(error) = recheck_private(&set, &directory) {
                let _ = remove_empty_child(parent, DEVICE_SET, &directory);
                remove_file_at(parent, CREATE_STARTED)?;
                return Err(error);
            }
            match self.simctl(Some(&set), &args, COMMAND) {
                Ok(udid) if is_udid(&udid) => creation.udid = Some(udid),
                // It never ran, so the attempt is withdrawn. The new set is still empty.
                Err(error) if error.code == Code::ToolUnavailable => {
                    let _ = remove_empty_child(parent, DEVICE_SET, &directory);
                    remove_file_at(parent, CREATE_STARTED)?;
                    return Err(error);
                }
                _ => return Ok(None),
            }
            save_at(parent, CREATED.as_ref(), &creation)?;
            held = Some(Directory {
                file: directory,
                path: set,
            });
        }
        let (device, set) = self.simulator_in(machine, binding, storage, held)?;
        // Only the supervisor ever boots a leased simulator.
        if device.state != "Shutdown" {
            return refuse(
                Code::Ownership,
                "A new simulator must be shut down before its supervised boot.",
            );
        }
        Ok(Some((device.udid, set)))
    }

    /// The single simulator of the lease's own device set, matching its creation receipt
    /// and the assignment. Anything else in the set is an ownership error.
    fn simulator(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
    ) -> Result<Simulator> {
        self.simulator_in(machine, binding, storage, None)
            .map(|(device, _)| device)
    }

    /// [`Self::simulator`], looked up in `set` when the device set is already held, and
    /// returned with the set it was found in.
    fn simulator_in(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
        set: Option<Directory>,
    ) -> Result<(Simulator, Directory)> {
        let foreign = || {
            refuse(
                Code::Ownership,
                "The device set does not hold exactly its own simulator.",
            )
        };
        let Some(Creation {
            udid: Some(udid),
            fingerprint,
            device_set,
            ..
        }) = storage.read::<Creation>(CREATED)?
        else {
            return foreign();
        };
        if fingerprint != binding.fingerprint || device_set != Self::set(&storage.path) {
            return foreign();
        }
        let set = match set {
            Some(set) => set,
            None => Self::device_set(storage)?,
        };
        let mut found = self.inventory(&set)?;
        let Some(device) = found.pop().filter(|_| found.is_empty()) else {
            return foreign();
        };
        if !same_udid(&device.udid, &udid)
            || device.name != machine.device_name()
            || device.runtime != machine.device.runtime
            || device.device_type_identifier != machine.device.device_type
            || !device.is_available
            || device
                .data_path
                .as_ref()
                .is_some_and(|path| outside(path, &set.path))
        {
            return foreign();
        }
        Ok((Simulator { udid, ..device }, set))
    }

    // Stop proof

    /// Without a launch nothing ever asked for a boot: only a supervisor boots a leased
    /// simulator. If a device set exists, CoreSimulator still has to report everything in it
    /// shut down. Ending a `simctl` client does not cancel what CoreSimulator began for it,
    /// so a creation that was never confirmed also has to stay quiet for a while.
    fn never_booted(&self, machine: &Machine, storage: &Directory) -> Result<bool> {
        if !storage.exists(DEVICE_SET)? {
            return Ok(true);
        }
        let set = Self::device_set(storage)?;
        let observation = CREATE_OBSERVATION;
        let quiet = self
            .inventory(&set)
            .is_ok_and(|found| found.iter().all(|device| device.state == "Shutdown"));
        if !quiet {
            return storage.remove(observation).map(|()| false);
        }
        if storage.exists(CREATED)? {
            return Ok(true);
        }
        let set = set.path.to_string_lossy().into_owned();
        if self
            .host
            .command_lines()?
            .iter()
            .any(|line| line.contains(&set))
        {
            return storage.remove(observation).map(|()| false);
        }
        settled(
            storage,
            observation,
            machine.machine_id,
            &self.host.clock()?,
        )
    }

    fn stop_state(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
    ) -> Result<Stop> {
        let record: Option<SupervisorRecord> = storage.read(lease::SUPERVISOR)?;
        let Some(launch) = lease::launch(storage)? else {
            return Ok(
                if record.is_none() && self.never_booted(machine, storage)? {
                    Stop::Proven
                } else {
                    Stop::Lost
                },
            );
        };
        if launch.machine_id != machine.machine_id || launch.lease_id != machine.lease {
            return refuse(Code::Ownership, "The launch belongs to another lease.");
        }
        if launch.stop_proven {
            return Ok(Stop::Proven);
        }
        let status = self.host.supervisor(storage.checked_path()?)?;
        if status.state == SupervisorState::Held {
            return Ok(Stop::Held);
        }
        let owned = |record: &SupervisorRecord| {
            record.machine_id == launch.machine_id
                && record.lease_id == launch.lease_id
                && record.boot_id == launch.boot_id
        };
        let receipt = storage
            .read::<SupervisorRecord>(lease::STOPPED)?
            .filter(|found| owned(found));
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
            self.lease(machine, binding).fence()?;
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
        storage.save(
            lease::LAUNCH,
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
        storage: &Directory,
        launch: &Launch,
        record: Option<&SupervisorRecord>,
        receipt: Option<&SupervisorRecord>,
        status: &SupervisorStatus,
    ) -> Result<bool> {
        let udid = launch.argv.get(2).cloned().unwrap_or_default();
        let observation = OBSERVATION;
        // The supervisor and CoreSimulator take both paths; each look checks them again.
        let tree = |probe| {
            let set = Self::device_set(storage)?;
            self.host
                .simulator_tree(storage.checked_path()?, set.checked_path()?, &udid, probe)
        };
        // Every negative look starts the settling period again.
        let restart = || storage.remove(observation).map(|()| false);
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
                        let supervisor = format!("lease-supervise {}", storage.path.display());
                        let companion = Self::companion(&storage.path)
                            .to_string_lossy()
                            .into_owned();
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
            let quiet = tree_now.tree == TreeState::Absent
                && self.is_shut_down(&Self::device_set(storage)?, &udid)?;
            if attested {
                return Ok(quiet);
            }
            // Seeing the tree once shows that this simulator is visible in the process table
            // at all. It is kept, so a late boot that was shut down by hand can be proven.
            let seen = TREE_SEEN;
            if tree_now.observed && !storage.exists(seen)? {
                storage.save(
                    seen,
                    &serde_json::json!({ "version": 1, "bootId": launch.boot_id }),
                )?;
            }
            // The boot is issued only after the supervisor's record exists.
            if !quiet || record.is_some() && !storage.exists(seen)? {
                return restart();
            }
            if !settled(storage, observation, launch.boot_id, &status.clock)? {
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
    fn is_shut_down(&self, set: &Directory, udid: &str) -> Result<bool> {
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
    /// this is the check that ends access when the lease does, or when the operator
    /// withdraws the opt-in. A command that is already running when the lease ends is cut
    /// off by the supervisor, not by this.
    pub fn target(&self, machine: &Machine) -> Result<SimulatorTarget> {
        self.require_offered(machine)?;
        let binding = self.binding(machine);
        let lease = self.lease(machine, &binding);
        let Stored::Present(storage) = self.layout.find(&binding)? else {
            return lease::ended("The simulator does not exist.");
        };
        let launch = lease::launch(&storage)?;
        lease.require_access(&storage, launch.as_ref())?;
        let device = self.simulator(machine, &binding, &storage)?;
        // The lease can have ended while CoreSimulator answered.
        lease.require_access(&storage, launch.as_ref())?;
        if device.state != "Booted" {
            return refuse(Code::CommandUnknown, "The simulator is not booted.");
        }
        Ok(SimulatorTarget {
            udid: device.udid,
            device_set: Self::set(&storage.path),
            companion: Self::companion(&storage.path),
        })
    }

    fn readiness(
        &self,
        machine: &Machine,
        lease: &Lease,
        storage: &Directory,
        launch: &Launch,
    ) -> Result<Report> {
        let found = self.examine(machine, lease, storage, launch)?;
        lease.confirm(storage, launch, found, |detail| {
            report(Phase::Starting, detail)
        })
    }

    /// Ready means booted, the only device of its set, and answering through the install
    /// service, the launch service and the lease's own control companion.
    fn examine(
        &self,
        machine: &Machine,
        lease: &Lease,
        storage: &Directory,
        launch: &Launch,
    ) -> Result<Report> {
        let waiting = |detail: &str| Ok(report(Phase::Starting, detail));
        let refused = |detail: &str| {
            lease.fence()?;
            Ok(fenced(Phase::Failed, detail))
        };
        // Nothing is sent to a device whose lease ended since the last answer.
        let current = || lease.require_access(storage, Some(launch));
        match current() {
            Err(error) if error.code == Code::LeaseEnded => return Err(error),
            Err(error) => return waiting(&format!("Waiting for the supervisor: {error}")),
            Ok(()) => {}
        }
        let device = match self.simulator(machine, lease.binding, storage) {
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
        let receipt = READY;
        let ready = || Ok(report(Phase::Ready, "The simulator is ready."));
        if Self::was_ready(storage, launch)? {
            return ready();
        }
        let set = Self::device_set(storage)?;
        let udid = &*device.udid;
        let services = || -> Result<bool> {
            let simctl = |args: &[&str], timeout| {
                current()?;
                self.simctl_in(&set, args, timeout)
            };
            // Never `bootstatus -b`: that would boot the device, which only the supervisor may.
            simctl(&["bootstatus", udid], BOOT_STATUS)?;
            let listed = simctl(&["listapps", udid], COMMAND)?;
            let launchd = ["spawn", udid, "launchctl", "print", "system"];
            Ok(!listed.is_empty() && !simctl(&launchd, COMMAND)?.is_empty())
        };
        if !services().unwrap_or(false) {
            return waiting("Waiting for the simulator's install and launch services.");
        }
        let describe = vec![
            self.config.idb.to_string_lossy().into_owned(),
            "--companion".into(),
            Self::companion(&storage.path)
                .to_string_lossy()
                .into_owned(),
            "describe".into(),
            "--json".into(),
        ];
        // The companion's socket is reached by its path inside the storage.
        let described = current()
            .and_then(|()| storage.checked_path().map(drop))
            .and_then(|()| self.run(describe, COMMAND));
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
        storage.save(
            receipt,
            &ReadyReceipt {
                boot_id: launch.boot_id,
                isolation: IosDevice::ISOLATION,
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
        let binding = self.binding(machine);
        let lease = self.lease(machine, &binding);
        if desired == Desired::Stopped {
            lease.fence()?;
        } else {
            lease.heed(&grant())?;
        }
        let pending = || fenced(Phase::Stopping, PENDING);
        let launch = match self.layout.find(&binding)? {
            Stored::Present(storage) => lease::launch(&storage)?.map(|launch| (storage, launch)),
            _ => None,
        };
        let Some((storage, launch)) = launch else {
            return Ok(lease.fenced()?.then(pending));
        };
        let settled = launch.refused || launch.stop_proven;
        if settled || storage.exists(lease::SUPERVISOR)? {
            if let Ok(_lock) = self.layout.lock(machine.machine_id) {
                if self.stop_state(machine, &binding, &storage)? == Stop::Proven {
                    return Ok(Some(fenced(
                        Phase::Stopped,
                        "The simulator is proven stopped.",
                    )));
                }
            }
        }
        // A withdrawn opt-in lets the lease run out at its present deadline at the latest.
        let offer = self.require_offered(machine);
        if lease.refresh(&storage, grant, offer.is_ok())? {
            return Ok(Some(pending()));
        }
        offer.map(|()| None)
    }

    /// Fences the simulator and reports whether it is proven stopped. It needs neither a
    /// grant nor the opt-in, so withdrawing the opt-in never strands a lease.
    pub fn stop(&self, machine: &Machine) -> Result<Report> {
        self.reconcile(machine, Desired::Stopped, &no_grant)
    }

    /// Deletes the simulator through CoreSimulator and then its storage, after its stop is
    /// proven and the request is on record. Repeat it with the same request until it
    /// succeeds.
    pub fn remove(&self, machine: &Machine, request: Uuid, ended: Ended) -> Result<()> {
        let binding = self.binding(machine);
        let closed = self.lease(machine, &binding).fence();
        let _lock = self.layout.lock(machine.machine_id)?;
        let removal = self.removal(&binding);
        let dispose = &|storage: &Directory| self.empty_set(machine, &binding, storage);
        if removal.resume(request, dispose)? {
            return Ok(());
        }
        closed?;
        let storage =
            match self.layout.find(&binding)? {
                Stored::Never(storage) => {
                    return removal.remove(request, ended, storage.as_ref(), None, &|_| Ok(()));
                }
                Stored::Missing => return refuse(
                    Code::StorageMissing,
                    "The simulator's storage is gone without a removal; its stop cannot be proven.",
                ),
                Stored::Present(storage) => storage,
            };
        if self.stop_state(machine, &binding, &storage)? != Stop::Proven {
            return refuse(
                Code::StopUnconfirmed,
                "The simulator is not proven stopped; nothing was removed.",
            );
        }
        // Asked before the journal is written too, so a set that is not this lease's does
        // not leave a removal behind that can never finish.
        self.deletable(machine, &binding, &storage)?;
        removal.remove(request, ended, Some(&storage), None, dispose)
    }

    /// The one simulator that the removal may delete. It has to be the one the creation
    /// receipt names. A creation that was never confirmed has no such name, so there the
    /// only device of the set has to match everything that was asked for.
    fn deletable(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
    ) -> Result<Option<(String, Directory)>> {
        if !storage.exists(DEVICE_SET)? {
            return Ok(None);
        }
        // CoreSimulator takes a path, so keep its identity across the removal commands.
        let set = Self::device_set(storage)?;
        set.checked_path()?;
        let mut found = self.inventory(&set).map_err(unconfirmed)?;
        set.checked_path()?;
        let Some(device) = found.pop() else {
            return Ok(None);
        };
        let created: Option<Creation> = read_at(&storage.file, CREATED)?;
        let intent: Option<Creation> = read_at(&storage.file, CREATE_STARTED)?;
        let named = match &created {
            Some(created) => created
                .udid
                .as_ref()
                .is_some_and(|udid| same_udid(udid, &device.udid)),
            None => true,
        };
        let ours = created.or(intent).is_some_and(|receipt| {
            receipt.fingerprint == binding.fingerprint
                && receipt.device_set == set.path
                && receipt.name == device.name
        });
        if !found.is_empty()
            || !named
            || !ours
            || !is_udid(&device.udid)
            || device.name != machine.device_name()
            || device.runtime != machine.device.runtime
            || device.device_type_identifier != machine.device.device_type
            || device
                .data_path
                .as_ref()
                .is_some_and(|path| outside(path, &set.path))
        {
            return refuse(
                Code::Ownership,
                "The device set holds a simulator this lease did not create; it was not removed.",
            );
        }
        if device.state != "Shutdown" {
            return refuse(Code::StopUnconfirmed, "The simulator is not shut down.");
        }
        Ok(Some((device.udid, set)))
    }

    /// Runs with the removal on record, and again when that one is resumed.
    fn empty_set(&self, machine: &Machine, binding: &Binding, storage: &Directory) -> Result<()> {
        let Some((udid, set)) = self.deletable(machine, binding, storage)? else {
            return Ok(());
        };
        set.checked_path()?;
        self.simctl_in(&set, &["delete", &udid], COMMAND)
            .map_err(unconfirmed)?;
        set.checked_path()?;
        let remaining = self.inventory(&set).map_err(unconfirmed)?;
        set.checked_path()?;
        match remaining.len() {
            0 => Ok(()),
            _ => Err(unconfirmed(())),
        }
    }

    /// Drops the records of a finished removal, its fence included. Call it only when
    /// nothing can ask for this device any more; until then a replay is recognized.
    pub fn forget(&self, machine: &Machine) -> Result<()> {
        let _lock = self.layout.lock(machine.machine_id)?;
        let binding = self.binding(machine);
        self.removal(&binding).forget()
    }
}

fn outside(path: &Path, set: &Path) -> bool {
    !path.starts_with(set) || path == set
}

fn unconfirmed<T>(_: T) -> MobileError {
    MobileError::new(
        Code::RemovalIncomplete,
        "The simulator's deletion is unconfirmed; the removal is resumed later.",
    )
}

/// Counts consecutive quiet looks on the host's continuous clock.
fn settled(storage: &Directory, name: &str, boot_id: Uuid, clock: &ClockSample) -> Result<bool> {
    let now = clock.continuous;
    let previous = storage.read::<Observation>(name)?.filter(|previous| {
        previous.boot_id == boot_id
            && previous.boot_session_id == clock.boot_session_id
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
            boot_session_id: clock.boot_session_id.clone(),
            since: now,
            samples: 1,
        },
    };
    storage.save(name, &observation)?;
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
