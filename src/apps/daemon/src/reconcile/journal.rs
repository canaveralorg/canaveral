//! The local dispatch journal: one private file per execution that records
//! the pending driver operation and whether its outcome is held.

use super::ReconcileStep;
use crate::workload_host::{DriverOperation, DriverStep, Execution};
use canaveral_domain::{Fingerprint, Operation, PermanentHold};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};
use uuid::Uuid;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Journal {
    pub(super) pending: Option<DriverOperation>,
    pub(super) held: bool,
    pub(super) attempt: u32,
    pub(super) created: bool,
    pub(super) started: bool,
}

pub(super) fn pending_reason(journal: &Journal) -> PermanentHold {
    match journal.pending.map(|operation| operation.step) {
        Some(DriverStep::Create) => PermanentHold::Create,
        Some(DriverStep::Start) => PermanentHold::Start,
        Some(DriverStep::Stop) => PermanentHold::Stop,
        Some(DriverStep::Destroy) => PermanentHold::Destroy,
        None => PermanentHold::Observe,
    }
}

pub(super) fn journal_operation(
    execution: Execution,
    step: DriverStep,
    restart_container: Option<u16>,
    exits: u32,
    attempt: u32,
) -> DriverOperation {
    let (id, _) = operation_id(&(execution, step, restart_container, exits, attempt));
    DriverOperation {
        execution,
        step,
        id,
        restart_container,
    }
}

pub(super) fn held_step(journal: &Journal) -> ReconcileStep {
    journal
        .pending
        .filter(|_| journal.held)
        .map_or(ReconcileStep::Idle, |operation| {
            ReconcileStep::Held(operation.step)
        })
}

pub(super) fn operation_id(value: &impl Serialize) -> (Uuid, Operation) {
    let bytes = serde_json::to_vec(value).expect("serializable execution identity");
    let fingerprint = Fingerprint::of(&bytes);
    let id = Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length"));
    (id, Operation { id, fingerprint })
}

pub(super) fn read_journal(path: &Path) -> io::Result<Journal> {
    match std::fs::File::open(path) {
        Ok(file) => serde_json::from_reader(file).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Journal::default()),
        Err(error) => Err(error),
    }
}

pub(super) fn save_journal(path: &Path, journal: &Journal) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::DirBuilderExt};
    let directory = path.parent().expect("journal parent");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(&serde_json::to_vec(journal).map_err(io::Error::other)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    std::fs::File::open(directory)?.sync_all()?;
    // The directory itself may be new.
    if let Some(parent) = directory.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}
