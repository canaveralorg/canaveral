//! Lab-only planned-sleep rehearsal for one exact protected execution.
//!
//! A raw QMP pause from outside the supervisor is an unexpected execution
//! state, and the supervisor fences it. This rehearsal instead drives the
//! supervisor's own `PrepareSleep` and `Wake` events through the binding on the
//! run loop that owns the execution, the way a host about to sleep would. It
//! is compiled into a Linux daemon only with the `lab-sleep-rehearsal` feature
//! and acts only on a disposable lab guest, for one root-owned request per
//! execution. See docs/vm-dispatch.md.
//!
//! It never grants, renews, launches or resumes anything. While the sleep is
//! verified the run loop sends the supervisor no ticks, serves stops, and the
//! independent watchdog alone halts the VM at the armed deadline. The
//! rehearsal then wakes the supervisor normally, ten seconds after it.
//!
//! While it waits for a request it announces each armed deadline the
//! watchdog enforces in an `armed` record, the value a request must name.

#[cfg(test)]
use super::Path;
use super::{Binding, Driver, Event, Exact, PathBuf, SampleClock, ScopeProbe, State};
use canaveral_supervisor::{Instant, Outcome, Report};
use canaverald::compute::protected::session_device::VmState;
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    time::{self, Duration},
};
use uuid::Uuid;

/// How long after the armed deadline the rehearsal wakes the supervisor.
pub(super) const WAKE_AFTER_DUE_NS: u64 = 10_000_000_000;
/// The least time that must remain before the armed deadline to pause.
pub(super) const MIN_REMAINING_NS: u64 = 30_000_000_000;
/// The largest request file read.
const REQUEST_LIMIT: u64 = 1024;
const TARGET: &str = "canaveral::lab_sleep_evidence";

/// Where a request may come from and how long a paused clock may be trusted.
#[derive(Clone, Debug)]
pub(super) struct Guard {
    marker: PathBuf,
    directory: PathBuf,
    /// The only owner of the marker, the directory and the request.
    owner: u32,
    /// Primary group of the unprivileged worker, with read access only.
    reader: u32,
    /// The least interval between two reads of the request path.
    poll: Duration,
    /// The longest the boot clock may stand still while the VM is paused.
    stall: Duration,
    /// Monotonic allowance past the planned wake before the clock is distrusted.
    slack: Duration,
}

/// The installed guard: only a Linux daemon built with `lab-sleep-rehearsal`
/// has one. Every other build, test builds included, has none.
pub(super) fn installed() -> Option<Guard> {
    cfg!(all(feature = "lab-sleep-rehearsal", target_os = "linux")).then(|| Guard {
        marker: "/etc/canaveral-lab-guest".into(),
        directory: "/run/canaveral-lab-sleep".into(),
        owner: 0,
        reader: rustix::process::getegid().as_raw(),
        poll: Duration::from_millis(500),
        stall: Duration::from_secs(5),
        slack: Duration::from_secs(5),
    })
}

#[cfg(test)]
impl Guard {
    /// A guard rooted in a test directory and owned by the test user.
    pub(super) fn for_test(root: &Path) -> Self {
        Self {
            marker: root.join("canaveral-lab-guest"),
            directory: root.join("canaveral-lab-sleep"),
            owner: rustix::process::geteuid().as_raw(),
            reader: rustix::process::getegid().as_raw(),
            poll: Duration::ZERO,
            stall: Duration::from_secs(30),
            slack: Duration::from_secs(5),
        }
    }

    pub(super) fn marker(&self) -> &Path {
        &self.marker
    }

    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(super) fn with_owner(self, owner: u32) -> Self {
        Self { owner, ..self }
    }

    pub(super) fn with_reader(self, reader: u32) -> Self {
        Self { reader, ..self }
    }

    pub(super) fn with_stall(self, stall: Duration) -> Self {
        Self { stall, ..self }
    }
}

/// A validated request. Every field is checked before any is used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Request {
    pub(super) execution: Uuid,
    pub(super) permit: u64,
    pub(super) boot: Uuid,
    pub(super) nonce: Uuid,
    pub(super) not_after_ns: u64,
}

/// The request file's exact schema: every value is a string.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    execution: String,
    permit: String,
    boot: String,
    nonce: String,
    not_after_ns: String,
}

fn canonical_uuid(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == text)
}

fn canonical_decimal(text: &str) -> Option<u64> {
    text.parse::<u64>()
        .ok()
        .filter(|value| *value != 0 && value.to_string() == text)
}

impl Wire {
    fn parse(self, execution: Uuid) -> Result<Request, &'static str> {
        let named = canonical_uuid(&self.execution).ok_or("schema")?;
        let permit = canonical_decimal(&self.permit).ok_or("schema")?;
        let boot = canonical_uuid(&self.boot).ok_or("schema")?;
        let not_after_ns = canonical_decimal(&self.not_after_ns).ok_or("schema")?;
        let nonce = canonical_uuid(&self.nonce)
            .filter(|nonce| {
                nonce.get_version() == Some(uuid::Version::Random)
                    && nonce.get_variant() == uuid::Variant::RFC4122
            })
            .ok_or("nonce")?;
        if named != execution {
            return Err("execution");
        }
        Ok(Request {
            execution,
            permit,
            boot,
            nonce,
            not_after_ns,
        })
    }
}

impl Guard {
    /// Read the request for `execution`. `None` means there is none. Any
    /// other answer uses up the execution's only request.
    pub(super) fn read(&self, execution: Uuid) -> Option<Result<Request, &'static str>> {
        use rustix::{
            fs::{Mode, OFlags},
            io::Errno,
        };
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let directory =
            match rustix::fs::open(&self.directory, flags | OFlags::DIRECTORY, Mode::empty()) {
                Ok(directory) => fs::File::from(directory),
                Err(Errno::NOENT) => return None,
                Err(_) => return Some(Err("directory")),
            };
        let name = format!("{execution}.json");
        let file = match rustix::fs::openat(
            &directory,
            name.as_str(),
            flags | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(file) => fs::File::from(file),
            Err(Errno::NOENT) => return None,
            Err(_) => return Some(Err("file")),
        };
        Some(self.check(&directory, file, execution))
    }

    fn check(
        &self,
        directory: &fs::File,
        file: fs::File,
        execution: Uuid,
    ) -> Result<Request, &'static str> {
        let marker = fs::symlink_metadata(&self.marker).map_err(|_| "not_lab_guest")?;
        if !marker.is_file() || marker.uid() != self.owner || marker.mode() & 0o022 != 0 {
            return Err("not_lab_guest");
        }
        let held = directory.metadata().map_err(|_| "directory")?;
        if !held.is_dir()
            || held.uid() != self.owner
            || held.gid() != self.reader
            || held.mode() & 0o7777 != 0o750
        {
            return Err("directory");
        }
        let metadata = file.metadata().map_err(|_| "file")?;
        if !metadata.is_file()
            || metadata.uid() != self.owner
            || metadata.gid() != self.reader
            || metadata.mode() & 0o7777 != 0o640
            || metadata.nlink() != 1
            || metadata.len() > REQUEST_LIMIT
        {
            return Err("file");
        }
        let mut bytes = Vec::new();
        file.take(REQUEST_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "file")?;
        if bytes.len() as u64 > REQUEST_LIMIT {
            return Err("file");
        }
        serde_json::from_slice::<Wire>(&bytes)
            .map_err(|_| "schema")?
            .parse(execution)
    }
}

/// What the run loop knows at this iteration. The report is the last one it
/// read: a tick's, or while sleeping the binding's unchanged report.
pub(super) struct Facts<'a> {
    pub(super) exact: Exact,
    /// The supervisor's boot origin for this execution.
    pub(super) boot: Uuid,
    pub(super) clock: &'a SampleClock,
    pub(super) scope_empty: &'a ScopeProbe,
    pub(super) state: State,
    pub(super) launched: bool,
    pub(super) stopping: bool,
    pub(super) report: &'a Report,
}

impl Facts<'_> {
    fn execution(&self) -> Uuid {
        self.exact.execution.execution_generation
    }

    /// A sample on the execution's boot, or none.
    fn now(&self) -> Option<u64> {
        (self.clock)()
            .filter(|(boot, _)| *boot == self.boot)
            .map(|(_, now)| now.0)
    }
}

/// Admit a validated request against the live execution.
pub(super) fn admit(
    request: &Request,
    facts: &Facts<'_>,
    sample: Option<(Uuid, Instant)>,
) -> Result<(), &'static str> {
    if request.permit != facts.exact.key.work.permit.id {
        return Err("permit");
    }
    if request.boot != facts.boot {
        return Err("boot");
    }
    let Some((boot, now)) = sample else {
        return Err("clock");
    };
    if boot != request.boot {
        return Err("boot");
    }
    let inventory = facts.report.inventory;
    if facts.state != State::Running
        || facts.stopping
        || !facts.launched
        || inventory.generation() != Some(request.execution)
        || inventory.state() != VmState::Running
        || facts.report.condition.is_some()
    {
        return Err("not_running");
    }
    let Some(arm) = inventory.armed().filter(|_| inventory.arming().is_none()) else {
        return Err("not_armed");
    };
    if arm.deadline.due.0 != request.not_after_ns {
        return Err("deadline");
    }
    if now.0.saturating_add(MIN_REMAINING_NS) > arm.deadline.due.0 {
        return Err("too_late");
    }
    Ok(())
}

/// Whether more monotonic time has passed since the pause than the boot
/// clock should need to reach the planned wake, plus slack.
pub(super) fn overdue(elapsed: Duration, paused_ns: u64, wake_ns: u64, slack: Duration) -> bool {
    elapsed > Duration::from_nanos(wake_ns.saturating_sub(paused_ns)).saturating_add(slack)
}

struct Sleep {
    request: Request,
    paused_ns: u64,
    last_ns: u64,
    advanced: time::Instant,
    started: time::Instant,
    empty: bool,
    unreadable: bool,
}

enum Phase {
    /// Polling for the execution's request.
    Watching,
    /// The supervisor confirmed the pause and refuses renewals.
    Sleeping(Box<Sleep>),
    /// The request was used, or no guard is installed.
    Done,
}

pub(super) struct Rehearsal {
    guard: Option<Guard>,
    phase: Phase,
    next_read: Option<time::Instant>,
    /// The last armed deadline announced in an `armed` record.
    announced: Option<u64>,
}

impl Rehearsal {
    pub(super) fn new(guard: Option<Guard>) -> Self {
        let phase = if guard.is_some() {
            Phase::Watching
        } else {
            Phase::Done
        };
        Self {
            guard,
            phase,
            next_read: None,
            announced: None,
        }
    }

    /// Whether the supervisor is in a verified planned sleep. The run loop
    /// sends it no ticks while this holds.
    pub(super) fn sleeping(&self) -> bool {
        matches!(self.phase, Phase::Sleeping(_))
    }

    /// Advance once per run-loop iteration. True when it dispatched an event,
    /// so the loop reads its state again before serving a call.
    pub(super) fn step<D: Driver + Send + Sync + 'static>(
        &mut self,
        binding: &mut Binding<'_, D>,
        facts: Facts<'_>,
    ) -> bool {
        match self.phase {
            Phase::Done => false,
            Phase::Watching => self.watch(binding, &facts),
            Phase::Sleeping(_) => self.sleep(binding, &facts),
        }
    }

    /// The run is being stopped or released. A verified sleep ends with a
    /// normal wake, after the stop the caller has already served.
    pub(super) fn interrupt<D: Driver + Send + Sync + 'static>(
        &mut self,
        binding: &mut Binding<'_, D>,
        facts: Facts<'_>,
        reason: &'static str,
    ) {
        if let Phase::Sleeping(sleep) = &self.phase {
            let request = sleep.request;
            record(
                "failed",
                &facts,
                Some(&request),
                Some(reason),
                facts.now(),
                Some(request.not_after_ns),
            );
            self.wake(binding, &facts);
        }
    }

    fn watch<D: Driver + Send + Sync + 'static>(
        &mut self,
        binding: &mut Binding<'_, D>,
        facts: &Facts<'_>,
    ) -> bool {
        let Some(guard) = self.guard.as_ref().filter(|_| facts.launched) else {
            return false;
        };
        // The deadline the watchdog enforces, which a request must name. The
        // placement `deadline` record carries the grant deadline instead.
        let armed = facts.report.inventory.armed().map(|arm| arm.deadline.due.0);
        if facts.state == State::Running && armed.is_some() && armed != self.announced {
            self.announced = armed;
            record("armed", facts, None, None, facts.now(), armed);
        }
        let now = time::Instant::now();
        if self.next_read.is_some_and(|next| now < next) {
            return false;
        }
        self.next_read = now.checked_add(guard.poll);
        let Some(read) = guard.read(facts.execution()) else {
            return false;
        };
        // One request per execution, whatever becomes of it.
        self.phase = Phase::Done;
        let request = match read {
            Ok(request) => request,
            Err(reason) => {
                record("refused", facts, None, Some(reason), facts.now(), armed);
                return false;
            }
        };
        let sample = (facts.clock)();
        if let Err(reason) = admit(&request, facts, sample) {
            record(
                "refused",
                facts,
                Some(&request),
                Some(reason),
                facts.now(),
                armed,
            );
            return false;
        }
        let execution = request.execution;
        let due = request.not_after_ns;
        let dispatch = binding.dispatch(Event::PrepareSleep);
        let report = &dispatch.report;
        let paused = dispatch.outcome.is_none()
            && report.condition.is_none()
            && report.inventory.generation() == Some(execution)
            && report.inventory.state() == VmState::Paused
            && report
                .inventory
                .armed()
                .is_some_and(|arm| arm.deadline.due.0 == due);
        // A sleeping supervisor refuses to record a renewal request.
        let refused =
            paused && binding.renewal_client().record_request(None) == Err(Outcome::StartRefused);
        let after = facts.now();
        let failure = if !paused {
            Some("pause_unconfirmed")
        } else if !refused {
            Some("renewal_not_refused")
        } else if after.is_none() {
            Some("clock_missing")
        } else {
            None
        };
        let started = time::Instant::now();
        let paused_ns = after.unwrap_or_default();
        self.phase = Phase::Sleeping(Box::new(Sleep {
            request,
            paused_ns,
            last_ns: paused_ns,
            advanced: started,
            started,
            empty: false,
            unreadable: false,
        }));
        match failure {
            Some(reason) => {
                record(
                    "failed",
                    facts,
                    Some(&request),
                    Some(reason),
                    after,
                    Some(due),
                );
                self.wake(binding, facts);
            }
            None => record("paused", facts, Some(&request), None, after, Some(due)),
        }
        true
    }

    fn sleep<D: Driver + Send + Sync + 'static>(
        &mut self,
        binding: &mut Binding<'_, D>,
        facts: &Facts<'_>,
    ) -> bool {
        let (Some(guard), Phase::Sleeping(sleep)) = (self.guard.as_ref(), &mut self.phase) else {
            return false;
        };
        let request = sleep.request;
        let due = request.not_after_ns;
        let wake_ns = due.saturating_add(WAKE_AFTER_DUE_NS);
        let at = time::Instant::now();
        let sample = (facts.clock)();
        let checked = match sample {
            None => Err("clock_missing"),
            Some((boot, _)) if boot != request.boot => Err("clock_boot"),
            Some((_, now)) => {
                if now.0 > sleep.last_ns {
                    sleep.last_ns = now.0;
                    sleep.advanced = at;
                }
                if at.duration_since(sleep.advanced) > guard.stall {
                    Err("clock_stalled")
                } else if overdue(
                    at.duration_since(sleep.started),
                    sleep.paused_ns,
                    wake_ns,
                    guard.slack,
                ) {
                    Err("clock_bound")
                } else {
                    Ok(now.0)
                }
            }
        };
        let now = match checked {
            Ok(now) => now,
            Err(reason) => {
                let at = sample.filter(|(boot, _)| *boot == request.boot);
                record(
                    "failed",
                    facts,
                    Some(&request),
                    Some(reason),
                    at.map(|(_, now)| now.0),
                    Some(due),
                );
                self.wake(binding, facts);
                return true;
            }
        };
        if !sleep.empty {
            match (facts.scope_empty)(request.execution) {
                Ok(true) => {
                    sleep.empty = true;
                    record("empty", facts, Some(&request), None, Some(now), Some(due));
                    if now < due {
                        record(
                            "failed",
                            facts,
                            Some(&request),
                            Some("empty_before_due"),
                            Some(now),
                            Some(due),
                        );
                    }
                }
                Ok(false) => {}
                Err(_) => sleep.unreadable = true,
            }
        }
        if now < wake_ns {
            return false;
        }
        if !sleep.empty {
            let reason = if sleep.unreadable {
                "scope_unreadable"
            } else {
                "watchdog_not_observed"
            };
            record(
                "failed",
                facts,
                Some(&request),
                Some(reason),
                Some(now),
                Some(due),
            );
        }
        self.wake(binding, facts);
        true
    }

    /// The supervisor's ordinary wake. It resumes nothing: after the deadline
    /// it fences, and before it a paused VM stays paused.
    fn wake<D: Driver + Send + Sync + 'static>(
        &mut self,
        binding: &mut Binding<'_, D>,
        facts: &Facts<'_>,
    ) {
        let Phase::Sleeping(sleep) = std::mem::replace(&mut self.phase, Phase::Done) else {
            return;
        };
        let request = sleep.request;
        let before = facts.now();
        let dispatch = binding.dispatch(Event::Wake);
        let resumed = dispatch.report.inventory.generation() == Some(request.execution)
            && dispatch.report.inventory.state() == VmState::Running;
        let (event, reason) = if resumed {
            ("failed", Some("resumed"))
        } else {
            ("woke", None)
        };
        record(
            event,
            facts,
            Some(&request),
            reason,
            before,
            Some(request.not_after_ns),
        );
    }
}

/// One JSON record per event. Identifiers name the run, not the request, so
/// a refusal of a request naming something else still names this execution.
fn record(
    event: &'static str,
    facts: &Facts<'_>,
    request: Option<&Request>,
    reason: Option<&'static str>,
    boot_ns: Option<u64>,
    deadline_ns: Option<u64>,
) {
    tracing::info!(
        target: TARGET,
        event,
        execution = %facts.execution(),
        permit = %facts.exact.key.work.permit.id,
        boot = %facts.boot,
        nonce = request.map(|request| tracing::field::display(request.nonce)),
        boot_ns = boot_ns.map(tracing::field::display),
        deadline_ns = deadline_ns.map(tracing::field::display),
        reason,
        "lab sleep rehearsal"
    );
}
