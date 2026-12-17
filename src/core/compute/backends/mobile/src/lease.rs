//! The records shared with the native lease supervisor, and the one implementation of
//! deadline, renewal and fence rules that both device kinds use.
use crate::error::refuse;
use crate::host::{Host, Supervised, SupervisorState, SUPERVISOR_REFUSED};
use crate::store::{Binding, Directory, FileLock, Layout, Stored};
use crate::{Code, MobileError, Report, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use uuid::Uuid;

/// Covers the supervisor's 100 ms polling and the write itself.
const DEADLINE_MARGIN: f64 = 0.25;

pub const LAUNCH: &str = "launch.json";
pub const AUTHORIZATION: &str = "lease-authorization.json";
pub const SUPERVISOR: &str = "lease-supervisor.json";
pub const STOPPED: &str = "lease-stopped.json";
pub const FENCED: &str = "lease-fenced.json";
pub const ENFORCED: &str = "lease-enforced.json";

/// What control currently allows, for exactly one lease.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grant {
    pub lease: Uuid,
    /// Rises with every renewal, from 1.
    pub revision: u64,
    pub remaining_seconds: f64,
    pub fenced: bool,
}

/// Returns the grant as it is now. The drivers sample the native clock first and the grant
/// second, so time lost between the two, suspend included, only ever shortens the deadline.
pub type GrantSource<'a> = &'a dyn Fn() -> Grant;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Authorization {
    pub version: u8,
    pub machine_id: Uuid,
    pub lease_id: Uuid,
    pub boot_id: Uuid,
    #[serde(rename = "bootSessionID")]
    pub boot_session_id: String,
    pub revision: u64,
    pub deadline: f64,
    pub fenced: bool,
}

/// The intent to launch. It is durable before anything is spawned, so a device without it
/// was never started and one with it is never started again.
/// Version 3; release 0.9 wrote version 2 and its storage is never taken over.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub version: u8,
    pub boot_id: Uuid,
    pub machine_id: Uuid,
    pub lease_id: Uuid,
    pub fingerprint: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub pid: Option<i32>,
    #[serde(default)]
    pub supervisor_pid: Option<i32>,
    /// The supervisor exited with its refusal status: nothing was spawned.
    #[serde(default)]
    pub refused: bool,
    /// The launch was proven stopped once. Nothing boots this storage again.
    #[serde(default)]
    pub stop_proven: bool,
}

/// The fields of `lease-supervisor.json` and `lease-stopped.json` that decide anything.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisorRecord {
    pub machine_id: Uuid,
    pub lease_id: Uuid,
    pub boot_id: Uuid,
    pub supervisor_pid: i32,
    pub child_pid: i32,
    #[serde(default)]
    pub group_absent: bool,
    #[serde(default)]
    pub tree_absent: bool,
    #[serde(default)]
    pub device_state: Option<String>,
}

pub fn launch(storage: &Directory) -> Result<Option<Launch>> {
    let found: Option<Launch> = storage.read(LAUNCH)?;
    match found {
        Some(found) if found.version != 3 => {
            refuse(Code::Ownership, "The launch record has an unknown version.")
        }
        found => Ok(found),
    }
}

pub fn ended<T>(message: &str) -> Result<T> {
    refuse(Code::LeaseEnded, message)
}

/// What the supervisor says it enforces. It writes this when it accepts an authorization,
/// so a renewal that reached the disk too late for it never shows up here.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Enforced {
    lease_id: Uuid,
    boot_id: Uuid,
    revision: u64,
    deadline: f64,
}

/// Excludes other writers of the authorization. `None` when the storage is gone: the lock
/// never creates the directory again, which a removal would have to treat as tampering.
fn authorization_lock(storage: &Directory) -> Result<Option<FileLock>> {
    match FileLock::take_at(&storage.file, "lease-authorization.lock", true) {
        Ok(lock) => Ok(lock),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => refuse(Code::Storage, "The lease authorization cannot be locked."),
    }
}

/// The authority over one assignment's device: who may use it, until when, and whether
/// that has ended for good.
pub struct Lease<'a> {
    pub host: &'a dyn Host,
    pub layout: &'a Layout,
    pub binding: &'a Binding,
    pub id: Uuid,
}

impl Lease<'_> {
    fn check_grant(&self, grant: &Grant) -> Result<()> {
        if grant.lease != self.id
            || grant.revision < 1
            || !grant.remaining_seconds.is_finite()
            || grant.remaining_seconds < 0.0
        {
            return refuse(Code::Ownership, "The grant belongs to another lease.");
        }
        Ok(())
    }

    // Fence

    /// Whether the assignment is fenced for good, also before anything of it exists.
    pub fn fenced(&self) -> Result<bool> {
        self.layout.fenced(self.binding)
    }

    /// Ends access for good. It needs no grant, no clock and no assignment lock, so
    /// nothing that is slow or broken can hold it up. Two records carry it: one outside
    /// the storage, which every access, launch and renewal checks, and the authorization,
    /// which the supervisor polls. `publish` reads the first one while it holds the lock
    /// for the second, so none of them can undo a fence that is being recorded.
    pub fn fence(&self) -> Result<()> {
        let recorded = self.layout.record_fence(self.binding);
        let closed = self.close();
        recorded.and(closed)
    }

    fn close(&self) -> Result<()> {
        let Stored::Present(storage) = self.layout.find(self.binding)? else {
            return Ok(());
        };
        let Some(_lock) = authorization_lock(&storage)? else {
            return Ok(());
        };

        match storage.read::<Authorization>(AUTHORIZATION)? {
            Some(previous) if !previous.fenced => storage.save(
                AUTHORIZATION,
                &Authorization {
                    fenced: true,
                    ..previous
                },
            ),
            _ => Ok(()),
        }
    }

    /// Fences when the grant of this lease says so, whatever its revision. Nothing else in
    /// the grant is needed for that, and nothing else in it is judged.
    pub fn heed(&self, grant: &Grant) -> Result<bool> {
        let fenced = grant.fenced && grant.lease == self.id;
        if fenced {
            self.fence()?;
        }
        Ok(fenced)
    }

    // Access

    /// Device access needs a live supervisor that enforces a current, unfenced
    /// authorization on this boot's clock. A supervisor that is gone, however it ended, no
    /// longer enforces anything. It is a look at one moment: ask again after every wait.
    pub fn require_access(&self, storage: &Directory, launch: Option<&Launch>) -> Result<()> {
        let over = || ended("Access to the leased device has ended.");
        let closed = || -> Result<bool> {
            Ok(self.fenced()? || storage.exists(FENCED)? || storage.exists(STOPPED)?)
        };
        let Some(launch) = launch else {
            return over();
        };
        if closed()? {
            return over();
        }
        let status = self.host.supervisor(storage.checked_path()?)?;
        // Asking the supervisor took time, in which a fence can have arrived.
        if status.state != SupervisorState::Held || closed()? {
            return over();
        }
        let now = status.clock.continuous;
        let allowed: Option<Authorization> = storage.read(AUTHORIZATION)?;
        let Some(allowed) = allowed.filter(|allowed| {
            !allowed.fenced
                && allowed.lease_id == self.id
                && allowed.boot_id == launch.boot_id
                && allowed.boot_session_id == status.clock.boot_session_id
                && now < allowed.deadline
        }) else {
            return over();
        };
        let enforced = storage
            .read::<Enforced>(ENFORCED)?
            .filter(|enforced| enforced.lease_id == self.id && enforced.boot_id == launch.boot_id);
        match enforced {
            Some(enforced) if now < enforced.deadline => Ok(()),
            Some(enforced) if enforced.revision >= allowed.revision => over(),
            // It accepts the renewal within a moment, or it is already stopping the device.
            _ => refuse(
                Code::ObservationUnavailable,
                "The supervisor has not confirmed this lease's deadline.",
            ),
        }
    }

    /// Turns a finding into an answer. Finding it took several commands, so only an access
    /// check made after the last of them lets it stand.
    pub fn confirm(
        &self,
        storage: &Directory,
        launch: &Launch,
        report: Report,
        waiting: impl FnOnce(String) -> Report,
    ) -> Result<Report> {
        if report.fenced {
            return Ok(report);
        }
        match self.require_access(storage, Some(launch)) {
            Ok(()) => Ok(report),
            Err(error) if error.code == Code::LeaseEnded => Err(error),
            Err(error) => Ok(waiting(format!("Waiting for the supervisor: {error}"))),
        }
    }

    // Deadline

    /// Publishes the current grant as an absolute deadline on the supervisor's clock.
    ///
    /// One revision only ever shortens its deadline, a revision never moves backwards, and
    /// nothing is renewed after a fence or after its deadline passed. Without `extend` no
    /// revision lengthens the deadline either.
    pub fn publish(&self, storage: &Directory, grant: GrantSource, extend: bool) -> Result<()> {
        let Some(launch) = launch(storage)? else {
            return refuse(Code::Ownership, "A grant needs its launch record.");
        };
        let sample = self.host.clock();
        let allowed = grant();
        if self.heed(&allowed)? {
            return ended("The lease is fenced.");
        }
        let sample = sample?;
        self.check_grant(&allowed)?;
        let mut value = Authorization {
            version: 1,
            machine_id: launch.machine_id,
            lease_id: launch.lease_id,
            boot_id: launch.boot_id,
            boot_session_id: sample.boot_session_id,
            revision: allowed.revision,
            deadline: (sample.continuous + allowed.remaining_seconds - DEADLINE_MARGIN).max(0.0),
            fenced: false,
        };
        let Some(_lock) = authorization_lock(storage)? else {
            return refuse(Code::StorageMissing, "The device's storage is gone.");
        };
        // Under the lock: a fence that is recorded later finds this authorization and
        // fences it, and one that is recorded already is seen here.
        if self.fenced()? {
            return ended("The lease is fenced.");
        }

        if let Some(previous) = storage.read::<Authorization>(AUTHORIZATION)? {
            if previous.machine_id != value.machine_id
                || previous.lease_id != value.lease_id
                || previous.boot_id != value.boot_id
                || previous.boot_session_id != value.boot_session_id
            {
                return refuse(
                    Code::Ownership,
                    "The lease authorization belongs to another launch or host boot.",
                );
            }
            if allowed.revision < previous.revision {
                return refuse(Code::Ownership, "A lease revision cannot move backwards.");
            }
            if previous.fenced || self.host.clock()?.continuous >= previous.deadline {
                return ended("The lease ended before this grant was published.");
            }
            if !extend && value.deadline >= previous.deadline {
                return Ok(());
            }
            if allowed.revision == previous.revision {
                value.deadline = value.deadline.min(previous.deadline);
            }
            if value == previous {
                return Ok(());
            }
        }
        storage.save(AUTHORIZATION, &value)
    }

    /// Applies the current grant to a launched device. True when the device is fenced.
    pub fn refresh(&self, storage: &Directory, grant: GrantSource, extend: bool) -> Result<bool> {
        if !self.fenced()? {
            match self.publish(storage, grant, extend) {
                Ok(()) => return Ok(false),
                Err(error) if error.code == Code::LeaseEnded && self.fenced()? => {}
                Err(error) => return Err(error),
            }
        }
        // Also completes a fence whose second record a crash prevented.
        self.fence()?;
        Ok(true)
    }

    // Launch

    /// Refuses a launch that is fenced or could not outlive its own boot.
    pub fn require_current(&self, grant: &Grant) -> Result<()> {
        if self.heed(grant)? || self.fenced()? {
            return ended("The lease is fenced; its device never starts.");
        }
        self.check_grant(grant)?;
        if grant.remaining_seconds <= 1.0 {
            return ended("The lease ended before launch.");
        }
        Ok(())
    }

    /// Writes the launch intent and the first deadline, then starts the supervisor.
    ///
    /// The supervisor and the device tools take the storage and every directory in
    /// `handed_off` by path. Each path must still name its held directory before anything is
    /// recorded, and again right before the supervisor is asked.
    pub fn start(
        &self,
        storage: &Directory,
        handed_off: &[&Directory],
        mut launch: Launch,
        environment: &BTreeMap<String, String>,
        simulator: Option<Value>,
        grant: GrantSource,
    ) -> Result<()> {
        let paths = || -> Result<&Path> {
            for directory in handed_off {
                directory.checked_path()?;
            }
            storage.checked_path()
        };
        paths()?;
        {
            // No supervisor exists for this storage, so an older authorization is a leftover.
            let _lock = authorization_lock(storage)?;
            storage.remove(AUTHORIZATION)?;
        }
        storage.save(LAUNCH, &launch)?;
        if let Err(error) = self.publish(storage, grant, true) {
            // Nothing was spawned, so the intent is withdrawn and the next attempt starts
            // clean, unless the reason was a fence.
            storage.remove(LAUNCH)?;
            return Err(error);
        }
        let (executable, args) = launch
            .argv
            .split_first()
            .ok_or_else(|| MobileError::new(Code::InvalidSpec, "The launch has no executable."))?;
        let cwd = match paths() {
            Ok(cwd) => cwd,
            // Nothing was spawned, so the intent is withdrawn.
            Err(error) => {
                storage.remove(LAUNCH)?;
                return Err(error);
            }
        };
        let mut request = serde_json::json!({
            "version": 1, "machineId": launch.machine_id, "leaseId": launch.lease_id,
            "bootId": launch.boot_id, "executable": executable, "args": args,
            "env": environment, "cwd": cwd,
        });
        if let Some(simulator) = simulator {
            request["simulator"] = simulator;
        }
        match self.host.supervise(cwd, &request) {
            Ok(Supervised {
                pid,
                supervisor_pid,
            }) => {
                launch.pid = Some(pid);
                launch.supervisor_pid = Some(supervisor_pid);
                storage.save(LAUNCH, &launch)
            }
            // Only the refusal status proves that nothing was spawned. Any other failure is
            // settled later from the supervisor's lock and the process table.
            Err(failure)
                if failure.exit == Some(SUPERVISOR_REFUSED) && !storage.exists(SUPERVISOR)? =>
            {
                launch.refused = true;
                storage.save(LAUNCH, &launch)?;
                refuse(
                    Code::LaunchRefused,
                    "The lease supervisor refused the launch and started nothing.",
                )
            }
            Err(_) => refuse(
                Code::LaunchUnknown,
                "The supervised launch is unconfirmed; its records decide what happens next.",
            ),
        }
    }
}
