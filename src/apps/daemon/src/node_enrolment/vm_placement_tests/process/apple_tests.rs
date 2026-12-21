//! The Apple driver on the supervisor-process harness (see
//! [`super::exercise`], entered by the ignored test in `process_tests.rs`, and
//! the pre-acknowledgement harness's `pre_ack::exercise`, entered by
//! the ignored cases in `pre_ack_tests.rs`, `extension_tests.rs` and
//! `restart_tests.rs`): one real, pre-signed Apple helper and one pre-staged,
//! pinned Linux guest, started by an operator who opted in. Every case runs
//! `Guest::setup` in its own supervisor process, so each one re-checks the
//! opt-in, the unprivileged user, the architecture and every pinned digest,
//! and starts from a fresh driver root under `Guest::scratch_parent`.
//!
//! The run takes the harness's own path: Control enrols the host and signs the
//! first lease, the supervisor launches the protected generation, and a later,
//! fresh ordinary renewal crosses the real Control mTLS listener into the
//! protected [`DriverBinding`]. Only the renewal makes the rest possible. The
//! first lease ends while the guest is still running, so a guest vsock echo
//! after `first.due` through the helper's relay shows the same VM, the same
//! generation and the same helper beyond the original lease. The harness then
//! withholds every supervisor tick. The helper's own framework stop must
//! write its proof for exactly this generation and helper at or after the
//! renewed deadline, and the observation must come within its completion
//! bound. Nothing here asks the supervisor to stop the guest.
//!
//! The maintenance cases reuse the same guest. A window the maintenance path
//! must outlive, the ordinary lease or an installed extension, is checked by
//! `Guest::live_beyond`: after its completion bound and before the next
//! deadline, a guest vsock echo through the helper's relay and the scoped
//! `Running` observation, with the helper recorded before the renewal. The
//! helper's framework stop then has to come at the deadline that is actually
//! armed (`Guest::halt_at`). An offer that never activates keeps the
//! ordinary lease and is checked as a plain expiry
//! (`Guest::after_disconnect`): the guest answers past the first lease, and
//! the framework stop comes at the renewed deadline, never at the prepared
//! deadline that was never installed. Each phase writes its fixed boot-clock
//! observations to standard error as an `APPLE_MAINTENANCE` or `APPLE_RENEWAL`
//! line.
//!
//! Inputs follow `tools/lab/apple-rehearsal.rs`: the same artifacts (`base.raw`,
//! `raw.sha256`, `kernel`, `rehearsal-initrd`), the same guest command line,
//! machine size, serial readiness test and timeouts, no network, and no
//! privilege. The test signs nothing, builds nothing and runs no power event.
//! The harness owns the driver root, a private temporary directory, and
//! removes it after the driver lists no instance. Nothing else is created.

use super::*;
use canaveral_supervisor::{Deadline, Instant as BootInstant};
use canaveral_vm::{
    apple::{AppleDriver, NativeBackend},
    RunRef,
};
use std::{
    cell::Cell,
    env, fs,
    io::{self, Read, Write},
    net::Shutdown,
    path::PathBuf,
    sync::mpsc,
    thread,
};

/// The rehearsal's guest command line with its vsock echo hook.
const COMMAND_LINE: &str = "root=LABEL=cloudimg-rootfs ro console=hvc0 rdinit=/cvl-lab-init";
/// The rehearsal waits this long after resume for the guest to be ready.
const READY_LIMIT: Duration = Duration::from_secs(24);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// The rehearsal's vsock exchange: retry for four seconds with 350 ms socket
/// timeouts, and give up on the whole exchange after five.
const ECHO_RETRY: Duration = Duration::from_secs(4);
const ECHO_IO: Duration = Duration::from_millis(350);
const ECHO_LIMIT: Duration = Duration::from_secs(5);
/// Time the renewed lease must leave after the first one ends, for one echo
/// with all its retries. Renewal must be late enough to guarantee this.
const AFTER_FIRST: Duration = Duration::from_secs(12);
/// Time to keep clear of the first deadline when sending the renewal.
const RENEWAL_MARGIN: Duration = Duration::from_secs(5);
/// The guest echo server holds a connection whose first byte is `H` open.
/// Each payload is 19 bytes, like the rehearsal's, and avoids that byte.
const BEFORE: &[u8; 19] = b"cvl-before-renewal\n";
const BEYOND: &[u8; 19] = b"cvl-after-lease-end";
/// The echo past a whole window the run must outlive: the ordinary lease or an
/// installed extension, completion bound included.
const PAST_WINDOW: &[u8; 19] = b"cvl-past-the-window";

pub(super) struct Apple {
    clock: BootClock,
    root: PathBuf,
    /// The helper recorded for the run before its renewal.
    helper: Cell<Option<u32>>,
    /// How many windows `Guest::live_beyond` has passed, for the log.
    windows: Cell<u32>,
}

/// The stop proof the helper writes for its own generation.
#[derive(Deserialize)]
struct StopProof {
    generation: Uuid,
    helper_pid: i32,
}

impl Guest for Apple {
    // Match AppleDriver's three-second stop bound in this fixture only.
    const COMPLETION_HOST_NS: u64 = 3_000_000_000;

    type Backend = AppleDriver<NativeBackend>;

    fn scratch_parent() -> PathBuf {
        env::var_os("CNV_APPLE_DRIVER_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/tmp".into())
    }

    fn move_media() -> Option<[u8; 32]> {
        let marker = env::var("CNV_APPLE_MOVE_MARKER").expect("set CNV_APPLE_MOVE_MARKER");
        assert!(marker
            .strip_prefix("CANAVERAL_PHASE1_BOOT_")
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())));
        Some(handoff::media_identity(
            verified_media(&required_path("CNV_APPLE_ARTIFACTS"), true),
            env::consts::ARCH,
            COMMAND_LINE,
            &marker,
        ))
    }

    fn setup(root: &Path, installation: Uuid) -> (Self, Self::Backend, VmSpec) {
        assert_eq!(
            env::var("CNV_APPLE_DRIVER_RENEWAL").as_deref(),
            Ok("1"),
            "set CNV_APPLE_DRIVER_RENEWAL=1 to opt in to a real Apple VM"
        );
        assert!(
            !rustix::process::getuid().is_root() && !rustix::process::geteuid().is_root(),
            "run the native Apple test as an unprivileged user"
        );
        assert_eq!(
            env::consts::ARCH,
            "aarch64",
            "the guest media are arm64 Linux"
        );
        let artifacts = required_path("CNV_APPLE_ARTIFACTS");
        let helper = required_path("CNV_APPLE_HELPER");
        assert!(
            fs::metadata(&helper).unwrap().is_file(),
            "CNV_APPLE_HELPER must be the pre-signed helper binary"
        );
        let [base, ..] = verified_media(&artifacts, false);
        let backend = NativeBackend::new(helper).expect("configure the Apple helper");
        let driver = AppleDriver::new(root.to_path_buf(), installation, backend)
            .expect("configure the Apple driver");
        let probe = driver.probe().expect("probe Apple virtualization");
        assert!(
            probe.accelerator_present && probe.architectures.contains(&Architecture::Aarch64),
            "Apple virtualization support unavailable"
        );
        let spec = VmSpec {
            architecture: Architecture::Aarch64,
            vcpus: 2,
            memory_mib: 2048,
            disk: BootDisk {
                base: artifacts.join("base.raw"),
                sha256: base,
            },
            boot: Boot::Kernel {
                kernel: artifacts.join("kernel"),
                initrd: Some(artifacts.join("rehearsal-initrd")),
                command_line: COMMAND_LINE.to_owned(),
            },
            network: Network::None,
            serial_log: true,
            agent_channel: true,
            additional_devices: Vec::new(),
        };
        (
            Self {
                clock: BootClock::open().expect("open the macOS boot clock"),
                root: root.to_path_buf(),
                helper: Cell::new(None),
                windows: Cell::new(0),
            },
            driver,
            spec,
        )
    }

    fn before_renewal(&self, driver: &Self::Backend, run: &RunRef, first: Deadline) -> Option<u64> {
        assert!(self.now() < first.due, "initial lease already expired");
        let prepared = driver
            .list()
            .expect("list the prepared Apple instance")
            .into_iter()
            .find(|prepared| prepared.instance == run.instance)
            .expect("find the exact prepared Apple instance");
        let serial = prepared.serial_log.expect("the instance has a serial log");
        let agent = prepared
            .agent_socket
            .expect("the instance has an agent socket");
        let pid = self.helper_pid(run);
        self.helper.set(Some(pid));

        // The rehearsal's readiness: the root mounted and userspace up.
        let marker = env::var("CNV_APPLE_MOVE_MARKER").ok();
        let limit = BootInstant(self.now().0 + READY_LIMIT.as_nanos() as u64);
        let ready = loop {
            let now = self.now();
            assert!(now < limit, "guest not ready within the rehearsal limit");
            let log = fs::read(&serial).expect("read the Apple serial log");
            if ready(&log)
                && marker
                    .as_ref()
                    .is_none_or(|m| handoff::has_line(&log, m.as_bytes()))
            {
                break now;
            }
            thread::sleep(POLL_INTERVAL);
        };
        // A first echo, inside the first lease, proves the relay and the guest.
        exchange(&agent, BEFORE);
        // Renew late enough that the renewed lease outlasts the first by a
        // whole echo, and early enough that the exchange finishes before the
        // first lease ends.
        let earliest = first.sent.0 + AFTER_FIRST.as_nanos() as u64;
        loop {
            let now = self.now();
            assert!(
                now.0 + RENEWAL_MARGIN.as_nanos() as u64 <= first.due.0,
                "initial lease is too short for a renewal that outlasts it by an echo"
            );
            if now.0 >= earliest {
                break;
            }
            thread::sleep(POLL_INTERVAL.min(Duration::from_nanos(earliest - now.0)));
        }
        Some(ready.0)
    }

    fn after_disconnect(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl FnOnce() -> Observation,
    ) -> Option<NativeHalt> {
        assert!(
            renewed.due.0 >= first.due.0 + AFTER_FIRST.as_nanos() as u64,
            "the renewal does not outlast the first lease by an echo"
        );
        let agent = Self::agent_socket(driver, run);
        self.wait_past(first.due, renewed.due);
        let before = self.now();
        assert!(before > first.due && before < renewed.due);
        // Only a live guest answers: the first lease is over.
        exchange(&agent, BEYOND);
        let echoed = self.now();
        assert!(
            echoed > first.due && echoed < renewed.due,
            "the echo fell outside the renewed lease past the first"
        );
        // The token-scoped handle names the same generation, still running.
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        let running = self.now();
        assert!(running < renewed.due, "observation crossed renewal expiry");
        assert_eq!(
            self.helper_pid(run),
            self.helper.get().unwrap(),
            "the helper changed across the renewal"
        );
        let (proof, stopped) = self.framework_stop(driver, run, renewed);
        eprintln!(
            "APPLE_RENEWAL first_due_ns={} renewed_due_ns={} echo_ns={} proof_seen_ns={} complete_by_ns={} stopped_seen_ns={}",
            first.due.0, renewed.due.0, echoed.0, proof.0, renewed.complete_by.0, stopped.0
        );
        Some(NativeHalt {
            running_ns: running.0,
            halt_record_ns: proof.0,
            stopped_ns: stopped.0,
        })
    }

    fn after_extension(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        ordinary: Deadline,
        extended: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        eprintln!(
            "APPLE_MAINTENANCE phase=extension generation={} ordinary_due_ns={} ordinary_complete_by_ns={} extended_due_ns={} extended_complete_by_ns={}",
            run.generation,
            ordinary.due.0,
            ordinary.complete_by.0,
            extended.due.0,
            extended.complete_by.0
        );
        let running = self.live_beyond(driver, run, ordinary, extended, observe)?;
        self.halt_at(driver, run, extended, Some(running), || unreachable!())
    }

    /// Past `window`'s completion bound and before `before.due`: the guest
    /// answers a vsock echo through the helper's relay, the token-scoped handle
    /// reports the same generation `Running`, and the helper is still the one
    /// recorded before the renewal. The supervisor sends no tick meanwhile.
    fn live_beyond(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        window: Deadline,
        before: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<u64> {
        assert!(
            before.due > window.complete_by,
            "the later deadline does not pass the completion bound"
        );
        assert!(self.now() < window.due, "the window already expired");
        let agent = Self::agent_socket(driver, run);
        let ordinal = self.windows.get() + 1;
        self.windows.set(ordinal);
        self.wait_past(window.complete_by, before.due);
        // Only a live guest answers, and the window it outlived is over.
        exchange(&agent, PAST_WINDOW);
        let echoed = self.now();
        assert!(
            echoed > window.complete_by && echoed < before.due,
            "the echo fell outside the later window"
        );
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        let running = self.now();
        assert!(
            running > window.complete_by && running < before.due,
            "status observation fell outside the later window"
        );
        let helper = self.helper_pid(run);
        assert_eq!(
            Some(helper),
            self.helper.get(),
            "the helper changed before the later window"
        );
        eprintln!(
            "APPLE_MAINTENANCE phase=live window={ordinal} generation={} helper_pid={helper} window_due_ns={} window_complete_by_ns={} later_due_ns={} echo_ns={} running_ns={}",
            run.generation, window.due.0, window.complete_by.0, before.due.0, echoed.0, running.0
        );
        Some(running.0)
    }

    fn halt_at(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        armed: Deadline,
        running: Option<u64>,
        _: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        let running = running.expect("a native run has a live observation");
        let (proof, stopped) = self.framework_stop(driver, run, armed);
        eprintln!(
            "APPLE_MAINTENANCE phase=halt generation={} helper_pid={} running_ns={running} armed_due_ns={} complete_by_ns={} proof_seen_ns={} stopped_seen_ns={}",
            run.generation,
            self.helper.get().expect("the helper was recorded"),
            armed.due.0,
            armed.complete_by.0,
            proof.0,
            stopped.0
        );
        Some(NativeHalt {
            running_ns: running,
            halt_record_ns: proof.0,
            stopped_ns: stopped.0,
        })
    }
}

impl Apple {
    fn now(&self) -> BootInstant {
        self.clock
            .sample_non_decreasing()
            .expect("sample the macOS boot clock")
            .1
    }

    /// The helper's relay to the guest's vsock echo server, for exactly this
    /// prepared instance.
    fn agent_socket(driver: &AppleDriver<NativeBackend>, run: &RunRef) -> PathBuf {
        driver
            .list()
            .expect("list the Apple instance")
            .into_iter()
            .find(|prepared| prepared.instance == run.instance)
            .and_then(|prepared| prepared.agent_socket)
            .expect("the instance has an agent socket")
    }

    fn directory(&self, run: &RunRef) -> PathBuf {
        self.root.join(run.instance.id.to_string())
    }

    /// The helper recorded for exactly this generation.
    fn helper_pid(&self, run: &RunRef) -> u32 {
        let record = fs::read(self.directory(run).join("helper-process.json"))
            .expect("read the helper process record");
        let (generation, helper): (Uuid, serde_json::Value) =
            serde_json::from_slice(&record).expect("parse the helper process record");
        assert_eq!(
            generation, run.generation,
            "helper record belongs to another generation"
        );
        helper["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .expect("the helper record names a pid")
    }

    /// Wait until the boot clock passes `after`, never reaching `limit`.
    fn wait_past(&self, after: BootInstant, limit: BootInstant) {
        loop {
            let now = self.now();
            assert!(now < limit, "missed live observation window");
            if now > after {
                return;
            }
            thread::sleep(POLL_INTERVAL.min(Duration::from_nanos(after.0 - now.0)));
        }
    }

    /// Wait for the helper's framework stop proof of `run`, from the armed
    /// deadline to its completion bound, validate it against the generation
    /// and the helper recorded before the renewal, and observe `Stopped`.
    /// Both times are observations. The file carries no boot timestamp,
    /// so a stop just before the deadline can fall between polls.
    fn framework_stop(
        &self,
        driver: &AppleDriver<NativeBackend>,
        run: &RunRef,
        armed: Deadline,
    ) -> (BootInstant, BootInstant) {
        let pid = self.helper.get().expect("the helper was recorded");
        let path = self
            .directory(run)
            .join(format!("framework-stopped-{}.json", run.generation));
        let proof = loop {
            let now = self.now();
            assert!(
                now <= armed.complete_by,
                "framework stop proof missed the completion bound"
            );
            // A proof that is not yet whole is retried until the bound.
            if let Some(stopped) = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<StopProof>(&bytes).ok())
            {
                let seen = self.now();
                assert!(
                    seen <= armed.complete_by,
                    "framework stop proof missed the completion bound"
                );
                assert_eq!(
                    stopped.generation, run.generation,
                    "framework stop proof belongs to another generation"
                );
                assert_eq!(
                    u32::try_from(stopped.helper_pid).ok(),
                    Some(pid),
                    "framework stop proof belongs to another helper"
                );
                assert!(
                    seen >= armed.due,
                    "framework stop proof observed before the armed deadline"
                );
                break seen;
            }
            thread::sleep(POLL_INTERVAL.min(Duration::from_nanos(
                armed.complete_by.0.saturating_sub(now.0).max(1),
            )));
        };
        let observation = driver
            .observe(&run.instance)
            .expect("observe the stopped Apple instance");
        let stopped = self.now();
        assert!(
            stopped <= armed.complete_by,
            "driver observed Stopped after the completion bound"
        );
        assert_eq!(
            observation,
            Observation::new(VmState::Stopped, Some(run.generation))
        );
        (proof, stopped)
    }
}

/// The rehearsal's readiness test over the serial log, in order: the root is
/// mounted, then systemd reports system mode or the lab marker appears.
fn ready(serial: &[u8]) -> bool {
    let mut mounted = false;
    for line in String::from_utf8_lossy(serial).lines() {
        if line.contains("EXT4-fs (vda1): mounted filesystem") {
            mounted = true;
        }
        if mounted
            && (line
                .split_once("systemd[1]: systemd ")
                .is_some_and(|(_, rest)| rest.contains(" running in system mode"))
                || line.contains("CANAVERAL_LAB_GUEST_READY"))
        {
            return true;
        }
    }
    false
}

/// One echo through the helper's vsock relay, as in the rehearsal: retried
/// for four seconds, 350 ms per socket operation and five seconds in all.
/// Connecting to a full backlog can block, so it runs on its own thread.
fn exchange(path: &Path, payload: &'static [u8; 19]) {
    let path = path.to_owned();
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let end = std::time::Instant::now() + ECHO_RETRY;
        let result = loop {
            match probe(&path, payload) {
                Ok(()) => break Ok(()),
                Err(error) if std::time::Instant::now() >= end => break Err(error),
                Err(_) => thread::sleep(POLL_INTERVAL),
            }
        };
        let _ = send.send(result);
    });
    receive
        .recv_timeout(ECHO_LIMIT)
        .expect("vsock echo timed out")
        .expect("vsock echo failed");
}

fn probe(path: &Path, payload: &[u8; 19]) -> io::Result<()> {
    let mut socket = std::os::unix::net::UnixStream::connect(path)?;
    socket.set_read_timeout(Some(ECHO_IO))?;
    socket.set_write_timeout(Some(ECHO_IO))?;
    socket.write_all(payload)?;
    socket.shutdown(Shutdown::Write)?;
    let mut echoed = [0; 19];
    socket.read_exact(&mut echoed)?;
    if &echoed != payload {
        return Err(io::Error::other("guest replied with different bytes"));
    }
    Ok(())
}

fn verified_media(artifacts: &Path, for_move: bool) -> [[u8; 32]; 3] {
    // Every digest is the operator's pin: the staged files must match it.
    let base = pinned_digest("CNV_APPLE_BASE_SHA256");
    let staged = fs::read_to_string(artifacts.join("raw.sha256")).expect("read raw.sha256");
    assert_eq!(
        staged.get(..64).map(str::to_ascii_lowercase),
        Some(hex(&base)),
        "raw.sha256 does not match CNV_APPLE_BASE_SHA256"
    );
    [
        ("CNV_APPLE_BASE_SHA256", "base.raw"),
        ("CNV_APPLE_KERNEL_SHA256", "kernel"),
        ("CNV_APPLE_INITRD_SHA256", "rehearsal-initrd"),
    ]
    .map(|(name, file)| {
        let path = artifacts.join(file);
        let meta = fs::symlink_metadata(&path).unwrap();
        assert!(meta.is_file());
        if for_move {
            assert!(meta.permissions().readonly());
            assert!((1..=256 * 1024 * 1024).contains(&meta.len()));
        }
        let mut reader = fs::File::open(path).unwrap();
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            let count = reader.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        let pinned = pinned_digest(name);
        assert_eq!(digest.finish().as_ref(), pinned, "{file} is not pinned");
        pinned
    })
}

fn required_path(name: &str) -> PathBuf {
    let path = PathBuf::from(env::var_os(name).unwrap_or_else(|| panic!("set {name}")));
    assert!(path.is_absolute(), "{name} must be an absolute path");
    path
}

fn pinned_digest(name: &str) -> [u8; 32] {
    let digest = env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    assert!(
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{name} must contain 64 hex digits"
    );
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16).unwrap();
    }
    bytes
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
