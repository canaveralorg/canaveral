//! Private storage: owner receipts, atomic records and kernel locks.
use crate::error::refuse;
use crate::{Code, MobileError, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Prefix of a journal directory that `forget` has taken away.
const FORGOTTEN: &str = ".forgotten-";

/// The supervisor refuses larger records, so neither side ever writes one.
const RECORD_LIMIT: u64 = 65_536;

fn io_error(what: &str, error: io::Error) -> MobileError {
    MobileError::new(Code::Storage, format!("{what}: {error}."))
}

/// Canonical JSON with sorted keys, whatever map type `serde_json` was built with.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push(':');
                canonical(item, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

pub fn digest(value: &Value) -> String {
    let mut text = String::new();
    canonical(value, &mut text);
    Sha256::digest(text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads a bounded regular file without following a final link.
pub fn read_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let mut data = Vec::new();
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(io::Error::other("larger than its bound"));
    }
    Ok(data)
}

/// A record that exists but cannot be read is an error, never an absent record.
pub fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let data = match read_regular(path, RECORD_LIMIT) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("A device record cannot be read", error)),
    };
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(|_| MobileError::new(Code::Storage, "A device record is malformed."))
}

pub fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Publishes a record by rename, durable before this returns.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let publish = || -> io::Result<()> {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}.tmp", Uuid::new_v4()));
        let temporary = PathBuf::from(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let written = serde_json::to_vec(value)
            .map_err(io::Error::other)
            .and_then(|data| file.write_all(&data))
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, path));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written?;
        sync_dir(path.parent().unwrap_or(Path::new("/")))
    };
    publish().map_err(|error| io_error("A device record cannot be written", error))
}

/// `None` when nothing is at the path. Links are reported, not followed.
pub fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("Device storage cannot be inspected", error)),
    }
}

pub fn exists(path: &Path) -> Result<bool> {
    Ok(metadata(path)?.is_some())
}

pub fn identity(path: &Path) -> Result<Option<String>> {
    Ok(metadata(path)?.map(|found| format!("{}/{}", found.dev(), found.ino())))
}

pub fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(io_error("A device record cannot be removed", error))
        }
        _ => Ok(()),
    }
}

/// Confirms a real directory of this account that nobody else can enter.
pub fn confirm_private(path: &Path) -> Result<()> {
    let found = metadata(path)?;
    let private = found.is_some_and(|found| {
        found.is_dir()
            && found.uid() == unsafe { libc::geteuid() }
            && found.mode() & 0o077 == 0
            && fs::canonicalize(path).is_ok_and(|real| real == path)
    });
    if private {
        Ok(())
    } else {
        refuse(
            Code::Ownership,
            "Device storage must be a real, private directory of this account.",
        )
    }
}

pub fn private_dir(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return refuse(Code::InvalidSpec, "Device storage paths must be absolute.");
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| io_error("Device storage cannot be created", error))?;
    let owned = metadata(path)?
        .is_some_and(|found| found.is_dir() && found.uid() == unsafe { libc::geteuid() });
    if owned {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|error| io_error("Device storage cannot be made private", error))?;
    }
    confirm_private(path)
}

/// A kernel lock that a crashed holder releases. Work it left half done is recovered from
/// its own intent records, so the lock never has to be cleared by hand.
#[derive(Debug)]
pub struct FileLock(File);

impl FileLock {
    /// `None` when another holder has the lock and `wait` is false.
    pub fn take(path: &Path, wait: bool) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let operation = libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB };
        loop {
            if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
                return Ok(Some(Self(file)));
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                ErrorKind::Interrupted => continue,
                ErrorKind::WouldBlock => return Ok(None),
                _ => return Err(error),
            }
        }
    }

    /// Whether the locked file is still the one at this path.
    fn is_at(&self, path: &Path) -> Result<bool> {
        let held = self
            .0
            .metadata()
            .map_err(|error| io_error("A device lock cannot be inspected", error))?;
        Ok(metadata(path)?
            .is_some_and(|found| (found.dev(), found.ino()) == (held.dev(), held.ino())))
    }

    pub fn now(path: &Path, what: &str) -> Result<Self> {
        Self::take(path, false)
            .map_err(|error| io_error("A device lock cannot be opened", error))?
            .ok_or_else(|| MobileError::new(Code::Busy, what))
    }
}

impl Drop for FileLock {
    /// Closing the file is not enough. A child another thread is starting holds a copy of
    /// the descriptor until it execs, and the lock lasts as long as any copy. Unlocking
    /// releases it for all of them.
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The immutable assignment a storage directory belongs to.
pub struct Binding {
    pub machine_id: Uuid,
    pub value: Value,
    pub fingerprint: String,
}

impl Binding {
    pub fn new(machine_id: Uuid, value: Value) -> Self {
        Self {
            machine_id,
            fingerprint: digest(&value),
            value,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct OwnerReceipt {
    fingerprint: String,
    binding: Value,
}

pub enum Stored {
    Present(PathBuf),
    /// This host never created storage for the assignment, or finished removing it.
    Never,
    /// It was created, and it is gone without a removal. A volume may be unmounted.
    Missing,
}

/// Two private roots: device storage, which is deleted with its device, and journals,
/// which outlive it so an interrupted removal can resume.
pub struct Layout {
    pub storage: PathBuf,
    pub journals: PathBuf,
}

impl Layout {
    pub fn new(storage: PathBuf, journals: PathBuf) -> Result<Self> {
        let bad = |path: &Path| {
            !path.is_absolute()
                || path.components().any(|part| {
                    matches!(
                        part,
                        std::path::Component::ParentDir | std::path::Component::CurDir
                    )
                })
        };
        if bad(&storage)
            || bad(&journals)
            || storage.starts_with(&journals)
            || journals.starts_with(&storage)
        {
            return refuse(
                Code::InvalidSpec,
                "Device storage and its journals need separate absolute paths.",
            );
        }
        Ok(Self { storage, journals })
    }

    pub fn device(&self, machine_id: Uuid) -> PathBuf {
        self.storage.join(machine_id.to_string())
    }

    pub fn journal(&self, machine_id: Uuid) -> PathBuf {
        self.journals.join(machine_id.to_string())
    }

    fn materialized(&self, machine_id: Uuid) -> PathBuf {
        self.journal(machine_id).join("storage-created.json")
    }

    /// The record that an assignment is fenced for good. Its name holds the assignment's
    /// fingerprint, so a claim by another assignment only ever fences itself.
    fn fence(&self, binding: &Binding) -> PathBuf {
        self.journal(binding.machine_id)
            .join(format!("fenced-{}.json", binding.fingerprint))
    }

    pub fn fenced(&self, binding: &Binding) -> Result<bool> {
        exists(&self.fence(binding))
    }

    /// Needs no storage, so it also holds for a device that was never created.
    pub fn record_fence(&self, binding: &Binding) -> Result<()> {
        if self.fenced(binding)? {
            return Ok(());
        }
        private_dir(&self.journals)?;
        private_dir(&self.journal(binding.machine_id))?;
        save(&self.fence(binding), &serde_json::json!({ "version": 1 }))
    }

    /// Serializes every change to one assignment, across processes.
    pub fn lock(&self, machine_id: Uuid) -> Result<FileLock> {
        self.lock_by(machine_id, &|path| {
            FileLock::now(path, "Another operation is working on this device.")
        })
    }

    fn lock_by(
        &self,
        machine_id: Uuid,
        take: &dyn Fn(&Path) -> Result<FileLock>,
    ) -> Result<FileLock> {
        private_dir(&self.journals)?;
        let journal = self.journal(machine_id);
        let path = journal.join("assignment.lock");
        for _ in 0..8 {
            let lock = private_dir(&journal).and_then(|()| take(&path));
            // `forget` may have moved the directory away at any point of this. A lock on a
            // file that is no longer there excludes nobody.
            match lock {
                Ok(lock) if lock.is_at(&path)? => return Ok(lock),
                Err(error) if error.code == Code::Busy || exists(&path)? => return Err(error),
                _ => {}
            }
        }
        refuse(Code::Busy, "This device's records are being dropped.")
    }

    /// Drops every record of one assignment. The caller holds its lock. The directory
    /// leaves its name in one step, so whoever comes next starts with a new directory and
    /// a new lock that nothing here touches any more.
    pub fn forget(&self, machine_id: Uuid) -> Result<()> {
        let failed = |error| io_error("Removal journals cannot be deleted", error);
        let dropped = format!("{FORGOTTEN}{machine_id}-{}", Uuid::new_v4());
        fs::rename(self.journal(machine_id), self.journals.join(dropped)).map_err(failed)?;
        sync_dir(&self.journals).map_err(failed)?;
        // What a crash leaves here is nobody's any more, and the next call takes it away.
        for entry in fs::read_dir(&self.journals).map_err(failed)?.flatten() {
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|name| name.starts_with(FORGOTTEN))
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        Ok(())
    }

    /// Finds storage without creating it and confirms that it is this assignment's.
    pub fn find(&self, binding: &Binding) -> Result<Stored> {
        let path = self.device(binding.machine_id);
        if !exists(&path)? {
            return Ok(if exists(&self.materialized(binding.machine_id))? {
                Stored::Missing
            } else {
                Stored::Never
            });
        }
        confirm_private(&path)?;
        let owner: Option<OwnerReceipt> = read(&path.join("canaveral-owner.json"))?;
        match owner {
            Some(owner)
                if owner.fingerprint == binding.fingerprint && owner.binding == binding.value =>
            {
                Ok(Stored::Present(path))
            }
            // The directory is created, then its receipt. A crash between them leaves it empty.
            None if empty(&path)? => Ok(Stored::Never),
            _ => refuse(
                Code::Ownership,
                "Device storage belongs to another assignment or has no owner receipt.",
            ),
        }
    }

    /// Opens this assignment's storage, creating it only when it never existed.
    pub fn open(&self, binding: &Binding) -> Result<PathBuf> {
        private_dir(&self.storage)?;
        let path = match self.find(binding)? {
            Stored::Present(path) => path,
            Stored::Missing => {
                return refuse(
                    Code::StorageMissing,
                    "This device's storage is gone; the device is never created twice.",
                )
            }
            Stored::Never => {
                let path = self.device(binding.machine_id);
                private_dir(&path)?;
                save(
                    &path.join("canaveral-owner.json"),
                    &OwnerReceipt {
                        fingerprint: binding.fingerprint.clone(),
                        binding: binding.value.clone(),
                    },
                )?;
                path
            }
        };
        let marker = self.materialized(binding.machine_id);
        if !exists(&marker)? {
            save(&marker, &serde_json::json!({ "version": 1 }))?;
        }
        Ok(path)
    }

    /// Records that a finished removal left nothing, so absence is expected again.
    pub fn clear_materialized(&self, machine_id: Uuid) -> Result<()> {
        remove_file(&self.materialized(machine_id))
    }
}

/// Only an unfinished owner receipt, which is never anybody's data, may be inside.
fn empty(path: &Path) -> Result<bool> {
    let unfinished =
        |name: &str| name.starts_with("canaveral-owner.json.") && name.ends_with(".tmp");
    let scan = || -> io::Result<bool> {
        for entry in fs::read_dir(path)? {
            if !entry?.file_name().to_str().is_some_and(unfinished) {
                return Ok(false);
            }
        }
        Ok(true)
    };
    scan().map_err(|error| io_error("Device storage cannot be listed", error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp() -> PathBuf {
        let path = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("cvm-store-{}", Uuid::new_v4()));
        private_dir(&path).unwrap();
        path
    }

    fn layout(root: &Path) -> Layout {
        Layout::new(root.join("devices"), root.join("journals")).unwrap()
    }

    #[test]
    fn digest_ignores_key_order_and_sees_every_value() {
        let one: Value = serde_json::from_str(r#"{"b":[1,{"y":2,"x":"\""}],"a":null}"#).unwrap();
        let two: Value = serde_json::from_str(r#"{"a":null,"b":[1,{"x":"\"","y":2}]}"#).unwrap();
        assert_eq!(digest(&one), digest(&two));
        assert_ne!(
            digest(&one),
            digest(&json!({"a": null, "b": [1, {"x": "\""}]}))
        );
        assert_eq!(
            digest(&json!({})),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
    }

    #[test]
    fn records_refuse_links_directories_oversize_and_bad_json() {
        let root = temp();
        let path = root.join("record.json");
        assert_eq!(read::<Value>(&path).unwrap(), None);
        save(&path, &json!({"a": 1.1})).unwrap();
        assert_eq!(read::<Value>(&path).unwrap(), Some(json!({"a": 1.1})));
        assert_eq!(metadata(&path).unwrap().unwrap().mode() & 0o777, 0o600);
        let link = root.join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read::<Value>(&link).is_err());
        assert!(read::<Value>(&root).is_err());
        fs::write(&path, vec![b' '; RECORD_LIMIT as usize + 1]).unwrap();
        assert!(read::<Value>(&path).is_err());
        fs::write(&path, "{").unwrap();
        assert!(read::<Value>(&path).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn storage_is_bound_to_one_assignment() {
        let root = temp();
        let layout = layout(&root);
        let id = Uuid::new_v4();
        let mine = Binding::new(id, json!({"lease": 1}));
        let other = Binding::new(id, json!({"lease": 2}));
        assert!(matches!(layout.find(&mine).unwrap(), Stored::Never));
        drop(layout.lock(id).unwrap());
        let path = layout.open(&mine).unwrap();
        assert_eq!(layout.open(&mine).unwrap(), path);
        assert_eq!(layout.open(&other).unwrap_err().code, Code::Ownership);

        // Storage copied from another assignment carries that assignment's receipt.
        let copy = Uuid::new_v4();
        private_dir(&layout.device(copy)).unwrap();
        fs::copy(
            path.join("canaveral-owner.json"),
            layout.device(copy).join("canaveral-owner.json"),
        )
        .unwrap();
        let copied = Binding::new(copy, json!({"lease": 3}));
        assert_eq!(layout.find(&copied).err().unwrap().code, Code::Ownership);

        // A directory with contents but no receipt is somebody else's.
        let foreign = Uuid::new_v4();
        private_dir(&layout.device(foreign)).unwrap();
        fs::write(layout.device(foreign).join("data"), "x").unwrap();
        let unowned = Binding::new(foreign, json!({}));
        assert_eq!(layout.find(&unowned).err().unwrap().code, Code::Ownership);

        // So is one that others can enter, or a link.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(layout.find(&mine).err().unwrap().code, Code::Ownership);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let moved = root.join("moved");
        fs::rename(&path, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        assert_eq!(layout.find(&mine).err().unwrap().code, Code::Ownership);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vanished_storage_is_never_created_again() {
        let root = temp();
        let layout = layout(&root);
        let mine = Binding::new(Uuid::new_v4(), json!({}));
        drop(layout.lock(mine.machine_id).unwrap());
        let path = layout.open(&mine).unwrap();
        fs::remove_dir_all(&path).unwrap();
        assert!(matches!(layout.find(&mine).unwrap(), Stored::Missing));
        assert_eq!(layout.open(&mine).unwrap_err().code, Code::StorageMissing);
        layout.clear_materialized(mine.machine_id).unwrap();
        assert!(matches!(layout.find(&mine).unwrap(), Stored::Never));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_interrupted_first_creation_is_finished() {
        let root = temp();
        let layout = layout(&root);
        let mine = Binding::new(Uuid::new_v4(), json!({}));
        drop(layout.lock(mine.machine_id).unwrap());
        private_dir(&layout.storage).unwrap();
        private_dir(&layout.device(mine.machine_id)).unwrap();
        let partial = layout
            .device(mine.machine_id)
            .join("canaveral-owner.json.x.tmp");
        fs::write(partial, "{").unwrap();
        assert!(layout.open(&mine).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_lock_excludes_and_is_released_with_its_holder() {
        let root = temp();
        let layout = layout(&root);
        let id = Uuid::new_v4();
        let held = layout.lock(id).unwrap();
        let busy = layout.lock(id).unwrap_err();
        assert_eq!(busy.code, Code::Busy);
        assert!(busy.retryable());
        drop(held);
        // The file is still there. 0.9 treated a leftover lock file as busy for ever.
        assert!(exists(&layout.journal(id).join("assignment.lock")).unwrap());
        assert!(layout.lock(id).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_copied_descriptor_does_not_keep_a_released_lock() {
        let root = temp();
        let layout = layout(&root);
        let id = Uuid::new_v4();
        let held = layout.lock(id).unwrap();
        // What a child holds between its fork and its exec.
        let copy = held.0.try_clone().unwrap();
        drop(held);
        assert!(layout.lock(id).is_ok());
        drop(copy);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_lock_on_records_that_were_dropped_is_not_a_lock() {
        let root = temp();
        let (layout, id) = (layout(&root), Uuid::new_v4());
        let dropped = std::cell::Cell::new(false);
        // The holder before this one drops the records just as the lock is taken.
        let held = layout
            .lock_by(id, &|path| {
                let lock = FileLock::now(path, "busy")?;
                if !dropped.replace(true) {
                    layout.forget(id)?;
                }
                Ok(lock)
            })
            .unwrap();
        assert!(held
            .is_at(&layout.journal(id).join("assignment.lock"))
            .unwrap());
        assert_eq!(layout.lock(id).unwrap_err().code, Code::Busy);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn forgetting_never_touches_what_the_next_holder_made() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let root = temp();
        let (layout, id) = (layout(&root), Uuid::new_v4());
        let (inside, rounds) = (AtomicBool::new(false), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while rounds.load(SeqCst) < 100 {
                        let held = match layout.lock(id) {
                            Ok(held) => held,
                            Err(error) if error.code == Code::Busy => continue,
                            Err(error) => panic!("{error}"),
                        };
                        assert!(!inside.swap(true, SeqCst), "two holders");
                        let mine = layout.journal(id).join("mine");
                        fs::write(&mine, "").unwrap();
                        std::thread::yield_now();
                        assert!(mine.exists(), "an earlier holder deleted this record");
                        inside.store(false, SeqCst);
                        layout.forget(id).unwrap();
                        rounds.fetch_add(1, SeqCst);
                        drop(held);
                    }
                });
            }
        });
        // What a crash left half deleted goes with the next one.
        fs::create_dir(layout.journals.join(".forgotten-x")).unwrap();
        let held = layout.lock(id).unwrap();
        layout.forget(id).unwrap();
        drop(held);
        assert_eq!(fs::read_dir(&layout.journals).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn roots_are_absolute_and_do_not_overlap() {
        for (storage, journals) in [
            ("devices", "/j"),
            ("/a", "/a/j"),
            ("/a/b", "/a"),
            ("/a/../b", "/c"),
        ] {
            assert!(Layout::new(storage.into(), journals.into()).is_err());
        }
    }
}
