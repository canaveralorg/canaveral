#![cfg(target_os = "linux")]

use super::*;
use canaveral_supervisor::{Deadline, Instant as BootInstant};
use canaveral_vm::{
    qemu::{Config, QemuDriver},
    Limits, RunRef,
};
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    thread,
};

const SERIAL_LIMIT: u64 = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) type Kvm = NativeGuest<false>;

pub(super) struct NativeGuest<const ROUTED: bool> {
    clock: BootClock,
    marker: String,
}

impl<const ROUTED: bool> Guest for NativeGuest<ROUTED> {
    type Backend = QemuDriver;

    fn move_media() -> Option<[u8; 32]> {
        // Hash the actual inputs before either owner is given work. The
        // launcher keeps them immutable for the duration of both boots.
        let mut identity = ring::digest::Context::new(&ring::digest::SHA256);
        identity.update(b"canaveral-vm-move-v1\0");
        for name in ["CNV_QEMU_BASE", "CNV_QEMU_KERNEL", "CNV_QEMU_INITRD"] {
            let path = required_path(name);
            assert_eq!(path.canonicalize().unwrap(), path);
            let mut file = fs::File::open(&path).unwrap();
            assert!(
                rustix::fs::fstatvfs(&file)
                    .unwrap()
                    .f_flag
                    .contains(rustix::fs::StatVfsMountFlags::RDONLY),
                "mount the move inputs read-only before starting the supervisor"
            );
            let meta = file.metadata().unwrap();
            assert!(meta.is_file() && meta.permissions().readonly());
            assert!((1..=256 * 1024 * 1024).contains(&meta.len()));
            let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
            let mut buffer = vec![0; 65536];
            let mut remaining = meta.len();
            while remaining > 0 {
                let take = buffer.len().min(remaining as usize);
                file.read_exact(&mut buffer[..take]).unwrap();
                hash.update(&buffer[..take]);
                remaining -= take as u64;
            }
            assert_eq!(file.read(&mut buffer[..1]).unwrap(), 0);
            identity.update(hash.finish().as_ref());
        }
        for item in [
            env::consts::ARCH.to_owned(),
            env::var("CNV_QEMU_CMDLINE").unwrap(),
            env::var("CNV_QEMU_SERIAL_MARKER").unwrap(),
        ] {
            identity.update(ring::digest::digest(&ring::digest::SHA256, item.as_bytes()).as_ref());
        }
        Some(identity.finish().as_ref().try_into().unwrap())
    }

    fn setup(root: &Path, installation: Uuid) -> (Self, Self::Backend, VmSpec) {
        assert!(
            !rustix::process::getuid().is_root() && !rustix::process::geteuid().is_root(),
            "run the native KVM test as an unprivileged user with access to /dev/kvm"
        );
        let marker = env::var("CNV_QEMU_SERIAL_MARKER").expect("set CNV_QEMU_SERIAL_MARKER");
        assert!(
            marker
                .strip_prefix("CANAVERAL_PHASE1_BOOT_")
                .is_some_and(|digest| digest.len() == 64
                    && digest.bytes().all(|byte| byte.is_ascii_hexdigit())),
            "expected a phase 1 boot marker with a SHA-256 digest"
        );
        let architecture = match env::consts::ARCH {
            "x86_64" => Architecture::X86_64,
            "aarch64" => Architecture::Aarch64,
            _ => panic!("unsupported Linux test architecture"),
        };
        let checksum = base_checksum();
        let spec = VmSpec {
            architecture,
            vcpus: 1,
            memory_mib: 1024,
            disk: BootDisk {
                base: required_path("CNV_QEMU_BASE"),
                sha256: checksum,
            },
            boot: Boot::Kernel {
                kernel: required_path("CNV_QEMU_KERNEL"),
                initrd: Some(required_path("CNV_QEMU_INITRD")),
                command_line: env::var("CNV_QEMU_CMDLINE").expect("set CNV_QEMU_CMDLINE"),
            },
            network: if ROUTED {
                Network::NamedAttachment("cvl-probe".to_owned())
            } else {
                Network::None
            },
            serial_log: true,
            agent_channel: true,
            additional_devices: Vec::new(),
        };
        let driver = QemuDriver::new(Config {
            installation,
            root: root.to_path_buf(),
            qemu_system: required_path("CNV_QEMU_SYSTEM"),
            qemu_img: required_path("CNV_QEMU_IMG"),
            helper: required_path("CNV_QEMU_HELPER"),
            firmware: None,
            cgroup_subtree: env::var_os("CNV_QEMU_CGROUP")
                .map(|path| absolute_path("CNV_QEMU_CGROUP", path.into())),
            limits: Limits {
                vcpus: 2,
                memory_mib: 2048,
            },
        })
        .expect("configure the native QEMU driver")
        .with_unscoped_fixture();
        let probe = driver.probe().expect("probe native QEMU");
        assert!(probe.accelerator_present, "the current user needs /dev/kvm");
        assert!(probe.architectures.contains(&architecture));
        (
            Self {
                clock: BootClock::open().expect("open Linux boot clock"),
                marker,
            },
            driver,
            spec,
        )
    }

    fn before_renewal(&self, driver: &Self::Backend, run: &RunRef, first: Deadline) -> Option<u64> {
        let earliest_renewal = BootInstant(
            first
                .sent
                .0
                .checked_add(12_000_000_000)
                .expect("compute earliest renewal time"),
        );
        assert!(earliest_renewal < first.due, "initial lease is too short");
        assert!(self.now() < first.due, "initial lease already expired");
        let serial = driver
            .list()
            .expect("list the prepared QEMU instance")
            .into_iter()
            .find(|prepared| prepared.instance == run.instance)
            .expect("find the exact prepared QEMU instance")
            .serial_log
            .expect("prepared QEMU instance must have a serial log");
        let boot_limit = BootInstant(first.sent.0.checked_add(30_000_000_000).unwrap());

        // The fresh driver root and newly prepared instance give this run an empty log.
        let observed = loop {
            let bytes = read_serial(&serial);
            let now = self.now();
            assert!(
                now < boot_limit,
                "no complete boot marker within 30 seconds"
            );
            if has_line(&bytes, self.marker.as_bytes()) {
                break now;
            }
            poll_pause(now, boot_limit);
        };
        eprintln!(
            "QEMU run {} boot marker observed at boot-clock {} ns (first due {} ns)",
            run.generation, observed.0, first.due.0
        );

        loop {
            let now = self.now();
            assert!(
                now < first.due,
                "initial lease expired while waiting to renew"
            );
            if now >= earliest_renewal {
                break;
            }
            poll_pause(now, earliest_renewal);
        }
        Some(observed.0)
    }

    fn after_disconnect(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        first: Deadline,
        renewed: Deadline,
        observe: impl FnOnce() -> Observation,
    ) -> Option<NativeHalt> {
        loop {
            let now = self.now();
            assert!(now < renewed.due, "missed live observation window");
            if now > first.due {
                break;
            }
            poll_pause(now, first.due);
        }
        // A buffered serial heartbeat can be written after its generation
        // stopped. Query status through the token-scoped QMP driver instead.
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        let running = self.now();
        assert!(
            running < renewed.due,
            "status observation crossed renewal expiry"
        );
        eprintln!(
            "QEMU run {} reported Running at boot-clock {} ns (first due {} ns, renewed due {} ns)",
            run.generation, running.0, first.due.0, renewed.due.0
        );

        let (halt_observed, stopped_observed) = self.watchdog_halt(driver, run, renewed);
        eprintln!(
            "QEMU run {} halt record observed at boot-clock {} ns (renewed completion bound {} ns); Stopped observed at {} ns",
            run.generation, halt_observed.0, renewed.complete_by.0, stopped_observed.0
        );
        Some(NativeHalt {
            running_ns: running.0,
            halt_record_ns: halt_observed.0,
            stopped_ns: stopped_observed.0,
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
        assert!(
            extended.due > ordinary.complete_by,
            "the extension does not pass the ordinary completion bound"
        );
        assert!(self.now() < ordinary.due, "ordinary lease already expired");
        // Wait past the whole ordinary window, completion bound included.
        loop {
            let now = self.now();
            assert!(now < extended.due, "missed live observation window");
            if now > ordinary.complete_by {
                break;
            }
            poll_pause(now, ordinary.complete_by);
        }
        // QMP status through the token-scoped driver, as after a renewal.
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        let running = self.now();
        assert!(
            running > ordinary.complete_by && running < extended.due,
            "status observation fell outside the extended window"
        );
        eprintln!(
            "QEMU run {} reported Running at boot-clock {} ns past the ordinary completion bound {} ns (ordinary due {} ns, extended due {} ns)",
            run.generation, running.0, ordinary.complete_by.0, ordinary.due.0, extended.due.0
        );
        let (halt_observed, stopped_observed) = self.watchdog_halt(driver, run, extended);
        eprintln!(
            "QEMU run {} halt record observed at boot-clock {} ns (extended due {} ns, extended completion bound {} ns); Stopped observed at {} ns",
            run.generation,
            halt_observed.0,
            extended.due.0,
            extended.complete_by.0,
            stopped_observed.0
        );
        Some(NativeHalt {
            running_ns: running.0,
            halt_record_ns: halt_observed.0,
            stopped_ns: stopped_observed.0,
        })
    }

    fn live_beyond(
        &self,
        _: &Self::Backend,
        run: &RunRef,
        window: Deadline,
        before: Deadline,
        observe: impl Fn() -> Observation,
    ) -> Option<u64> {
        Some(self.live_beyond_window(run, window, before, observe))
    }

    fn halt_at(
        &self,
        driver: &Self::Backend,
        run: &RunRef,
        armed: Deadline,
        running: Option<u64>,
        _: impl Fn() -> Observation,
    ) -> Option<NativeHalt> {
        let (halt_observed, stopped_observed) = self.watchdog_halt(driver, run, armed);
        eprintln!(
            "QEMU run {} halt record observed at boot-clock {} ns (due {} ns, completion bound {} ns); Stopped observed at {} ns",
            run.generation, halt_observed.0, armed.due.0, armed.complete_by.0, stopped_observed.0
        );
        Some(NativeHalt {
            running_ns: running.expect("a native run has a live observation"),
            halt_record_ns: halt_observed.0,
            stopped_ns: stopped_observed.0,
        })
    }
}

impl<const ROUTED: bool> NativeGuest<ROUTED> {
    fn live_beyond_window(
        &self,
        run: &RunRef,
        window: Deadline,
        before: Deadline,
        observe: impl Fn() -> Observation,
    ) -> u64 {
        assert!(
            before.due > window.complete_by,
            "the later deadline does not pass the completion bound"
        );
        assert!(self.now() < window.due, "the window already expired");
        loop {
            let now = self.now();
            assert!(now < before.due, "missed live observation window");
            if now > window.complete_by {
                break;
            }
            poll_pause(now, window.complete_by);
        }
        assert_eq!(
            observe(),
            Observation::new(VmState::Running, Some(run.generation))
        );
        let running = self.now();
        assert!(
            running > window.complete_by && running < before.due,
            "status observation fell outside the later window"
        );
        eprintln!(
            "QEMU run {} reported Running at boot-clock {} ns past the completion bound {} ns (due {} ns, later due {} ns)",
            run.generation, running.0, window.complete_by.0, window.due.0, before.due.0
        );
        running.0
    }

    /// Wait for the watchdog's halt record of `run` between `armed.due` and
    /// `armed.complete_by`, then observe `Stopped`. Returns both boot-clock
    /// observation times.
    fn watchdog_halt(
        &self,
        driver: &QemuDriver,
        run: &RunRef,
        armed: Deadline,
    ) -> (BootInstant, BootInstant) {
        // Poll the watchdog's atomic halt record directly to leave the driver
        // lock free for the watchdog during the expiry window.
        let halt = driver.instance_directory(run.instance.id).join("halt.json");
        let halt_observed = loop {
            assert!(
                self.now() <= armed.complete_by,
                "halt record missed completion bound"
            );
            let recorded = match fs::read(&halt) {
                Ok(bytes) => Some(serde_json::from_slice::<Uuid>(&bytes).expect("read halt UUID")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => panic!("cannot read QEMU halt record: {error}"),
            };
            let now = self.now();
            assert!(
                now <= armed.complete_by,
                "halt record missed completion bound"
            );
            if let Some(generation) = recorded {
                assert_eq!(
                    generation, run.generation,
                    "halt record names a different run"
                );
                assert!(
                    now >= armed.due,
                    "halt record observed before the armed deadline"
                );
                break now;
            }
            poll_pause(now, armed.complete_by);
        };
        let observation = driver
            .observe(&run.instance)
            .expect("observe the halted QEMU instance");
        let stopped_observed = self.now();
        assert_eq!(observation.generation, Some(run.generation));
        assert_eq!(observation.state, VmState::Stopped);
        (halt_observed, stopped_observed)
    }

    fn now(&self) -> BootInstant {
        self.clock
            .sample_non_decreasing()
            .expect("sample Linux boot clock")
            .1
    }
}

/// The native QEMU driver for one supervisor live session slot at `root`,
/// configured, checked and probed exactly as for these tests.
pub(in crate::node_enrolment) fn session_driver(root: &Path, installation: Uuid) -> QemuDriver {
    Kvm::setup(root, installation).1
}

/// The same inputs, pinned as a live session's placement manifest image. The
/// base keeps the operator's digest. The kernel and initramfs are pinned to
/// the bytes read here; the session copies and checks them again.
pub(in crate::node_enrolment) fn session_media() -> serde_json::Value {
    let pin = |name| {
        let path = required_path(name);
        let digest = ring::digest::digest(&ring::digest::SHA256, &fs::read(&path).unwrap());
        serde_json::json!({ "path": path, "digest": digest.as_ref() })
    };
    serde_json::json!({
        "architecture": env::consts::ARCH,
        "disk": { "path": required_path("CNV_QEMU_BASE"), "digest": base_checksum() },
        "kernel": pin("CNV_QEMU_KERNEL"),
        "initrd": pin("CNV_QEMU_INITRD"),
        "command_line": env::var("CNV_QEMU_CMDLINE").expect("set CNV_QEMU_CMDLINE"),
    })
}

fn base_checksum() -> [u8; 32] {
    let sha256 = env::var("CNV_QEMU_BASE_SHA256").expect("set CNV_QEMU_BASE_SHA256");
    assert!(
        sha256.len() == 64 && sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "CNV_QEMU_BASE_SHA256 must contain 64 hex digits"
    );
    let mut checksum = [0; 32];
    for (index, byte) in checksum.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&sha256[index * 2..index * 2 + 2], 16).unwrap();
    }
    checksum
}

fn required_path(name: &str) -> PathBuf {
    absolute_path(
        name,
        env::var_os(name)
            .unwrap_or_else(|| panic!("set {name}"))
            .into(),
    )
}

fn absolute_path(name: &str, path: PathBuf) -> PathBuf {
    assert!(path.is_absolute(), "{name} must be an absolute path");
    path
}

fn poll_pause(now: BootInstant, until: BootInstant) {
    let remaining = Duration::from_nanos(until.0.saturating_sub(now.0));
    thread::sleep(POLL_INTERVAL.min(remaining));
}

fn read_serial(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .expect("open QEMU serial log")
        .take(SERIAL_LIMIT + 1)
        .read_to_end(&mut bytes)
        .expect("read QEMU serial log");
    assert!(
        bytes.len() as u64 <= SERIAL_LIMIT,
        "QEMU serial log exceeded read limit"
    );
    bytes
}

fn has_line(bytes: &[u8], expected: &[u8]) -> bool {
    bytes.split_inclusive(|byte| *byte == b'\n').any(|line| {
        line.strip_suffix(b"\n")
            .is_some_and(|line| line.strip_suffix(b"\r").unwrap_or(line) == expected)
    })
}
