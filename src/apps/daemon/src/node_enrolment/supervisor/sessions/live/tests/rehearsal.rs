//! The lab sleep rehearsal: its guard, and the real `PrepareSleep` and `Wake`
//! on the run loop over the memory driver, whose independent watchdog halts
//! a paused instance at its armed deadline. No machine sleeps here.
use super::*;
use canaverald::compute::protected::session_device::MemoryDriver;
use sleep_rehearsal::{Guard, Request};
use std::{
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::atomic::{AtomicBool, Ordering},
};

const TARGET: &str = "canaveral::lab_sleep_evidence";

fn private_root() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap()
}

/// Match the lab's marker even if the builder inherits umask 0002.
fn create_marker(path: &Path) {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
}

/// A lab guest with a marker and a request directory nobody else may write.
fn lab_guest(guard: &Guard) {
    create_marker(guard.marker());
    fs::create_dir(guard.directory()).unwrap();
    // macOS inherits the parent directory's group, including in /tmp.
    std::os::unix::fs::chown(
        guard.directory(),
        None,
        Some(rustix::process::getegid().as_raw()),
    )
    .unwrap();
    fs::set_permissions(guard.directory(), fs::Permissions::from_mode(0o750)).unwrap();
}

/// Write the request as a lab must: private from creation, then renamed into
/// place, so the run loop never reads a partial or exposed file.
fn write_request(guard: &Guard, execution: Uuid, body: &[u8]) -> PathBuf {
    use std::io::Write;
    let path = guard.directory().join(format!("{execution}.json"));
    let staged = guard.directory().join(format!(".{execution}.tmp"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .unwrap();
    file.write_all(body).unwrap();
    drop(file);
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o640)).unwrap();
    fs::rename(&staged, &path).unwrap();
    path
}

fn body(execution: Uuid, permit: u64, boot: Uuid, nonce: Uuid, due: u64) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "execution": execution.to_string(),
        "permit": permit.to_string(),
        "boot": boot.to_string(),
        "nonce": nonce.to_string(),
        "not_after_ns": due.to_string(),
    }))
    .unwrap()
}

#[test]
fn the_guard_reads_only_a_private_root_owned_request_with_the_exact_schema() {
    let root = private_root();
    let guard = Guard::for_test(root.path());
    let execution = Uuid::new_v4();
    let (boot, nonce) = (Uuid::new_v4(), Uuid::new_v4());
    let valid = body(execution, 7, boot, nonce, 9_000);
    let read = |guard: &Guard| guard.read(execution);

    // No directory, then no file: no request, and nothing is used up.
    assert_eq!(read(&guard), None);
    lab_guest(&guard);
    assert_eq!(read(&guard), None);
    let path = write_request(&guard, execution, &valid);
    assert_eq!(
        read(&guard),
        Some(Ok(Request {
            execution,
            permit: 7,
            boot,
            nonce,
            not_after_ns: 9_000,
        }))
    );

    // Another owner for the marker, directory and file.
    let uid = rustix::process::geteuid().as_raw();
    let foreign = guard.clone().with_owner(uid.wrapping_add(1));
    assert_eq!(read(&foreign), Some(Err("not_lab_guest")));

    // The worker's primary group must have read access and no other group may have it.
    let gid = rustix::process::getegid().as_raw();
    let other_group = guard.clone().with_reader(gid.wrapping_add(1));
    assert_eq!(read(&other_group), Some(Err("directory")));

    fs::set_permissions(guard.marker(), fs::Permissions::from_mode(0o664)).unwrap();
    assert_eq!(read(&guard), Some(Err("not_lab_guest")));

    // The marker must be a plain file, not missing and not a link.
    fs::remove_file(guard.marker()).unwrap();
    assert_eq!(read(&guard), Some(Err("not_lab_guest")));
    let elsewhere = root.path().join("marker-elsewhere");
    create_marker(&elsewhere);
    std::os::unix::fs::symlink(&elsewhere, guard.marker()).unwrap();
    assert_eq!(read(&guard), Some(Err("not_lab_guest")));
    fs::remove_file(guard.marker()).unwrap();
    create_marker(guard.marker());

    // The directory may not be writable by group or other, nor a link.
    for mode in [0o700, 0o755, 0o775, 0o757, 0o2750] {
        fs::set_permissions(guard.directory(), fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(read(&guard), Some(Err("directory")));
    }
    fs::set_permissions(guard.directory(), fs::Permissions::from_mode(0o750)).unwrap();
    let moved = root.path().join("moved");
    fs::rename(guard.directory(), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, guard.directory()).unwrap();
    assert_eq!(read(&guard), Some(Err("directory")));
    fs::remove_file(guard.directory()).unwrap();
    fs::rename(&moved, guard.directory()).unwrap();

    // The file must be private, a single link, small and not a symlink.
    for mode in [0o600, 0o660, 0o644, 0o4640] {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(read(&guard), Some(Err("file")));
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let second = guard.directory().join("second-link");
    fs::hard_link(&path, &second).unwrap();
    assert_eq!(read(&guard), Some(Err("file")));
    fs::remove_file(&second).unwrap();
    let mut large = valid.clone();
    large.extend(std::iter::repeat_n(b' ', 1100));
    write_request(&guard, execution, &large);
    assert_eq!(read(&guard), Some(Err("file")));
    let target = root.path().join("target.json");
    fs::write(&target, &valid).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert_eq!(read(&guard), Some(Err("file")));
    fs::remove_file(&path).unwrap();

    // Every field is a canonical string, and nothing else is present.
    let object = |change: &dyn Fn(&mut serde_json::Map<String, serde_json::Value>)| {
        let mut value: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        change(value.as_object_mut().unwrap());
        serde_json::to_vec(&value).unwrap()
    };
    let set = |key: &'static str, value: serde_json::Value| {
        object(&move |map| {
            map.insert(key.into(), value.clone());
        })
    };
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (b"{malformed".to_vec(), "schema"),
        (set("extra", "1".into()), "schema"),
        (object(&|map| drop(map.remove("nonce"))), "schema"),
        (set("permit", 7.into()), "schema"),
        (set("permit", "07".into()), "schema"),
        (set("permit", "+7".into()), "schema"),
        (set("permit", "0".into()), "schema"),
        (set("not_after_ns", 9_000.into()), "schema"),
        (set("not_after_ns", "9e3".into()), "schema"),
        (
            set("boot", boot.to_string().to_uppercase().into()),
            "schema",
        ),
        (set("boot", Uuid::nil().to_string().into()), "schema"),
        (
            set("nonce", "6ba7b810-9dad-11d1-80b4-00c04fd430c8".into()),
            "nonce",
        ),
        (
            set("nonce", "017f22e2-79b0-7cc3-98c4-dc0c0c07398f".into()),
            "nonce",
        ),
        (
            set("execution", Uuid::new_v4().to_string().into()),
            "execution",
        ),
    ];
    for (bytes, reason) in cases {
        write_request(&guard, execution, &bytes);
        assert_eq!(
            read(&guard),
            Some(Err(reason)),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
    }
}

#[test]
fn only_a_lab_build_installs_a_guard() {
    assert_eq!(
        sleep_rehearsal::installed().is_some(),
        cfg!(all(feature = "lab-sleep-rehearsal", target_os = "linux"))
    );
}

#[test]
fn the_monotonic_bound_distrusts_a_slow_boot_clock() {
    use sleep_rehearsal::overdue;
    let slack = Duration::from_secs(5);
    assert!(!overdue(Duration::from_secs(15), 0, 10_000_000_000, slack));
    assert!(overdue(
        Duration::from_secs(15) + Duration::from_nanos(1),
        0,
        10_000_000_000,
        slack
    ));
    assert!(overdue(Duration::from_secs(6), 20, 10, slack));
}

/// A launched protected run over the memory driver with a rehearsal guard,
/// its evidence log, and the request a lab would write for it.
struct Rehearsal {
    trial: Lifecycle,
    driver: MemoryDriver,
    guard: Guard,
    missing: Arc<AtomicBool>,
    exact: Exact,
    boot: Uuid,
    due: u64,
    log: PathBuf,
    _root: tempfile::TempDir,
}

impl Rehearsal {
    fn launch(log: &Path, guard: impl FnOnce(Guard) -> Guard) -> Self {
        let root = private_root();
        let guard = guard(Guard::for_test(root.path()));
        lab_guest(&guard);
        let driver = MemoryDriver::new(Uuid::nil());
        let missing = Arc::new(AtomicBool::new(false));
        let mut trial = Lifecycle::with_options(
            None,
            Some(driver.clone()),
            None,
            Some((guard.clone(), missing.clone())),
        );
        let (exact, heartbeat) = trial.prepare(None);
        let start = trial.start(exact, heartbeat, 5, 1_000);
        trial.live.apply(start).unwrap();
        trial.observe_until(exact, State::Running);
        let Reply::Live {
            deadline: Some(deadline),
            ..
        } = trial.live.apply(Operation::Observe { exact }).unwrap()
        else {
            panic!("expected a live deadline");
        };
        Self {
            trial,
            driver,
            guard,
            missing,
            exact,
            boot: heartbeat.request.origin.boot,
            due: deadline.due.0,
            log: log.into(),
            _root: root,
        }
    }

    fn execution(&self) -> Uuid {
        self.exact.execution.execution_generation
    }

    fn permit(&self) -> u64 {
        self.exact.key.work.permit.id
    }

    fn request(&self, nonce: Uuid, due: u64) {
        let bytes = body(self.execution(), self.permit(), self.boot, nonce, due);
        write_request(&self.guard, self.execution(), &bytes);
    }

    fn now(&self) -> u64 {
        use canaverald::compute::protected::session_device::Driver as _;
        self.driver.continuous_now().unwrap().elapsed().as_nanos() as u64
    }

    /// Move the driver clock, and with it the watchdog, to `at`.
    fn advance_to(&self, at: u64) {
        self.driver.advance(Duration::from_nanos(at - self.now()));
    }

    fn records(&self) -> Vec<serde_json::Value> {
        fs::read_to_string(&self.log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|event| event["target"] == TARGET)
            .map(|event| event["fields"].clone())
            .filter(|fields| fields["execution"] == self.execution().to_string())
            .collect()
    }

    fn wait_for(&self, event: &str) -> serde_json::Value {
        let until = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let records = self.records();
            if let Some(record) = records.iter().find(|record| record["event"] == event) {
                return record.clone();
            }
            assert!(
                std::time::Instant::now() < until,
                "no {event} record: {records:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn events(&self) -> Vec<(String, Option<String>)> {
        self.records()
            .iter()
            .map(|record| {
                (
                    record["event"].as_str().unwrap().to_owned(),
                    record["reason"].as_str().map(str::to_owned),
                )
            })
            .collect()
    }

    fn state(&mut self) -> State {
        match self
            .trial
            .live
            .apply(Operation::Observe { exact: self.exact })
            .unwrap()
        {
            Reply::Observation(session) | Reply::Live { session, .. } => session.state,
            reply => panic!("missing observation: {reply:?}"),
        }
    }

    /// The record names this run and every value is a string.
    fn check(&self, record: &serde_json::Value, nonce: Option<Uuid>) {
        assert_eq!(record["permit"], self.permit().to_string());
        assert_eq!(record["boot"], self.boot.to_string());
        assert_eq!(
            record["nonce"].as_str(),
            nonce.map(|n| n.to_string()).as_deref()
        );
        for (key, value) in record.as_object().unwrap() {
            assert!(key == "message" || value.is_string(), "{key}: {value}");
        }
    }
}

fn evidence_log<T>(run: impl FnOnce(&Path) -> T) -> T {
    let log = tempfile::NamedTempFile::new().unwrap();
    let writer = log.reopen().unwrap();
    tracing::subscriber::with_default(crate::supervisor_logger(writer), || run(log.path()))
}

fn placement_stop(log: &Path, execution: Uuid) -> serde_json::Value {
    let records = placement_records(log);
    records
        .iter()
        .find(|record| record["event"] == "stop" && record["execution"] == execution.to_string())
        .cloned()
        .unwrap_or_else(|| panic!("no stop record: {records:?}"))
}

#[test]
fn a_rehearsed_sleep_pauses_lets_the_watchdog_halt_and_wakes_after_the_deadline() {
    evidence_log(|log| {
        let mut run = Rehearsal::launch(log, |guard| guard);
        // The lab takes the deadline from the `armed` record, not the grant
        // deadline the placement `deadline` record carries.
        let armed = run.wait_for("armed");
        run.check(&armed, None);
        assert_eq!(ns(&armed, "deadline_ns"), run.due);
        let applied = placement_records(log)
            .into_iter()
            .find(|record| record["event"] == "deadline")
            .unwrap();
        assert!(ns(&applied, "deadline_ns") > run.due);
        let nonce = Uuid::new_v4();
        run.request(nonce, run.due);
        let paused = run.wait_for("paused");
        run.check(&paused, Some(nonce));
        assert_eq!(ns(&paused, "deadline_ns"), run.due);
        assert!(ns(&paused, "boot_ns") + sleep_rehearsal::MIN_REMAINING_NS <= run.due);

        // A paused VM is not running: no renewal, grant or launch is served.
        run.trial.observe_until(run.exact, State::Uncertain);
        assert!(matches!(
            run.trial.live.apply(Operation::Record {
                exact: run.exact,
                retry: None
            }),
            Ok(Reply::Uncertain)
        ));

        // Only the watchdog acts at the deadline; the supervisor gets no tick.
        run.advance_to(run.due - 1);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(run.state(), State::Uncertain);
        run.advance_to(run.due);
        std::thread::sleep(Duration::from_millis(150));
        assert!(run
            .records()
            .iter()
            .all(|record| record["event"] != "empty"));
        run.trial.scope.store(2, Ordering::Release);
        let empty = run.wait_for("empty");
        run.check(&empty, Some(nonce));
        assert!(ns(&empty, "boot_ns") >= run.due);
        assert_eq!(run.state(), State::Uncertain);

        // The wake comes ten seconds after the deadline, with the scope empty.
        run.advance_to(run.due + sleep_rehearsal::WAKE_AFTER_DUE_NS - 1);
        std::thread::sleep(Duration::from_millis(150));
        assert!(run.records().iter().all(|record| record["event"] != "woke"));
        run.advance_to(run.due + sleep_rehearsal::WAKE_AFTER_DUE_NS);
        let woke = run.wait_for("woke");
        run.check(&woke, Some(nonce));
        assert!(ns(&woke, "boot_ns") >= run.due + sleep_rehearsal::WAKE_AFTER_DUE_NS);
        run.trial.observe_until(run.exact, State::Stopped);
        let stop = placement_stop(log, run.execution());
        assert_eq!(stop["cause"], "unrequested");
        assert_eq!(
            run.events(),
            [
                ("armed".into(), None),
                ("paused".into(), None),
                ("empty".into(), None),
                ("woke".into(), None)
            ]
        );
    });
}

#[test]
fn a_stop_while_sleeping_is_served_and_the_supervisor_wakes_at_once() {
    evidence_log(|log| {
        let mut run = Rehearsal::launch(log, |guard| guard);
        let nonce = Uuid::new_v4();
        run.request(nonce, run.due);
        run.wait_for("paused");
        assert!(matches!(
            run.trial.live.apply(Operation::Stop { exact: run.exact }),
            Ok(Reply::Uncertain)
        ));
        let failed = run.wait_for("failed");
        run.check(&failed, Some(nonce));
        assert_eq!(failed["reason"], "stop_requested");
        let woke = run.wait_for("woke");
        assert!(ns(&woke, "boot_ns") < run.due);
        run.trial.scope.store(2, Ordering::Release);
        run.trial.observe_until(run.exact, State::Stopped);
        assert_eq!(placement_stop(log, run.execution())["cause"], "requested");
        assert_eq!(
            run.events(),
            [
                ("armed".into(), None),
                ("paused".into(), None),
                ("failed".into(), Some("stop_requested".into())),
                ("woke".into(), None)
            ]
        );
    });
}

/// After an early wake the paused VM stays paused: nothing resumes it, and
/// the supervisor's own deadline still ends it.
fn assert_left_paused(run: &mut Rehearsal) {
    for _ in 0..5 {
        assert_eq!(run.state(), State::Uncertain);
        std::thread::sleep(Duration::from_millis(30));
    }
    run.advance_to(run.due);
    run.trial.scope.store(2, Ordering::Release);
    run.trial.observe_until(run.exact, State::Stopped);
}

#[test]
fn a_stalled_clock_ends_the_sleep_without_resuming_and_a_second_request_is_ignored() {
    evidence_log(|log| {
        let mut run = Rehearsal::launch(log, |guard| guard.with_stall(Duration::from_millis(200)));
        let nonce = Uuid::new_v4();
        run.request(nonce, run.due);
        run.wait_for("paused");
        let failed = run.wait_for("failed");
        assert_eq!(failed["reason"], "clock_stalled");
        run.wait_for("woke");
        run.request(Uuid::new_v4(), run.due);
        assert_left_paused(&mut run);
        assert_eq!(
            run.events(),
            [
                ("armed".into(), None),
                ("paused".into(), None),
                ("failed".into(), Some("clock_stalled".into())),
                ("woke".into(), None)
            ]
        );
    });
}

#[test]
fn a_missing_clock_ends_the_sleep_without_resuming() {
    evidence_log(|log| {
        let mut run = Rehearsal::launch(log, |guard| guard);
        run.request(Uuid::new_v4(), run.due);
        run.wait_for("paused");
        run.missing.store(true, Ordering::Release);
        let failed = run.wait_for("failed");
        assert_eq!(failed["reason"], "clock_missing");
        assert!(failed.get("boot_ns").is_none(), "{failed}");
        let woke = run.wait_for("woke");
        assert!(woke.get("boot_ns").is_none(), "{woke}");
        run.missing.store(false, Ordering::Release);
        assert_left_paused(&mut run);
    });
}

#[test]
fn a_refused_request_changes_nothing_and_uses_up_the_execution() {
    evidence_log(|log| {
        type Body = dyn Fn(&Rehearsal) -> Vec<u8>;
        let cases: [(&str, &Body); 4] = [
            ("deadline", &|run| {
                body(
                    run.execution(),
                    run.permit(),
                    run.boot,
                    Uuid::new_v4(),
                    run.due - 1,
                )
            }),
            ("permit", &|run| {
                body(
                    run.execution(),
                    run.permit() + 1,
                    run.boot,
                    Uuid::new_v4(),
                    run.due,
                )
            }),
            ("boot", &|run| {
                body(
                    run.execution(),
                    run.permit(),
                    Uuid::new_v4(),
                    Uuid::new_v4(),
                    run.due,
                )
            }),
            ("schema", &|_| b"{}".to_vec()),
        ];
        for (reason, request) in cases {
            let mut run = Rehearsal::launch(log, |guard| guard);
            write_request(&run.guard, run.execution(), &request(&run));
            let refused = run.wait_for("refused");
            assert_eq!(refused["reason"], reason, "{refused}");
            assert_eq!(ns(&refused, "deadline_ns"), run.due);
            assert_eq!(refused.get("nonce").is_none(), reason == "schema");
            // A correct request after a refusal is never read.
            run.request(Uuid::new_v4(), run.due);
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(run.state(), State::Running);
            assert_eq!(
                run.events(),
                [
                    ("armed".into(), None),
                    ("refused".into(), Some(reason.into()))
                ]
            );
            let _ = run.trial.live.apply(Operation::Stop { exact: run.exact });
        }

        // Less than thirty seconds before the deadline is too late to pause.
        let mut run = Rehearsal::launch(log, |guard| guard);
        run.advance_to(run.due - sleep_rehearsal::MIN_REMAINING_NS + 1);
        run.request(Uuid::new_v4(), run.due);
        assert_eq!(run.wait_for("refused")["reason"], "too_late");
        assert_eq!(run.state(), State::Running);
    });
}
