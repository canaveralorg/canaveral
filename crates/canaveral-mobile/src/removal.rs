//! Removing a device's storage so that a crash at any point resumes, and never deletes
//! something that was swapped in meanwhile.
//!
//! A journal outside the storage records which directory (by device and inode) is to go.
//! The directory is first renamed to a quarantine name, then deleted. Every entry point
//! that could create storage again finishes an open journal first.
use crate::assignment::Ended;
use crate::error::refuse;
use crate::store::{exists, identity, read, remove_file, save, sync_dir, Binding, Layout};
use crate::{Code, MobileError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Removing,
    Complete,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    version: u8,
    request: Uuid,
    machine_id: Uuid,
    fingerprint: String,
    ended: Ended,
    /// `None` only when nothing was ever created.
    storage: Option<String>,
    registration: Option<String>,
    state: State,
}

/// One removal of one assignment's storage, with the AVD registration that goes with it.
pub struct Removal<'a> {
    pub layout: &'a Layout,
    pub binding: &'a Binding,
    /// A file outside the storage that names it: the AVD's `.ini`.
    pub registration: Option<PathBuf>,
}

const DELETION: &str = "deletion.json";

impl Removal<'_> {
    fn file(&self, name: &str) -> PathBuf {
        self.layout.journal(self.binding.machine_id).join(name)
    }

    fn registered(&self) -> Result<Option<String>> {
        self.registration.as_deref().map_or(Ok(None), identity)
    }

    fn quarantine(&self, request: Uuid) -> PathBuf {
        let name = format!(".removing-{}-{request}", self.binding.machine_id);
        self.layout.storage.join(name)
    }

    /// Continues a removal that this request already journaled. True when it is finished.
    pub fn resume(&self, request: Uuid) -> Result<bool> {
        let path = self.file(DELETION);
        let Some(journal) = read::<Journal>(&path)? else {
            return Ok(false);
        };
        if journal.request != request {
            return refuse(
                Code::Ownership,
                "Another request already removes this device.",
            );
        }
        self.finish(&path, journal)?;
        Ok(true)
    }

    /// Removes the storage. The caller has proven the stop and the ownership of everything
    /// in it. `present` is false when nothing was ever created.
    pub fn remove(&self, request: Uuid, ended: Ended, present: bool) -> Result<()> {
        if exists(&self.quarantine(request))? {
            return refuse(Code::StorageChanged, "The removal quarantine is occupied.");
        }
        let storage = identity(&self.layout.device(self.binding.machine_id))?;
        let registration = self.registered()?;
        if present != storage.is_some() || !present && registration.is_some() {
            return refuse(
                Code::StorageChanged,
                "Device storage changed before its removal.",
            );
        }
        let path = self.file(DELETION);
        let journal = Journal {
            version: 1,
            request,
            machine_id: self.binding.machine_id,
            fingerprint: self.binding.fingerprint.clone(),
            ended,
            storage,
            registration,
            state: State::Removing,
        };
        save(&path, &journal)?;
        self.finish(&path, journal)
    }

    /// A removal was started, so the device is proven stopped and must never boot again.
    pub fn begun(&self) -> Result<bool> {
        exists(&self.file(DELETION))
    }

    fn finish(&self, path: &Path, journal: Journal) -> Result<()> {
        let changed = || {
            refuse(
                Code::StorageChanged,
                "Device storage changed during removal.",
            )
        };
        if journal.machine_id != self.binding.machine_id
            || journal.fingerprint != self.binding.fingerprint
        {
            return refuse(
                Code::Ownership,
                "The removal journal is another assignment's.",
            );
        }
        let storage = self.layout.device(journal.machine_id);
        let quarantine = self.quarantine(journal.request);
        let (remaining, staged) = (identity(&storage)?, identity(&quarantine)?);
        let registered = self.registered()?;
        if journal.state == State::Complete {
            return if remaining.is_some() || staged.is_some() || registered.is_some() {
                changed()
            } else {
                Ok(())
            };
        }
        if remaining.is_some() && staged.is_some()
            || remaining.is_some() && remaining != journal.storage
            || staged.is_some() && staged != journal.storage
            || registered.is_some() && registered != journal.registration
        {
            return changed();
        }
        if journal.storage.is_some() && !self.layout.storage.exists() {
            return refuse(
                Code::StorageMissing,
                "The device storage root is not available.",
            );
        }
        let incomplete = |_| {
            MobileError::new(
                Code::RemovalIncomplete,
                "Device storage could not be removed completely; the removal is resumed later.",
            )
        };
        if remaining.is_some() {
            std::fs::rename(&storage, &quarantine).map_err(incomplete)?;
        }
        if let Some(registration) = &self.registration {
            remove_file(registration)?;
            if let Some(parent) = registration.parent().filter(|parent| parent.exists()) {
                sync_dir(parent).map_err(incomplete)?;
            }
        }
        if exists(&quarantine)? {
            std::fs::remove_dir_all(&quarantine).map_err(incomplete)?;
        }
        if self.layout.storage.exists() {
            sync_dir(&self.layout.storage).map_err(incomplete)?;
        }
        self.layout.clear_materialized(journal.machine_id)?;
        save(
            path,
            &Journal {
                state: State::Complete,
                ..journal
            },
        )
    }

    /// Drops the journals of a finished removal.
    pub fn forget(&self) -> Result<()> {
        let done = read::<Journal>(&self.file(DELETION))?
            .is_some_and(|journal| journal.state == State::Complete);
        if !done {
            return refuse(Code::RemovalIncomplete, "This device is not removed yet.");
        }
        std::fs::remove_dir_all(self.layout.journal(self.binding.machine_id))
            .map_err(|_| MobileError::new(Code::Storage, "Removal journals cannot be deleted."))
    }
}
