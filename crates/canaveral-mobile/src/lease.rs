//! The records shared with the native lease supervisor, and the one implementation of
//! deadline, renewal and fence rules that both device kinds use.
use crate::error::refuse;
use crate::host::{Host, Supervised, SupervisorState, SUPERVISOR_REFUSED};
use crate::store::{exists, read, remove_file, save, FileLock};
use crate::{Code, MobileError, Result};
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

pub fn launch(storage: &Path) -> Result<Option<Launch>> {
    let found: Option<Launch> = read(&storage.join(LAUNCH))?;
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

/// Device access needs a live supervisor and a current, unfenced authorization on this
/// boot's clock. A supervisor that is gone, however it ended, no longer enforces anything.
pub fn require_access(host: &dyn Host, storage: &Path, launch: Option<&Launch>) -> Result<()> {
    if launch.is_none() || exists(&storage.join(FENCED))? || exists(&storage.join(STOPPED))? {
        return ended("Access to the leased device has ended.");
    }
    let status = host.supervisor(storage)?;
    let allowed: Option<Authorization> = read(&storage.join(AUTHORIZATION))?;
    let current = status.state == SupervisorState::Held
        && allowed.is_some_and(|allowed| {
            !allowed.fenced
                && allowed.boot_session_id == status.clock.boot_session_id
                && status.clock.continuous < allowed.deadline
        });
    if current {
        Ok(())
    } else {
        ended("Access to the leased device has ended.")
    }
}

/// Excludes other writers of the authorization. `None` when the storage is gone: the lock
/// never creates the directory again, which a removal would have to treat as tampering.
fn authorization_lock(storage: &Path) -> Result<Option<FileLock>> {
    match FileLock::take(&storage.join("lease-authorization.lock"), true) {
        Ok(lock) => Ok(lock),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => refuse(Code::Storage, "The lease authorization cannot be locked."),
    }
}

fn check_grant(grant: &Grant, lease: Uuid) -> Result<()> {
    if grant.lease != lease
        || grant.revision < 1
        || !grant.remaining_seconds.is_finite()
        || grant.remaining_seconds < 0.0
    {
        return refuse(Code::Ownership, "The grant belongs to another lease.");
    }
    Ok(())
}

/// Publishes the current grant as an absolute deadline on the supervisor's clock.
///
/// One revision only ever shortens its deadline, a revision never moves backwards, and a
/// fence is sticky.
pub fn publish(
    host: &dyn Host,
    storage: &Path,
    grant: GrantSource,
    stopping: bool,
) -> Result<Authorization> {
    let Some(launch) = launch(storage)? else {
        return refuse(Code::Ownership, "A grant needs its launch record.");
    };
    let sample = host.clock()?;
    let allowed = grant();
    check_grant(&allowed, launch.lease_id)?;
    let mut value = Authorization {
        version: 1,
        machine_id: launch.machine_id,
        lease_id: launch.lease_id,
        boot_id: launch.boot_id,
        boot_session_id: sample.boot_session_id,
        revision: allowed.revision,
        deadline: (sample.continuous + allowed.remaining_seconds - DEADLINE_MARGIN).max(0.0),
        fenced: stopping || allowed.fenced,
    };
    let Some(_lock) = authorization_lock(storage)? else {
        return refuse(Code::StorageMissing, "The device's storage is gone.");
    };
    let path = storage.join(AUTHORIZATION);
    if let Some(previous) = read::<Authorization>(&path)? {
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
        value.fenced |= previous.fenced;
        if allowed.revision == previous.revision {
            value.deadline = value.deadline.min(previous.deadline);
        }
    }
    save(&path, &value)?;
    Ok(value)
}

/// Ends access without needing the grant or the clock. Storage that is gone holds nothing
/// to fence.
pub fn fence(storage: &Path) -> Result<()> {
    let Some(_lock) = authorization_lock(storage)? else {
        return Ok(());
    };
    let path = storage.join(AUTHORIZATION);
    match read::<Authorization>(&path)? {
        Some(previous) if !previous.fenced => save(
            &path,
            &Authorization {
                fenced: true,
                ..previous
            },
        ),
        _ => Ok(()),
    }
}

/// Republishes only when the grant changed, or must be fenced and is not.
pub fn refresh(
    host: &dyn Host,
    storage: &Path,
    grant: GrantSource,
    stopping: bool,
) -> Result<bool> {
    let allowed = grant();
    let stopping = stopping || allowed.fenced;
    let previous: Option<Authorization> = read(&storage.join(AUTHORIZATION))?;
    let current = previous.is_some_and(|previous| {
        previous.lease_id == allowed.lease
            && previous.revision == allowed.revision
            && (previous.fenced || !stopping)
    });
    if !current {
        publish(host, storage, grant, stopping)?;
    }
    Ok(stopping)
}

/// Writes the launch intent and the first deadline, then starts the supervisor.
pub fn start(
    host: &dyn Host,
    storage: &Path,
    mut launch: Launch,
    environment: &BTreeMap<String, String>,
    simulator: Option<Value>,
    grant: GrantSource,
) -> Result<()> {
    let path = storage.join(LAUNCH);
    // No supervisor exists for this storage, so an older authorization is a leftover.
    remove_file(&storage.join(AUTHORIZATION))?;
    save(&path, &launch)?;
    if let Err(error) = publish(host, storage, grant, false) {
        // Nothing was spawned, so the intent is withdrawn and the next attempt starts clean.
        remove_file(&path)?;
        return Err(error);
    }
    let (executable, args) = launch
        .argv
        .split_first()
        .ok_or_else(|| MobileError::new(Code::InvalidSpec, "The launch has no executable."))?;
    let mut request = serde_json::json!({
        "version": 1, "machineId": launch.machine_id, "leaseId": launch.lease_id,
        "bootId": launch.boot_id, "executable": executable, "args": args,
        "env": environment, "cwd": storage,
    });
    if let Some(simulator) = simulator {
        request["simulator"] = simulator;
    }
    match host.supervise(storage, &request) {
        Ok(Supervised {
            pid,
            supervisor_pid,
        }) => {
            launch.pid = Some(pid);
            launch.supervisor_pid = Some(supervisor_pid);
            save(&path, &launch)
        }
        // Only the refusal status proves that nothing was spawned. Any other failure is
        // settled later from the supervisor's lock and the process table.
        Err(failure)
            if failure.exit == Some(SUPERVISOR_REFUSED) && !exists(&storage.join(SUPERVISOR))? =>
        {
            launch.refused = true;
            save(&path, &launch)?;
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

/// Refuses a launch that could not outlive its own boot.
pub fn require_current(grant: &Grant, lease: Uuid) -> Result<()> {
    check_grant(grant, lease)?;
    if grant.fenced || grant.remaining_seconds <= 1.0 {
        return ended("The lease ended before launch.");
    }
    Ok(())
}
