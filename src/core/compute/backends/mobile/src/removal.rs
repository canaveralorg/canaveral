//! Removing a device's storage so that a crash at any point resumes, and never deletes
//! something that was swapped in meanwhile.
//!
//! A journal outside the storage records which request removes which directory (by device
//! and inode). Nothing is deleted before it is durable. Then the device tools delete what
//! only they can, and the directory is renamed to a quarantine name and deleted. Every
//! entry point that could create storage again finishes an open journal first.
//!
//! The storage root, the journal and the registration's directory are opened and checked
//! once per step. Every name is looked up, renamed and deleted relative to those held
//! directories, and a directory is only deleted through its own held descriptor after it
//! proved to be the one the journal names.
use crate::assignment::Ended;
use crate::error::refuse;
use crate::store::{
    identity_of, inspect_at, open_directory_at, read_at, remove_tree_at, rename_held_at,
    root_directory, save_at, stat_identity, sync_at, Binding, Directory, Layout,
};
use crate::{Code, MobileError, Result};
use rustix::fs::{self as fd, AtFlags, FileType};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::PathBuf;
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

/// A file outside the storage that names it, such as an AVD's `.ini`: a name in a
/// directory that is opened through the same checks as the storage roots.
pub struct Registration {
    pub directory: PathBuf,
    pub name: String,
}

/// One removal of one assignment's storage, with the AVD registration that goes with it.
pub struct Removal<'a> {
    pub layout: &'a Layout,
    pub binding: &'a Binding,
    pub registration: Option<Registration>,
}

/// Deletes what the device's own tools have to delete, inside the given storage. It is
/// called again after a crash, so it must accept work that is already done.
pub type Dispose<'a> = &'a dyn Fn(&Directory) -> Result<()>;

const DELETION: &str = "deletion.json";
const VERSION: u8 = 1;

/// What a name in a held directory refers to now: its identity and, for a directory, the
/// directory itself, held so that what is done next is done to that directory.
struct Named {
    identity: String,
    directory: Option<File>,
}

fn changed<T>() -> Result<T> {
    refuse(
        Code::StorageChanged,
        "Device storage changed during removal.",
    )
}

fn incomplete<E>(_: E) -> MobileError {
    MobileError::new(
        Code::RemovalIncomplete,
        "Device storage could not be removed completely; the removal is resumed later.",
    )
}

/// The entry is inspected without following it, then opened if it is a directory. Both
/// must be the same object, or something was swapped in between.
fn named(parent: &File, name: &str) -> Result<Option<Named>> {
    let Some(found) = inspect_at(parent, name)? else {
        return Ok(None);
    };
    let identity = stat_identity(&found);
    if !FileType::from_raw_mode(found.st_mode).is_dir() {
        return Ok(Some(Named {
            identity,
            directory: None,
        }));
    }
    let directory = open_directory_at(parent, name).or_else(|_| changed())?;
    let opened = directory.metadata().map_err(incomplete)?;
    if identity_of(&opened) != identity {
        return changed();
    }
    Ok(Some(Named {
        identity,
        directory: Some(directory),
    }))
}

/// The registration as the driver validated it: its checked directory, held, and the
/// identity of the file it read there, or `None` when there was none.
pub struct HeldRegistration {
    pub directory: File,
    pub identity: Option<String>,
}

/// One removal's journal, read from the journal directory that the call holds.
fn read_journal(directory: &File, binding: &Binding) -> Result<Option<Journal>> {
    let Some(journal) = read_at::<Journal>(directory, DELETION)? else {
        return Ok(None);
    };
    if journal.version != VERSION
        || journal.machine_id != binding.machine_id
        || journal.fingerprint != binding.fingerprint
    {
        return refuse(
            Code::Ownership,
            "The removal journal is another assignment's or of an unknown version.",
        );
    }
    Ok(Some(journal))
}

impl Removal<'_> {
    fn device_name(&self) -> String {
        self.binding.machine_id.to_string()
    }

    fn quarantine(&self, request: Uuid) -> String {
        format!(".removing-{}-{request}", self.binding.machine_id)
    }

    /// The registration's directory with the current identity of its file. It is the
    /// directory the driver holds, or, when a removal resumes, the one opened again
    /// through the trusted-root checks.
    fn registered(&self, held: Option<&File>) -> Result<Option<(File, &str, Option<String>)>> {
        let Some(registration) = &self.registration else {
            return Ok(None);
        };
        let directory = match held {
            Some(held) => held.try_clone().map_err(incomplete)?,
            None => match root_directory(&registration.directory, false)? {
                Some(directory) => directory,
                None => return Ok(None),
            },
        };
        let found = inspect_at(&directory, registration.name.as_str())?;
        let identity = found.as_ref().map(stat_identity);
        Ok(Some((directory, registration.name.as_str(), identity)))
    }

    /// Continues a removal that this request already journaled. True when it is finished.
    pub fn resume(&self, request: Uuid, dispose: Dispose) -> Result<bool> {
        let Some(directory) = self.layout.journal_directory(self.binding.machine_id)? else {
            return Ok(false);
        };
        let Some(journal) = read_journal(&directory, self.binding)? else {
            return Ok(false);
        };
        if journal.request != request {
            return refuse(
                Code::Ownership,
                "Another request already removes this device.",
            );
        }
        self.finish(&directory, journal, None, dispose)?;
        Ok(true)
    }

    /// Removes the storage. The caller has proven the stop and the ownership of everything
    /// in `storage`, the directory it found and checked, or `None` when nothing was ever
    /// created. `registration` is what the caller validated of the registration; without
    /// it there must be none. Both must still be what the caller checked.
    pub fn remove(
        &self,
        request: Uuid,
        ended: Ended,
        storage: Option<&Directory>,
        registration: Option<&HeldRegistration>,
        dispose: Dispose,
    ) -> Result<()> {
        let journals = self.layout.journal_created(self.binding.machine_id)?;
        let root = root_directory(&self.layout.storage, false)?;
        let (current, quarantined) = match &root {
            Some(root) => (
                named(root, &self.device_name())?,
                inspect_at(root, self.quarantine(request).as_str())?,
            ),
            None => (None, None),
        };
        if quarantined.is_some() {
            return refuse(Code::StorageChanged, "The removal quarantine is occupied.");
        }
        let held = match storage {
            Some(storage) => Some(identity_of(&storage.file.metadata().map_err(incomplete)?)),
            None => None,
        };
        let validated = registration.and_then(|registration| registration.identity.clone());
        let registered = self
            .registered(registration.map(|registration| &registration.directory))?
            .and_then(|(_, _, identity)| identity);
        if current.map(|found| found.identity) != held
            || registered != validated
            || storage.is_none() && registered.is_some()
        {
            return refuse(
                Code::StorageChanged,
                "Device storage changed before its removal.",
            );
        }
        let journal = Journal {
            version: VERSION,
            request,
            machine_id: self.binding.machine_id,
            fingerprint: self.binding.fingerprint.clone(),
            ended,
            storage: held,
            registration: validated,
            state: State::Removing,
        };
        save_at(&journals, DELETION.as_ref(), &journal)?;
        let held = registration.map(|registration| &registration.directory);
        self.finish(&journals, journal, held, dispose)
    }

    /// A removal was started, so the device is proven stopped and must never boot again.
    pub fn begun(&self) -> Result<bool> {
        match self.layout.journal_directory(self.binding.machine_id)? {
            Some(directory) => Ok(read_journal(&directory, self.binding)?.is_some()),
            None => Ok(false),
        }
    }

    /// Works through one journal, held in `journals` from the first look to its completion.
    fn finish(
        &self,
        journals: &File,
        journal: Journal,
        registration: Option<&File>,
        dispose: Dispose,
    ) -> Result<()> {
        let root = root_directory(&self.layout.storage, false)?;
        let (name, quarantine) = (self.device_name(), self.quarantine(journal.request));
        let (remaining, staged) = match &root {
            Some(root) => (named(root, &name)?, named(root, &quarantine)?),
            None => (None, None),
        };
        let registered = self.registered(registration)?;
        let found = registered.as_ref().and_then(|(_, _, found)| found.clone());
        let identity = |found: &Option<Named>| found.as_ref().map(|found| found.identity.clone());
        let (remaining_id, staged_id) = (identity(&remaining), identity(&staged));
        if journal.state == State::Complete {
            return if remaining.is_some() || staged.is_some() || found.is_some() {
                changed()
            } else {
                Ok(())
            };
        }
        if remaining.is_some() && staged.is_some()
            || remaining.is_some() && remaining_id != journal.storage
            || staged.is_some() && staged_id != journal.storage
            || found.is_some() && found != journal.registration
        {
            return changed();
        }
        if journal.storage.is_some() && root.is_none() {
            return refuse(
                Code::StorageMissing,
                "The device storage root is not available.",
            );
        }
        // The journal names a directory, so whatever is at either name is a directory, and
        // either can only be there when the root is.
        let held = |found: Option<Named>| found.and_then(|found| found.directory);
        let mut staged = held(staged);
        if let (Some(root), Some(remaining)) = (&root, held(remaining)) {
            let storage = Directory {
                file: remaining,
                path: self.layout.device(journal.machine_id),
            };
            dispose(&storage)?;
            rename_held_at(root, &name, &quarantine, &storage.file).map_err(incomplete)?;
            staged = Some(storage.file);
        }
        if let Some((directory, file, found)) = &registered {
            if found.is_some() {
                // Unlinked only while it is still the file the journal names, in the
                // directory that was checked, also when the removal resumes.
                let current = inspect_at(directory, *file)?.map(|found| stat_identity(&found));
                if current != journal.registration {
                    return changed();
                }
                match fd::unlinkat(directory, *file, AtFlags::empty()) {
                    Ok(()) | Err(Errno::NOENT) => {}
                    Err(error) => return Err(incomplete(error)),
                }
                sync_at(directory).map_err(incomplete)?;
            }
        }
        if let Some(root) = &root {
            if let Some(staged) = staged {
                remove_tree_at(root, quarantine.as_ref(), &staged).map_err(incomplete)?;
            }
            sync_at(root).map_err(incomplete)?;
        }
        Layout::clear_materialized_in(journals)?;
        save_at(
            journals,
            DELETION.as_ref(),
            &Journal {
                state: State::Complete,
                ..journal
            },
        )
    }

    /// Drops the journals of a finished removal, after a last look that nothing came back.
    pub fn forget(&self) -> Result<()> {
        let held = self.layout.journal_held(self.binding.machine_id)?;
        let journal = match &held {
            Some((_, directory)) => read_journal(directory, self.binding)?,
            None => None,
        };
        match (held, journal) {
            (Some((root, directory)), Some(journal)) if journal.state == State::Complete => {
                self.finish(&directory, journal, None, &|_| Ok(()))?;
                self.layout
                    .forget_held(self.binding.machine_id, &root, &directory)
            }
            _ => refuse(Code::RemovalIncomplete, "This device is not removed yet."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::private_dir;
    use serde_json::json;
    use std::fs;

    #[test]
    fn a_directory_swapped_in_during_removal_is_never_deleted() {
        let root = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("cvm-removal-{}", Uuid::new_v4()));
        private_dir(&root).unwrap();
        let layout = Layout::new(root.join("devices"), root.join("journals")).unwrap();
        let binding = Binding::new(Uuid::new_v4(), json!({ "lease": 1 }));
        let _lock = layout.lock(binding.machine_id).unwrap();
        let storage = layout.open(&binding).unwrap();
        storage.save("data.json", &json!(1)).unwrap();
        let removal = Removal {
            layout: &layout,
            binding: &binding,
            registration: None,
        };
        let (path, moved) = (storage.path.clone(), root.join("moved"));
        let swap = |path: &std::path::Path| {
            fs::rename(path, &moved).unwrap();
            fs::create_dir(path).unwrap();
            fs::write(path.join("theirs"), "x").unwrap();
        };

        // Swapped before the removal: nothing is journaled.
        swap(&path);
        let request = Uuid::new_v4();
        let early = removal.remove(request, Ended::Released, Some(&storage), None, &|_| Ok(()));
        assert_eq!(early.unwrap_err().code, Code::StorageChanged);
        assert!(!removal.begun().unwrap());
        fs::remove_dir_all(&path).unwrap();
        fs::rename(&moved, &path).unwrap();

        // Swapped after the checks, while the device tools run: the rename refuses it, and
        // a resumed removal sees the change. Neither directory loses anything.
        let during = removal.remove(request, Ended::Released, Some(&storage), None, &|held| {
            swap(&held.path);
            Ok(())
        });
        assert_eq!(during.unwrap_err().code, Code::RemovalIncomplete);
        let resumed = removal.resume(request, &|_| Ok(()));
        assert_eq!(resumed.unwrap_err().code, Code::StorageChanged);
        assert!(path.join("theirs").exists());
        assert!(moved.join("data.json").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_the_registration_that_was_validated_is_deleted() {
        use crate::store::{identity_of, open_directory_at};
        let root = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("cvm-removal-{}", Uuid::new_v4()));
        private_dir(&root).unwrap();
        let layout = Layout::new(root.join("devices"), root.join("journals")).unwrap();
        let binding = Binding::new(Uuid::new_v4(), json!({ "lease": 1 }));
        let _lock = layout.lock(binding.machine_id).unwrap();
        let storage = layout.open(&binding).unwrap();
        let avds = root.join("devices/avds");
        private_dir(&avds).unwrap();
        let ini = avds.join("device.ini");
        let removal = Removal {
            layout: &layout,
            binding: &binding,
            registration: Some(Registration {
                directory: avds.clone(),
                name: "device.ini".into(),
            }),
        };
        // What the driver read and validated, held with its AVD home.
        let validated = || {
            fs::write(&ini, "path=ours").unwrap();
            HeldRegistration {
                directory: open_directory_at(fd::CWD, &avds).unwrap(),
                identity: Some(identity_of(&fs::symlink_metadata(&ini).unwrap())),
            }
        };
        // Made beside the old file and renamed over it, so it cannot reuse the old inode.
        let replace = || {
            fs::write(avds.join("next"), "path=theirs").unwrap();
            fs::rename(avds.join("next"), &ini).unwrap();
        };
        let request = Uuid::new_v4();

        // Replaced after it was read: nothing is journaled and the new file stays.
        let held = validated();
        replace();
        let refused = removal.remove(
            request,
            Ended::Released,
            Some(&storage),
            Some(&held),
            &|_| Ok(()),
        );
        assert_eq!(refused.unwrap_err().code, Code::StorageChanged);
        assert!(!removal.begun().unwrap());
        assert_eq!(fs::read_to_string(&ini).unwrap(), "path=theirs");

        // Replaced after the journal, before the removal resumes: it stays too.
        let held = validated();
        let interrupted = removal.remove(
            request,
            Ended::Released,
            Some(&storage),
            Some(&held),
            &|_| refuse(Code::RemovalIncomplete, "interrupted"),
        );
        assert_eq!(interrupted.unwrap_err().code, Code::RemovalIncomplete);
        replace();
        let resumed = removal.resume(request, &|_| Ok(()));
        assert_eq!(resumed.unwrap_err().code, Code::StorageChanged);
        assert_eq!(fs::read_to_string(&ini).unwrap(), "path=theirs");

        // The validated file itself goes with the storage.
        fs::remove_file(&ini).unwrap();
        fs::write(&ini, "path=ours").unwrap();
        let other = Uuid::new_v4();
        let binding = Binding::new(Uuid::new_v4(), json!({ "lease": 2 }));
        let removal = Removal {
            binding: &binding,
            ..removal
        };
        drop(layout.lock(binding.machine_id).unwrap());
        let storage = layout.open(&binding).unwrap();
        let held = validated();
        removal
            .remove(other, Ended::Released, Some(&storage), Some(&held), &|_| {
                Ok(())
            })
            .unwrap();
        assert!(!ini.exists());
        assert!(!storage.path.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
