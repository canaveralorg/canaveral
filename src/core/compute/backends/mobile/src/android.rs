//! Android emulator leases: one AVD per device, in the device's own storage.
use crate::assignment::{offered, Desired, Device, Ended, Offer, Phase, Report};
use crate::error::refuse;
use crate::host::{Command, CommandRunner, Host, Platform, RunFailure, SupervisorState};
use crate::lease::{self, Grant, GrantSource, Launch, Lease, SupervisorRecord};
use crate::removal::{HeldRegistration, Registration, Removal};
use crate::store::{
    checked_private, entries, exists_at, inspect_at, open_at, open_directory_at, private_child,
    private_dir, read_identified_at, read_owned_at, read_regular_at, root_directory, Binding,
    Directory, FileLock, Layout, Stored,
};
use crate::{AndroidDevice, Arch, Assignment, Code, MobileError, Result};
use rustix::fs::{FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Leased guests get no network path to the host. User-mode networking maps 10.0.2.2 to
/// the host's loopback, so an unrestricted guest reaches the adb server, other emulators
/// and every loopback service. `restrict=on` drops all guest traffic that leaves the
/// virtual network, on the radio and the Wi-Fi interface. The features are off so that no
/// host-wide `netsimd` starts, which is a radio medium shared between emulators. Crash
/// reporting is off so that no `crashpad_handler` escapes the supervised process group.
pub const LEASE_ISOLATION_ARGUMENTS: [&str; 13] = [
    "-feature",
    "-WiFiPacketStream",
    "-feature",
    "-BluetoothEmulation",
    "-feature",
    "-Uwb",
    "-network-user-mode-options",
    "restrict=on,ipv6=off",
    "-wifi-user-mode-options",
    "restrict=on,ipv6=off",
    "-crash-report-mode",
    "disabled",
    "-no-metrics",
];

/// The guest's alias for the host loopback under user-mode networking.
pub const GUEST_HOST_ALIAS: &str = "10.0.2.2";

const ADB_SERVER: u16 = 5037;
/// Console ports the emulator accepts: even, with adb on the next one.
const CONSOLE_PORTS: std::ops::RangeInclusive<u16> = 5554..=5680;
const COMMAND: Duration = Duration::from_secs(60);
const CREATE: Duration = Duration::from_secs(120);

const CREATE_STARTED: &str = "avd-create-started.json";
const CREATED: &str = "avd-created.json";
/// The AVD itself, inside the device's storage.
const AVD: &str = "device.avd";
const ENDPOINT: &str = "endpoint.json";
const ISOLATION: &str = "lease-isolation.json";
const REFUSED: &str = "readiness-refused.json";

#[derive(Clone, Debug)]
pub struct AndroidConfig {
    /// The Android SDK root.
    pub sdk: PathBuf,
    /// Device storage. Only this driver writes here.
    pub storage: PathBuf,
    /// Removal journals. They outlive the storage they describe.
    pub journals: PathBuf,
    /// The base environment for every tool and emulator. Keep it minimal: the emulator
    /// inherits it. `HOME` and `PATH` are normally enough.
    pub environment: BTreeMap<String, String>,
    /// Host loopback ports that a guest must not reach, beside the emulator's own ones.
    /// Name at least this node's own API port.
    pub isolation_ports: Vec<u16>,
    pub devices: Vec<(AndroidDevice, Arch)>,
}

pub struct AndroidDriver {
    config: AndroidConfig,
    layout: Layout,
    commands: Arc<dyn CommandRunner>,
    host: Arc<dyn Host>,
}

type Machine = Assignment<AndroidDevice>;

#[derive(Serialize, Deserialize)]
struct Creation {
    name: String,
    fingerprint: String,
}

#[derive(Serialize, Deserialize)]
struct Endpoint {
    port: u16,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IsolationReceipt {
    boot_id: Uuid,
    target: String,
    ports: Vec<u16>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefusedReceipt {
    boot_id: Uuid,
    detail: String,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Isolated,
    Reachable,
    Inconclusive,
}

fn report(phase: Phase, detail: impl Into<String>) -> Report {
    Report::new::<AndroidDevice>(phase, detail)
}

fn fenced(phase: Phase, detail: impl Into<String>) -> Report {
    Report::fenced::<AndroidDevice>(phase, detail)
}

impl AndroidDriver {
    pub fn new(
        config: AndroidConfig,
        commands: Arc<dyn CommandRunner>,
        host: Arc<dyn Host>,
    ) -> Result<Self> {
        if !config.sdk.is_absolute() {
            return refuse(Code::InvalidSpec, "The Android SDK path must be absolute.");
        }
        for (device, arch) in &config.devices {
            device.validate(*arch)?;
        }
        let layout = Layout::new(config.storage.clone(), config.journals.clone())?;
        Ok(Self {
            config,
            layout,
            commands,
            host,
        })
    }

    fn tool(&self, name: &str) -> String {
        self.config.sdk.join(name).to_string_lossy().into_owned()
    }

    fn adb_path(&self) -> String {
        self.tool("platform-tools/adb")
    }

    fn avds(&self) -> PathBuf {
        self.config.storage.join("avds")
    }

    /// The AVD home in the held storage root, checked. The tools find it by path through
    /// `ANDROID_AVD_HOME`.
    fn avd_home(&self, root: &File) -> Result<Directory> {
        Ok(Directory {
            file: private_child(root, "avds")?,
            path: self.avds(),
        })
    }

    fn environment(&self) -> BTreeMap<String, String> {
        let mut env = self.config.environment.clone();
        // Any of these would point adb at another server or another device.
        for key in [
            "ANDROID_SERIAL",
            "ADB_SERVER_SOCKET",
            "ANDROID_ADB_SERVER_PORT",
            "ANDROID_ADB_SERVER_ADDRESS",
        ] {
            env.remove(key);
        }
        let sdk = self.config.sdk.to_string_lossy();
        for (key, value) in [
            ("ANDROID_HOME", &*sdk),
            ("ANDROID_SDK_ROOT", &*sdk),
            ("ANDROID_AVD_HOME", &*self.avds().to_string_lossy()),
            ("LC_ALL", "C"),
            ("LANG", "C"),
        ] {
            env.insert(key.into(), value.into());
        }
        env
    }

    fn run(&self, argv: Vec<String>, input: &[u8], timeout: Duration) -> Result<String> {
        let command = Command {
            argv,
            env: self.environment(),
            input: input.to_vec(),
            timeout,
        };
        text_output(self.commands.run(&command))
    }

    fn adb(&self, serial: &str, args: &[&str], timeout: Duration) -> Result<String> {
        let mut argv = vec![self.adb_path(), "-s".into(), serial.into()];
        argv.extend(args.iter().map(|arg| arg.to_string()));
        self.run(argv, b"", timeout)
    }

    /// Serials and states that the adb server lists.
    fn devices(&self) -> Result<BTreeMap<String, String>> {
        let output = self.run(vec![self.adb_path(), "devices".into()], b"", COMMAND)?;
        Ok(output
            .lines()
            .skip(1)
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
            })
            .collect())
    }

    /// Which configured devices this host can run now, and starts the adb server.
    pub fn offers(&self) -> Result<Vec<Offer<AndroidDevice>>> {
        if self.host.platform() == Platform::Other {
            return refuse(
                Code::ToolUnavailable,
                "Android emulators need a Linux or macOS host.",
            );
        }
        for tool in [
            "platform-tools/adb",
            "emulator/emulator",
            "cmdline-tools/latest/bin/avdmanager",
        ] {
            if !self.config.sdk.join(tool).is_file() {
                return refuse(Code::ToolUnavailable, "The Android SDK is incomplete.");
            }
        }
        self.run(vec![self.adb_path(), "start-server".into()], b"", COMMAND)?;
        let installed = |device: &AndroidDevice| {
            let image: PathBuf = device.system_image.split(';').collect();
            self.config.sdk.join(image).is_dir()
        };
        Ok(self
            .config
            .devices
            .iter()
            .map(|(device, arch)| Offer {
                device: device.clone(),
                arch: *arch,
                isolation: AndroidDevice::ISOLATION,
                missing: (!installed(device)).then_some("The system image is not installed."),
            })
            .collect())
    }

    fn binding(&self, machine: &Machine) -> Binding {
        machine.binding(serde_json::json!({
            "storage": self.config.storage, "sdk": self.config.sdk,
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

    fn registration(&self, machine: &Machine) -> Registration {
        Registration {
            directory: self.avds(),
            name: format!("{}.ini", machine.device_name()),
        }
    }

    fn removal<'a>(&'a self, machine: &Machine, binding: &'a Binding) -> Removal<'a> {
        Removal {
            layout: &self.layout,
            binding,
            registration: Some(self.registration(machine)),
        }
    }

    /// The emulator's whole command line. It is stored with the launch and compared before
    /// every use, so a device that was started differently is never controlled.
    fn launch_arguments(&self, machine: &Machine, port: u16) -> Vec<String> {
        let resources = machine.resources;
        let mut argv = vec![
            self.tool("emulator/emulator"),
            "-avd".into(),
            machine.device_name(),
            "-port".into(),
            port.to_string(),
            "-cores".into(),
            resources.cpu.to_string(),
            "-memory".into(),
            resources.memory_mib.to_string(),
        ];
        argv.extend(
            ["-no-window", "-no-audio", "-no-snapshot", "-no-boot-anim"]
                .iter()
                .chain(&LEASE_ISOLATION_ARGUMENTS)
                .map(|arg| arg.to_string()),
        );
        argv
    }

    /// Brings the device one step closer to what is desired and reports where it is. The
    /// caller repeats it; every step starts again from the records.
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
        if self.removal(machine, &binding).begun()? {
            return removed::<AndroidDevice>(desired);
        }
        closed?;
        let storage = match (self.layout.find(&binding)?, desired) {
            (Stored::Present(storage), _) => storage,
            (Stored::Never(_), Desired::Stopped) => {
                return Ok(fenced(Phase::Stopped, "The device was never started."))
            }
            (Stored::Missing, _) => {
                return Ok(fenced(
                    Phase::Unknown,
                    "The device's storage is gone without a removal; inspect the host.",
                ))
            }
            (Stored::Never(_), Desired::Running) => {
                // Refused before anything is created.
                self.require_offered(machine)?;
                lease.require_current(&grant())?;
                self.layout.open(&binding)?
            }
        };
        self.step(machine, &binding, &storage, desired, grant)
    }

    fn require_offered(&self, machine: &Machine) -> Result<()> {
        offered(
            self.config
                .devices
                .iter()
                .map(|(device, arch)| (device, *arch)),
            machine,
        )
    }

    fn step(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
        desired: Desired,
        grant: GrantSource,
    ) -> Result<Report> {
        let Some(launch) = lease::launch(storage)? else {
            if storage.exists(lease::SUPERVISOR)? {
                return Ok(report(
                    Phase::Unknown,
                    "A supervisor record exists without a launch; inspect the host.",
                ));
            }
            if desired == Desired::Stopped {
                return Ok(if self.creating(machine, storage)? {
                    fenced(
                        Phase::Stopping,
                        "The virtual device's creation may still be running.",
                    )
                } else {
                    fenced(Phase::Stopped, "The device was never started.")
                });
            }
            return self.launch(machine, binding, storage, grant);
        };
        let lease = self.lease(machine, binding);
        if self.stopped(machine, storage)? {
            if desired == Desired::Stopped {
                return Ok(fenced(Phase::Stopped, "The emulator is proven stopped."));
            }
            let refused: Option<RefusedReceipt> = storage.read(REFUSED)?;
            let detail = refused
                .filter(|refused| refused.boot_id == launch.boot_id)
                .map_or_else(
                    || "The emulator stopped; a device is never relaunched.".into(),
                    |refused| refused.detail,
                );
            return Ok(fenced(Phase::Failed, detail));
        }
        if self.host.supervisor(storage.checked_path()?)?.state != SupervisorState::Held {
            // Nothing enforces the deadline any more. End access now; removal waits for proof.
            lease.fence()?;
            let phase = match desired {
                Desired::Stopped => Phase::Stopping,
                Desired::Running => Phase::Failed,
            };
            return Ok(fenced(
                phase,
                "The lease supervisor is gone without a stop receipt. Access is fenced; removal waits until the emulator is proven absent.",
            ));
        }
        if desired == Desired::Stopped {
            return Ok(fenced(Phase::Stopping, PENDING));
        }
        if lease.refresh(storage, grant, true)? {
            return lease::ended("The lease is fenced.");
        }
        self.readiness(machine, storage, &launch)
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
        // Nothing is spawned before its launch record exists, so a reservation without one
        // is left over from a host that stopped in between. It is simply made again.
        storage.remove(ENDPOINT)?;
        // The storage root and the AVD home are opened once, so the port reservation and
        // the supervisor get the directories that provisioning checked.
        let root = private_dir(&self.config.storage)?;
        let Some(avds) = self.provision(machine, binding, storage, &root)? else {
            return Ok(report(
                Phase::Failed,
                "Creating the virtual device did not complete and is never repeated; remove the device.",
            ));
        };
        let _ports = FileLock::now_at(
            &root,
            "ports.lock",
            "Another emulator launch is reserving its ports.",
        )?;
        let port = self.free_port(&root)?;
        storage.save(ENDPOINT, &Endpoint { port })?;
        // The emulator finds its AVD through the AVD home, by path.
        lease.start(
            storage,
            &[&avds],
            Launch {
                version: 3,
                boot_id: Uuid::new_v4(),
                machine_id: machine.machine_id,
                lease_id: machine.lease,
                fingerprint: binding.fingerprint.clone(),
                argv: self.launch_arguments(machine, port),
                pid: None,
                supervisor_pid: None,
                refused: false,
                stop_proven: false,
            },
            &self.environment(),
            None,
            grant,
        )?;
        Ok(report(
            Phase::Starting,
            "The emulator was launched under its native supervisor.",
        ))
    }

    /// Creates the AVD once and returns the AVD home it checked. `None` when an earlier
    /// creation never confirmed its outcome.
    fn provision(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
        root: &File,
    ) -> Result<Option<Directory>> {
        let (name, avds) = (machine.device_name(), self.avd_home(root)?);
        let avd = storage.path.join(AVD);
        let wanted =
            |found: &Creation| found.name == name && found.fingerprint == binding.fingerprint;
        if let Some(created) = storage.read::<Creation>(CREATED)? {
            let directory = inspect_at(&storage.file, AVD)?
                .is_some_and(|found| FileType::from_raw_mode(found.st_mode).is_dir());
            return if wanted(&created) && directory {
                Ok(Some(avds))
            } else {
                refuse(
                    Code::Ownership,
                    "The virtual device differs from its receipt.",
                )
            };
        }
        if storage.exists(CREATE_STARTED)?
            || storage.exists(AVD)?
            || exists_at(&avds.file, &format!("{name}.ini"))?
        {
            return Ok(None);
        }
        let creation = Creation {
            name: name.clone(),
            fingerprint: binding.fingerprint.clone(),
        };
        storage.save(CREATE_STARTED, &creation)?;
        let argv = [
            &*self.tool("cmdline-tools/latest/bin/avdmanager"),
            "create",
            "avd",
            "--name",
            &name,
            "--package",
            &machine.device.system_image,
            "--device",
            &machine.device.profile,
            "--path",
            &avd.to_string_lossy(),
        ]
        .map(String::from);
        // The tool only takes paths: both must still name the directories checked above.
        let named = avds.checked_path().and_then(|_| storage.checked_path());
        if let Err(error) = named {
            storage.remove(CREATE_STARTED)?;
            return Err(error);
        }
        match self.run(argv.into(), b"no\n", CREATE) {
            Ok(_) => {}
            // It never ran, so the intent is withdrawn and the next attempt starts clean.
            Err(error) if error.code == Code::ToolUnavailable => {
                storage.remove(CREATE_STARTED)?;
                return Err(error);
            }
            Err(_) => return Ok(None),
        }
        self.size_disk(storage, machine.resources.disk_gib)?;
        storage.save(CREATED, &creation)?;
        Ok(Some(avds))
    }

    /// Whether an unconfirmed creation can still be at work. An `avdmanager` that runs
    /// names the device on its command line, and it could write after a removal.
    fn creating(&self, machine: &Machine, storage: &Directory) -> Result<bool> {
        if !storage.exists(CREATE_STARTED)? || storage.exists(CREATED)? {
            return Ok(false);
        }
        let name = machine.device_name();
        let lines = self.host.command_lines()?;
        Ok(lines.iter().any(|line| line.contains(&name)))
    }

    /// Appends the disk size to the new AVD's configuration, through the checked storage.
    fn size_disk(&self, storage: &Directory, gib: u32) -> Result<()> {
        let write = || -> std::io::Result<()> {
            let avd = open_directory_at(&storage.file, AVD)?;
            let config = read_regular_at(&avd, "config.ini", 1 << 20)?;
            let flags = OFlags::WRONLY | OFlags::APPEND | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let mut file: File = open_at(&avd, "config.ini", flags, Mode::empty())?;
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::other("not a regular file"));
            }
            let separator = if config.last().is_some_and(|last| *last != b'\n') {
                "\n"
            } else {
                ""
            };
            file.write_all(format!("{separator}disk.dataPartition.size={gib}G\n").as_bytes())?;
            file.sync_all()
        };
        write().map_err(|_| {
            MobileError::new(
                Code::Ownership,
                "The virtual device is not where it was created.",
            )
        })
    }

    /// A console port that no device record, adb device or local listener uses.
    fn free_port(&self, root: &File) -> Result<u16> {
        let connected = self.devices()?;
        let mut reserved = BTreeSet::new();
        let unlisted = |_| MobileError::new(Code::Storage, "Device storage cannot be listed.");
        let mut devices = Vec::new();
        for entry in entries(root).map_err(unlisted)? {
            let entry = entry.map_err(|error| unlisted(error.into()))?;
            if let Some(name) = entry
                .file_name()
                .to_str()
                .ok()
                .filter(|name| Uuid::try_parse(name).is_ok())
            {
                devices.push(name.to_owned());
            }
        }
        for name in devices {
            // Only private storage of this account, and endpoint records it owns, reserve
            // a port: anything else in the root is foreign.
            let device = match open_directory_at(root, name.as_str()) {
                // Removed since the listing.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                opened => checked_private(opened)?,
            };
            if let Some(endpoint) = read_owned_at::<Endpoint>(&device, ENDPOINT)? {
                reserved.insert(endpoint.port);
            }
        }
        CONSOLE_PORTS
            .step_by(2)
            .find(|port| {
                !reserved.contains(port)
                    && !connected.contains_key(&format!("emulator-{port}"))
                    && self.host.port_pair_available(*port)
            })
            .ok_or_else(|| MobileError::new(Code::NoPort, "No emulator port pair is free."))
    }

    // Stop proof

    /// Positive proof only: a matching stop receipt, a launch proven never to have spawned,
    /// or a supervisor that is gone with its emulator and process group absent.
    fn stopped(&self, machine: &Machine, storage: &Directory) -> Result<bool> {
        let record: Option<SupervisorRecord> = storage.read(lease::SUPERVISOR)?;
        let Some(launch) = lease::launch(storage)? else {
            return Ok(record.is_none());
        };
        if launch.machine_id != machine.machine_id || launch.lease_id != machine.lease {
            return refuse(Code::Ownership, "The launch belongs to another lease.");
        }
        let owned = |record: &SupervisorRecord| {
            record.machine_id == launch.machine_id
                && record.lease_id == launch.lease_id
                && record.boot_id == launch.boot_id
        };
        if launch.stop_proven || launch.refused && record.is_none() {
            return Ok(true);
        }
        if self.host.supervisor(storage.checked_path()?)?.state == SupervisorState::Held {
            return Ok(false);
        }
        let Some(record) = record else {
            // The host stopped around the launch, or the supervisor failed without its
            // refusal status. Only a full process list shows that nothing of it runs. The emulator's
            // launcher executes the real emulator with the same arguments, so the device's
            // name is there whichever of them runs, and however the option is spelled.
            let traces = [
                machine.device_name(),
                format!("lease-supervise {}", storage.path.display()),
            ];
            let lines = self.host.command_lines()?;
            if lines
                .iter()
                .any(|line| traces.iter().any(|trace| line.contains(trace)))
            {
                return Ok(false);
            }
            return self.record_stop(storage, launch);
        };
        if !owned(&record)
            || record.child_pid <= 1
            || launch
                .supervisor_pid
                .is_some_and(|pid| pid != record.supervisor_pid)
        {
            return refuse(
                Code::Ownership,
                "The supervisor record is another launch's.",
            );
        }
        let receipt: Option<SupervisorRecord> = storage.read(lease::STOPPED)?;
        let attested = receipt.is_some_and(|receipt| {
            owned(&receipt)
                && receipt.child_pid == record.child_pid
                && receipt.supervisor_pid == record.supervisor_pid
                && receipt.group_absent
        });
        if attested
            || self.host.process_absent(record.child_pid)
                && self.host.group_absent(record.child_pid)
        {
            return self.record_stop(storage, launch);
        }
        Ok(false)
    }

    /// Kept because PIDs are reused: a later look could find an unrelated process there.
    fn record_stop(&self, storage: &Directory, launch: Launch) -> Result<bool> {
        storage.save(
            lease::LAUNCH,
            &Launch {
                stop_proven: true,
                ..launch
            },
        )?;
        Ok(true)
    }

    // Access and readiness

    /// The serial of this assignment's own emulator, for one command. Ask again before
    /// every use: this is the check that ends access when the lease does. A command that is
    /// already running when the lease ends is cut off by the supervisor, not by this.
    pub fn serial(&self, machine: &Machine) -> Result<Option<String>> {
        let binding = self.binding(machine);
        let Stored::Present(storage) = self.layout.find(&binding)? else {
            return lease::ended("The device does not exist.");
        };
        let launch = lease::launch(&storage)?;
        self.endpoint(machine, &binding, &storage, launch.as_ref())
            .map(|found| found.map(|(serial, _)| serial))
    }

    fn endpoint(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
        launch: Option<&Launch>,
    ) -> Result<Option<(String, u16)>> {
        let lease = self.lease(machine, binding);
        lease.require_access(storage, launch)?;
        let contradictory = || {
            refuse(
                Code::Ownership,
                "The emulator's launch differs from its assignment; access is refused.",
            )
        };
        let (Some(launch), Some(Endpoint { port })) = (launch, storage.read::<Endpoint>(ENDPOINT)?)
        else {
            return contradictory();
        };
        if !CONSOLE_PORTS.contains(&port)
            || port % 2 != 0
            || launch.machine_id != machine.machine_id
            || launch.fingerprint != binding.fingerprint
            || launch.lease_id != machine.lease
            || launch.argv != self.launch_arguments(machine, port)
        {
            return contradictory();
        }
        let serial = format!("emulator-{port}");
        match self.devices()?.get(&serial).map(String::as_str) {
            None => return Ok(None),
            Some("device") => {}
            Some(_) => {
                return refuse(
                    Code::CommandUnknown,
                    "The emulator is offline or unauthorized for adb.",
                )
            }
        }
        // The serial is only a port number. The AVD name shows whose emulator answers.
        let name = self.adb(&serial, &["emu", "avd", "name"], COMMAND)?;
        if name.lines().next().map(str::trim_end) != Some(&*machine.device_name()) {
            return refuse(Code::Ownership, "The serial belongs to another emulator.");
        }
        // The lease can have ended while adb answered.
        lease.require_access(storage, Some(launch))?;
        Ok(Some((serial, port)))
    }

    fn readiness(&self, machine: &Machine, storage: &Directory, launch: &Launch) -> Result<Report> {
        let binding = self.binding(machine);
        let lease = self.lease(machine, &binding);
        let found = self.examine(machine, &lease, storage, launch)?;
        lease.confirm(storage, launch, found, |detail| {
            report(Phase::Starting, detail)
        })
    }

    /// Ready means booted, owned, serving packages, a user build, cut off from the host's
    /// loopback services, and without a foreign adb port mapping.
    fn examine(
        &self,
        machine: &Machine,
        lease: &Lease,
        storage: &Directory,
        launch: &Launch,
    ) -> Result<Report> {
        let waiting = |detail: &str| Ok(report(Phase::Starting, detail));
        let (serial, port) = match self.endpoint(machine, lease.binding, storage, Some(launch)) {
            Ok(Some(found)) => found,
            Err(error) if error.code == Code::LeaseEnded => return Err(error),
            Err(error) => return waiting(&format!("Waiting for the emulator: {error}")),
            Ok(None) => return waiting("Waiting for the emulator to connect."),
        };
        // Nothing is sent to a device whose lease ended since the last answer.
        let adb = |args: &[&str]| {
            lease.require_access(storage, Some(launch))?;
            self.adb(&serial, args, COMMAND)
        };
        let property = |name: &str| adb(&["shell", "getprop", name]);
        let booted = || -> Result<Option<&str>> {
            if property("sys.boot_completed")? != "1" {
                return Ok(Some("Waiting for Android to finish booting."));
            }
            let packages = adb(&["shell", "pm", "path", "android"])?;
            Ok((!packages.starts_with("package:")).then_some("Waiting for the package manager."))
        };
        match booted() {
            Ok(None) => {}
            Ok(Some(detail)) => return waiting(detail),
            Err(_) => return waiting("Waiting for the emulator to answer."),
        }
        // A userdebug or eng guest can become root and act as adbd toward the shared adb
        // server without using the network.
        match property("ro.debuggable").as_deref() {
            Ok("0") => {}
            Ok("") | Err(_) => return waiting("Waiting for the build type."),
            Ok(_) => {
                return self.refuse_device(
                    lease,
                    storage,
                    launch,
                    "Leased Android images must be user builds; the device was fenced before use.",
                )
            }
        }
        let receipt: Option<IsolationReceipt> = storage.read(ISOLATION)?;
        if receipt.is_none_or(|receipt| receipt.boot_id != launch.boot_id) {
            lease.require_access(storage, Some(launch))?;
            match self.probe_isolation(&serial, port) {
                Ok((Verdict::Isolated, ports)) => storage.save(
                    ISOLATION,
                    &IsolationReceipt {
                        boot_id: launch.boot_id,
                        target: GUEST_HOST_ALIAS.into(),
                        ports,
                    },
                )?,
                Ok((Verdict::Reachable, _)) => return self.refuse_device(
                    lease,
                    storage,
                    launch,
                    "The guest reached a host loopback service; the device was fenced before use.",
                ),
                _ => return waiting("Waiting for a conclusive network isolation check."),
            }
        }
        // The probe covers the guest's network. A reverse mapping would give the guest a
        // path to the host through adb instead, at any time, so it is checked every time.
        let list = |direction: &str| adb(&[direction, "--list"]);
        let foreign = list("reverse").and_then(|reverse| {
            let forward = list("forward")?;
            foreign_mapping(&serial, &reverse, &forward)
                .ok_or_else(|| MobileError::new(Code::CommandUnknown, "Unreadable mappings."))
        });
        match foreign {
            Ok(false) => Ok(report(Phase::Ready, "The emulator is ready.")),
            Ok(true) => self.refuse_device(
                lease,
                storage,
                launch,
                "The device holds an adb port mapping that no lease created; the device was fenced.",
            ),
            Err(_) => waiting("Waiting for a conclusive adb port mapping check."),
        }
    }

    /// Fences a device that failed a check and keeps the reason with its launch.
    fn refuse_device(
        &self,
        lease: &Lease,
        storage: &Directory,
        launch: &Launch,
        detail: &str,
    ) -> Result<Report> {
        lease.fence()?;
        storage.save(
            REFUSED,
            &RefusedReceipt {
                boot_id: launch.boot_id,
                detail: detail.into(),
            },
        )?;
        Ok(fenced(Phase::Failed, detail))
    }

    /// Tries to reach the host from inside the guest. Isolated only when every port was
    /// refused with a recognized error and the host-side canary saw nothing.
    fn probe_isolation(&self, serial: &str, console: u16) -> Result<(Verdict, Vec<u16>)> {
        let canary = self.host.canary()?;
        let mut ports = vec![ADB_SERVER, console, console + 1];
        ports.extend(&self.config.isolation_ports);
        ports.push(canary.port());
        let mut seen = BTreeSet::new();
        ports.retain(|port| seen.insert(*port));
        let timeout = Duration::from_secs(10 + 4 * ports.len() as u64);
        let output = self.adb(serial, &["shell", &isolation_script(&ports)], timeout)?;
        let verdict = judge_isolation(&output, &ports, canary.connections());
        Ok((verdict, ports))
    }

    // Fencing and removal

    /// Applies a changed grant without waiting for the assignment's lock, so a long
    /// `reconcile` never delays a fence or a renewal. Call it whenever the grant changes.
    /// It never launches. `None` means that the device is not fenced. A fence is recorded
    /// whatever exists of the device, so it also ends a launch that is under way.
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
        // Without a supervisor record the launch is under way, or the host stopped around
        // it. `reconcile` settles the stop of that one.
        let settled = launch.refused || launch.stop_proven;
        if settled || storage.exists(lease::SUPERVISOR)? {
            if let Ok(_lock) = self.layout.lock(machine.machine_id) {
                if self.stopped(machine, &storage)? {
                    return Ok(Some(fenced(
                        Phase::Stopped,
                        "The emulator is proven stopped.",
                    )));
                }
            }
        }
        Ok(lease.refresh(&storage, grant, true)?.then(pending))
    }

    /// Fences the device and reports whether it is proven stopped. It needs neither a grant
    /// nor a configured device, so a withdrawn offer never strands a lease.
    pub fn stop(&self, machine: &Machine) -> Result<Report> {
        self.reconcile(machine, Desired::Stopped, &no_grant)
    }

    /// Removes the device's storage after its stop is proven. Repeat it with the same
    /// request until it succeeds; a repeated success is harmless.
    pub fn remove(&self, machine: &Machine, request: Uuid, ended: Ended) -> Result<()> {
        let binding = self.binding(machine);
        let closed = self.lease(machine, &binding).fence();
        let _lock = self.layout.lock(machine.machine_id)?;
        let removal = self.removal(machine, &binding);
        let dispose = &|_: &Directory| Ok(());
        if removal.resume(request, dispose)? {
            return Ok(());
        }
        closed?;
        let storage =
            match self.layout.find(&binding)? {
                Stored::Never(storage) => {
                    // At most an empty directory is left from an interrupted creation.
                    // Nothing validated a registration, so there must be none.
                    return removal.remove(request, ended, storage.as_ref(), None, dispose);
                }
                Stored::Missing => return refuse(
                    Code::StorageMissing,
                    "The device's storage is gone without a removal; its stop cannot be proven.",
                ),
                Stored::Present(storage) => storage,
            };
        if !self.stopped(machine, &storage)? {
            return refuse(
                Code::StopUnconfirmed,
                "The emulator is not proven stopped; nothing was removed.",
            );
        }
        let registration = self.confirm_avd(machine, &binding, &storage)?;
        removal.remove(
            request,
            ended,
            Some(&storage),
            registration.as_ref(),
            dispose,
        )
    }

    /// Everything that is about to be deleted must be what this assignment created. The AVD
    /// is looked at in the checked storage and the registration in the checked AVD home. The
    /// removal gets that AVD home and the identity of the registration that was read, so it
    /// deletes only that file.
    fn confirm_avd(
        &self,
        machine: &Machine,
        binding: &Binding,
        storage: &Directory,
    ) -> Result<Option<HeldRegistration>> {
        let foreign = || {
            refuse(
                Code::Ownership,
                "The virtual device is not this assignment's.",
            )
        };
        let name = machine.device_name();
        let found = inspect_at(&storage.file, AVD)?;
        let registration = self.registration(machine);
        let registrations = root_directory(&registration.directory, false)?;
        let registered = match &registrations {
            Some(directory) => exists_at(directory, &registration.name)?,
            None => false,
        };
        let matches = |file: &str| -> Result<Option<bool>> {
            Ok(storage
                .read::<Creation>(file)?
                .map(|receipt| receipt.name == name && receipt.fingerprint == binding.fingerprint))
        };
        let (started, created) = (matches(CREATE_STARTED)?, matches(CREATED)?);
        if started == Some(false)
            || created == Some(false)
            || found
                .as_ref()
                .is_some_and(|found| !FileType::from_raw_mode(found.st_mode).is_dir())
            || started.is_none() && (created.is_some() || found.is_some() || registered)
        {
            return foreign();
        }
        if self.creating(machine, storage)? {
            return refuse(
                Code::StopUnconfirmed,
                "The virtual device's creation may still be running; nothing was removed.",
            );
        }
        let Some(directory) = registrations else {
            return Ok(None);
        };
        if !registered {
            return Ok(Some(HeldRegistration {
                directory,
                identity: None,
            }));
        }
        let (identity, text) =
            read_identified_at(&directory, &registration.name, 65_536).map_err(|_| {
                MobileError::new(
                    Code::Ownership,
                    "The virtual device's registration is unreadable.",
                )
            })?;
        let text = String::from_utf8_lossy(&text);
        let own = format!("path={}", storage.path.join(AVD).display());
        let mut paths = text.lines().filter(|line| line.starts_with("path="));
        let first = paths.next();
        // An interrupted creation may have left a registration without a path.
        if paths.next().is_some()
            || first.is_some_and(|line| line != own)
            || first.is_none() && created.is_some()
        {
            return foreign();
        }
        Ok(Some(HeldRegistration {
            directory,
            identity: Some(identity),
        }))
    }

    /// Drops the records of a finished removal, its fence included. Call it only when
    /// nothing can ask for this device any more; until then a replay is recognized.
    pub fn forget(&self, machine: &Machine) -> Result<()> {
        let _lock = self.layout.lock(machine.machine_id)?;
        let binding = self.binding(machine);
        self.removal(machine, &binding).forget()
    }
}

pub(crate) const WORKING: &str =
    "The lease is fenced; another operation on this device is still finishing.";
pub(crate) const PENDING: &str = "Access is fenced; the supervisor's stop proof is pending.";

/// For a stop, which is the caller's own decision and needs no grant.
pub(crate) fn no_grant() -> Grant {
    Grant {
        lease: Uuid::nil(),
        revision: 0,
        remaining_seconds: 0.0,
        fenced: true,
    }
}

/// The answer for a device whose removal has started.
pub(crate) fn removed<D: Device>(desired: Desired) -> Result<Report> {
    match desired {
        Desired::Stopped => Ok(Report::fenced::<D>(
            Phase::Stopped,
            "The device is being removed.",
        )),
        Desired::Running => lease::ended("The device was removed and never starts again."),
    }
}

/// Interprets a finished tool run as trimmed text.
pub(crate) fn text_output(
    result: std::result::Result<crate::CommandOutput, RunFailure>,
) -> Result<String> {
    match result {
        Ok(output) if output.status == Some(0) => {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        }
        Err(RunFailure::NotStarted) => {
            refuse(Code::ToolUnavailable, "A device tool could not be started.")
        }
        _ => refuse(
            Code::CommandUnknown,
            "A device command failed or timed out; its effects may be uncertain.",
        ),
    }
}

/// Whether adb lists a port mapping on this device that no lease created. No lease creates
/// any today, so every mapping is foreign; port tunnels will have to name their own here.
/// `None` when a list cannot be read, which proves nothing.
pub fn foreign_mapping(serial: &str, reverse: &str, forward: &str) -> Option<bool> {
    let entries = |text: &str, of: Option<&str>| -> Option<usize> {
        let mut count = 0;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            // `forward --list` covers every device of the adb server; others are not judged.
            if of.is_some_and(|serial| parts[0] != serial) {
                continue;
            }
            if parts.len() != 3 {
                return None;
            }
            count += 1;
        }
        Some(count)
    };
    Some(entries(reverse, None)? + entries(forward, Some(serial))? > 0)
}

const PROBE: &str = "canaveral-isolation";

fn isolation_script(ports: &[u16]) -> String {
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    format!(
        "command -v nc >/dev/null 2>&1 || {{ echo {PROBE}-unavailable; exit 0; }}; \
         for p in {}; do r=$( (echo | timeout 3 nc {GUEST_HOST_ALIAS} $p >/dev/null) 2>&1 ); \
         echo \"{PROBE} $p $? $r\"; done; echo {PROBE}-done",
        ports.join(" ")
    )
}

fn judge_isolation(output: &str, ports: &[u16], canary_connections: usize) -> Verdict {
    let mut results: BTreeMap<u16, (&str, String)> = BTreeMap::new();
    let mut done = false;
    for line in output.lines().map(str::trim) {
        done |= line == format!("{PROBE}-done");
        let mut parts = line.splitn(4, ' ');
        if parts.next() != Some(PROBE) {
            continue;
        }
        if let (Some(Ok(port)), Some(status)) = (parts.next().map(str::parse), parts.next()) {
            let reason = parts.next().unwrap_or("").to_ascii_lowercase();
            if status == "0" {
                return Verdict::Reachable;
            }
            results.insert(port, (status, reason));
        }
    }
    if canary_connections > 0 {
        return Verdict::Reachable;
    }
    let refused = |port: &u16| {
        results.get(port).is_some_and(|(status, reason)| {
            *status == "1"
                && ["refused", "unreachable", "no route", "timed out"]
                    .iter()
                    .any(|known| reason.contains(known))
        })
    };
    if done && ports.iter().all(refused) {
        Verdict::Isolated
    } else {
        Verdict::Inconclusive
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolation_needs_a_recognized_refusal_on_every_port() {
        let refused = "canaveral-isolation 5037 1 nc: connect: Connection refused\n\
                       canaveral-isolation 5554 1 nc: connect: Network is unreachable\n\
                       canaveral-isolation-done\n";
        let ports = [5037, 5554];
        assert_eq!(judge_isolation(refused, &ports, 0), Verdict::Isolated);
        // The guest's answer does not matter once the host saw a connection.
        assert_eq!(judge_isolation(refused, &ports, 1), Verdict::Reachable);
        assert_eq!(
            judge_isolation(refused, &[5037, 5554, 8443], 0),
            Verdict::Inconclusive
        );
        assert_eq!(
            judge_isolation("canaveral-isolation 5037 0 \n", &ports, 0),
            Verdict::Reachable
        );
        for unclear in [
            "",
            "canaveral-isolation-unavailable",
            "canaveral-isolation 5037 1 nc: connect: Connection refused",
            "canaveral-isolation 5037 1 \ncanaveral-isolation-done",
            "canaveral-isolation 5037 124 \ncanaveral-isolation-done",
            "canaveral-isolation 5037 1 nc: bad option\ncanaveral-isolation-done",
            "canaveral-isolation x 1 refused\ncanaveral-isolation-done",
        ] {
            assert_eq!(
                judge_isolation(unclear, &[5037], 0),
                Verdict::Inconclusive,
                "{unclear}"
            );
        }
    }

    #[test]
    fn the_probe_names_every_port_once() {
        let script = isolation_script(&[5037, 5554]);
        assert!(script.contains("for p in 5037 5554;"));
        assert!(script.contains("nc 10.0.2.2 $p"));
    }

    #[test]
    fn every_mapping_on_this_device_is_foreign() {
        let serial = "emulator-5554";
        assert_eq!(foreign_mapping(serial, "", "\n"), Some(false));
        let other = "emulator-5556 tcp:1 tcp:2\nbroken";
        assert_eq!(foreign_mapping(serial, "", other), Some(false));
        let reverse = "host-19 tcp:8081 tcp:8081";
        assert_eq!(foreign_mapping(serial, reverse, ""), Some(true));
        let forward = "emulator-5554 tcp:9000 tcp:8081";
        assert_eq!(foreign_mapping(serial, "", forward), Some(true));
        assert_eq!(foreign_mapping(serial, "error: closed", ""), None);
        assert_eq!(foreign_mapping(serial, "", "emulator-5554 tcp:1"), None);
    }
}
