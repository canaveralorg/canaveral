//! The Compute-private journal of one VM execution. It maps each driver
//! operation ID to its effect on the instance and keeps the instance handle,
//! the current run, the sealed IDs, the exit and restart counters and the
//! observation sequence. The handle is serialised only into this file.

use crate::workload_host::{DriverStep, Execution};
use canaveral_domain::Fingerprint;
use canaveral_vm::{InstanceHandle, RunRef};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::Path};
use uuid::Uuid;

/// One operation ID the driver has written before its engine call.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Entry {
    pub(super) step: DriverStep,
    /// Whether the effect is known to have applied.
    pub(super) applied: bool,
    /// For a start, the run generation before the call.
    pub(super) before: Option<Uuid>,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct VmJournal {
    pub(super) work: Option<Execution>,
    /// The launch digest of the committed spec the instance was prepared for.
    pub(super) launch: Option<Fingerprint>,
    pub(super) handle: Option<InstanceHandle>,
    /// The latest run started for this execution.
    pub(super) run: Option<RunRef>,
    pub(super) operations: BTreeMap<Uuid, Entry>,
    pub(super) sealed: BTreeSet<Uuid>,
    /// The run generation whose exit was acknowledged and counted.
    pub(super) exited: Option<Uuid>,
    /// The run generation a stop of this journal confirmed.
    pub(super) stopped: Option<Uuid>,
    pub(super) exits: u32,
    pub(super) restarts: u32,
    pub(super) sequence: u64,
    /// The instance's destroy completed.
    pub(super) removed: bool,
}

impl VmJournal {
    /// Record that `id` applied.
    pub(super) fn applied(&mut self, id: Uuid, step: DriverStep) {
        let entry = self.operations.entry(id).or_insert(Entry {
            step,
            applied: true,
            before: None,
        });
        entry.applied = true;
    }

    /// Refuse `id` permanently.
    pub(super) fn seal(&mut self, id: Uuid) {
        self.operations.remove(&id);
        self.sealed.insert(id);
    }

    /// Unresolved operations of `step`.
    pub(super) fn unresolved(&self, step: DriverStep) -> impl Iterator<Item = Uuid> + '_ {
        self.operations
            .iter()
            .filter(move |(_, entry)| entry.step == step && !entry.applied)
            .map(|(id, _)| *id)
    }
}

pub(super) fn read<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match std::fs::File::open(path) {
        Ok(file) => serde_json::from_reader(file)
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Replace `path` atomically and durably: a private temporary file in the
/// same directory, fsync, rename and a directory fsync.
pub(super) fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::DirBuilderExt};
    let directory = path.parent().expect("journal parent");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(&serde_json::to_vec(value).map_err(io::Error::other)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    std::fs::File::open(directory)?.sync_all()?;
    // The directory itself may be new.
    if let Some(parent) = directory.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}
