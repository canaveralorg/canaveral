use super::*;
use canaveral_vm::{
    testing::MemoryDriver, Architecture, Boot, BootDisk, ContinuousInstant, Driver, Network,
    SupervisorToken, VmSpec, VmState,
};
use rustix::process::{kill_process, waitpid, Pid, Signal, WaitOptions};
use std::fs;
use std::process::{Child, Command};
use std::thread;
use uuid::Uuid;

const ROLE: &str = "CNV_TEST_SUPERVISOR_ROLE";
const ROOT: &str = "CNV_TEST_SUPERVISOR_ROOT";
const PROCESS_TEST: &str = "separate_watchdog_halts_with_supervisor_stopped";
const WAIT: Duration = Duration::from_secs(8);
const LEASE: Duration = Duration::from_millis(1700);
const STOP_TAIL: Duration = Duration::from_millis(500);

#[tokio::test]
async fn renewal_rejects_a_mismatched_daemon_uid_before_reading() {
    let (client, server) = UnixStream::pair().unwrap();
    let other_uid = client.peer_cred().unwrap().uid() ^ 1;
    let result = tokio::time::timeout(Duration::from_secs(1), answer(server, other_uid, None))
        .await
        .expect("UID check must precede reading a request");
    assert!(matches!(result, Err(Failure::Network)));
}

#[derive(Debug, Deserialize, Serialize)]
struct Arm {
    boot: Uuid,
    generation: Uuid,
    due: u64,
}

struct Process(Child);

impl Process {
    fn start(role: &str, root: &Path) -> Self {
        let module = module_path!().split_once("::").unwrap().1;
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("{module}::{PROCESS_TEST}"),
                    "--nocapture",
                ])
                .env(ROLE, role)
                .env(ROOT, root)
                .spawn()
                .unwrap(),
        )
    }

    fn pid(&self) -> Pid {
        Pid::from_child(&self.0)
    }

    fn stop(&self) {
        kill_process(self.pid(), Signal::STOP).unwrap();
        wait(|| {
            waitpid(
                Some(self.pid()),
                WaitOptions::UNTRACED | WaitOptions::NOHANG,
            )
            .unwrap()
            .is_some_and(|(_, status)| status.stopped())
        });
    }

    fn kill(&mut self) {
        kill_process(self.pid(), Signal::KILL).unwrap();
        assert!(!self.0.wait().unwrap().success());
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait(mut condition: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + WAIT;
    while !condition() {
        assert!(
            std::time::Instant::now() < end,
            "fixture did not reach its checkpoint"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn journal(path: &Path, contents: &[u8]) {
    let pending = path.with_extension("pending");
    fs::write(&pending, contents).unwrap();
    fs::rename(pending, path).unwrap();
}

fn clock() -> BootClock {
    BootClock::open().expect("native boot identity")
}

fn boot_sample(clock: &BootClock) -> (Uuid, u64) {
    let (boot, now) = clock
        .sample_non_decreasing()
        .expect("suspend-counting clock");
    (boot, now.0)
}

fn fixture_process() -> bool {
    let Ok(role) = std::env::var(ROLE) else {
        return false;
    };
    let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
    match role.as_str() {
        "watchdog" => watchdog(&root),
        "supervisor" | "restart" => runtime().block_on(supervisor(&root, role == "restart")),
        "daemon" => runtime().block_on(daemon(&root)),
        _ => panic!("unknown role"),
    }
    true
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn watchdog(root: &Path) {
    let driver = MemoryDriver::new(Uuid::new_v4());
    let owner = driver.for_supervisor(&SupervisorToken::issue());
    let instance = owner
        .prepare(
            Uuid::new_v4(),
            &VmSpec {
                architecture: Architecture::Aarch64,
                vcpus: 1,
                memory_mib: 512,
                disk: BootDisk {
                    base: "base.img".into(),
                    sha256: [1; 32],
                },
                boot: Boot::Efi,
                network: Network::Isolated,
                serial_log: false,
                agent_channel: false,
                additional_devices: vec![],
            },
        )
        .unwrap()
        .instance;
    let clock = clock();
    let (boot, now) = boot_sample(&clock);
    driver.advance(Duration::from_nanos(now));
    let run = owner.start_paused(&instance).unwrap();
    let due = now + LEASE.as_nanos() as u64;
    owner
        .arm_deadline(
            &run,
            ContinuousInstant::from_elapsed(Duration::from_nanos(due)),
            1,
        )
        .unwrap();
    owner.resume(&run).unwrap();
    assert_eq!(owner.observe(&instance).unwrap().state, VmState::Running);
    let slice = root.join("slice");
    journal(&slice.join("cgroup.events"), b"populated 1\n");
    journal(
        &root.join("arm"),
        &serde_json::to_vec(&Arm {
            boot,
            generation: run.generation,
            due,
        })
        .unwrap(),
    );
    let mut previous = now;
    loop {
        let (_, now) = boot_sample(&clock);
        driver.advance(Duration::from_nanos(now - previous));
        previous = now;
        if fs::read(slice.join("cgroup.kill")).unwrap() == b"1" {
            owner.force_stop(&run).unwrap();
        }
        let observation = owner.observe(&instance).unwrap();
        assert_eq!(observation.generation, Some(run.generation));
        if observation.state == VmState::Stopped {
            journal(
                &root.join("halt"),
                &serde_json::to_vec(&(run.generation, now)).unwrap(),
            );
            journal(&slice.join("cgroup.events"), b"populated 0\n");
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

async fn supervisor(root: &Path, recovery: bool) {
    if recovery {
        let arm: Arm = serde_json::from_slice(&fs::read(root.join("arm")).unwrap()).unwrap();
        assert_eq!(arm.boot, boot_sample(&clock()).0);
        fence(&root.join("slice"), STOP_TAIL).await.unwrap();
        assert!(
            root.join("halt").is_file(),
            "admission must wait for containment"
        );
    }
    let path = root.join(if recovery { "replacement" } else { "renewal" });
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    if recovery {
        journal(&root.join("recovered"), b"ready");
    }
    loop {
        let (connection, _) = listener.accept().await.unwrap();
        let _ = answer(connection, rustix::process::geteuid().as_raw(), None).await;
    }
}

async fn daemon(root: &Path) {
    let socket = Client {
        path: root.join("renewal"),
        uid: rustix::process::geteuid().as_raw(),
    };
    assert!(matches!(
        socket.exchange(Request::Record { retry: None }).await,
        Some(Reply::Unavailable)
    ));
    journal(&root.join("daemon-ready"), b"ready");
    std::future::pending::<()>().await;
}

struct Fixture {
    supervisor: Process,
    daemon: Process,
    _watchdog: Process,
    root: tempfile::TempDir,
    arm: Arm,
}

impl Fixture {
    fn start() -> Self {
        // Keep socket paths below sockaddr_un's limit on both platforms.
        let root = tempfile::tempdir_in("/tmp").unwrap();
        fs::create_dir(root.path().join("slice")).unwrap();
        fs::write(root.path().join("slice/cgroup.kill"), b"0").unwrap();
        let spawn = |role| Process::start(role, root.path());
        let supervisor = spawn("supervisor");
        wait(|| root.path().join("renewal").exists());
        let daemon = spawn("daemon");
        wait(|| root.path().join("daemon-ready").is_file());
        let watchdog = spawn("watchdog");
        wait(|| root.path().join("arm").is_file());
        let arm = serde_json::from_slice(&fs::read(root.path().join("arm")).unwrap()).unwrap();
        Self {
            root,
            supervisor,
            daemon,
            _watchdog: watchdog,
            arm,
        }
    }

    fn assert_halted(&self, before_deadline: bool) {
        let proof = self.root.path().join("halt");
        wait(|| proof.is_file());
        let (generation, stopped): (Uuid, u64) =
            serde_json::from_slice(&fs::read(proof).unwrap()).unwrap();
        assert_eq!(generation, self.arm.generation);
        if before_deadline {
            assert!(
                stopped < self.arm.due,
                "restart did not fence the surviving run"
            );
        } else {
            assert!(
                stopped >= self.arm.due,
                "the running guest stopped before its deadline"
            );
            assert!(
                stopped <= self.arm.due + STOP_TAIL.as_nanos() as u64,
                "watchdog stopped late"
            );
        }
    }
}

#[test]
fn separate_watchdog_halts_with_daemon_stopped_or_killed() {
    let fixture = Fixture::start();
    fixture.daemon.stop();
    fixture.assert_halted(false);
    drop(fixture);

    let mut fixture = Fixture::start();
    fixture.daemon.kill();
    fixture.assert_halted(false);
}

#[test]
fn separate_watchdog_halts_with_supervisor_stopped() {
    if fixture_process() {
        return;
    }
    let fixture = Fixture::start();
    fixture.supervisor.stop();
    fixture.assert_halted(false);
}

#[test]
fn separate_watchdog_halts_with_supervisor_killed_and_restart_delayed() {
    let mut fixture = Fixture::start();
    fixture.supervisor.kill();
    fixture.assert_halted(false);
}

#[test]
fn killed_supervisor_fences_the_journaled_generation_before_readmission() {
    let mut fixture = Fixture::start();
    fixture.supervisor.kill();
    let _replacement = Process::start("restart", fixture.root.path());
    wait(|| fixture.root.path().join("recovered").is_file());
    fixture.assert_halted(true);
    assert!(!populated(&fixture.root.path().join("slice")).unwrap());
}

#[tokio::test]
async fn restart_without_empty_slice_proof_refuses_admission() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("cgroup.events"), b"populated 1\n").unwrap();
    fs::write(root.path().join("cgroup.kill"), b"").unwrap();
    assert!(fence(root.path(), Duration::from_millis(30)).await.is_err());
    assert_eq!(fs::read(root.path().join("cgroup.kill")).unwrap(), b"1");
    assert!(populated(root.path()).unwrap());
}

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires CANAVERAL_TEST_FREEZER, a writable dedicated cgroup v2 fixture subtree"]
fn separate_watchdog_halts_with_supervisor_cgroup_frozen() {
    let parent = PathBuf::from(
        std::env::var_os("CANAVERAL_TEST_FREEZER")
            .expect("provide a dedicated cgroup v2 fixture subtree on Linux"),
    );
    let fixture = Fixture::start();
    let group = parent.join(format!("canaveral-supervisor-{}", Uuid::new_v4()));
    struct Freezer(PathBuf);
    impl Drop for Freezer {
        fn drop(&mut self) {
            let _ = fs::write(self.0.join("cgroup.freeze"), b"0");
            let _ = fs::write(self.0.join("cgroup.kill"), b"1");
            let _ = fs::remove_dir(&self.0);
        }
    }
    fs::create_dir(&group).unwrap();
    let freezer = Freezer(group);
    fs::write(
        freezer.0.join("cgroup.procs"),
        fixture.supervisor.pid().as_raw_nonzero().to_string(),
    )
    .unwrap();
    fs::write(freezer.0.join("cgroup.freeze"), b"1").unwrap();
    wait(|| {
        fs::read_to_string(freezer.0.join("cgroup.events"))
            .unwrap()
            .lines()
            .any(|line| line == "frozen 1")
    });
    fixture.assert_halted(false);
    drop(fixture);
}
