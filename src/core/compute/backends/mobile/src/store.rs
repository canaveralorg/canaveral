//! Private storage: owner receipts, atomic records and kernel locks.
use crate::error::refuse;
use crate::{Code, MobileError, Result};
use rustix::fs::{self as fd, AtFlags, Dir, Mode, OFlags};
use rustix::io::Errno;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

/// Prefix of a journal directory that `forget` has taken away.
const FORGOTTEN: &str = ".forgotten-";

/// The supervisor refuses larger records, so neither side ever writes one.
const RECORD_LIMIT: u64 = 65_536;
const OWNER_RECEIPT: &str = "canaveral-owner.json";
const MATERIALIZED: &str = "storage-created.json";
const ASSIGNMENT_LOCK: &str = "assignment.lock";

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
    bounded_record(file, limit)
}

fn bounded_record(file: File, limit: u64) -> io::Result<Vec<u8>> {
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
    decode_record(read_regular(path, RECORD_LIMIT))
}

pub fn read_at<T: DeserializeOwned>(directory: &File, name: &str) -> Result<Option<T>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let data = open_at(directory, name, flags, Mode::empty())
        .and_then(|file| bounded_record(file, RECORD_LIMIT));
    decode_record(data)
}

fn decode_record<T: DeserializeOwned>(data: io::Result<Vec<u8>>) -> Result<Option<T>> {
    let data = match data {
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
    let failed = |error| io_error("A device record cannot be written", error);
    let name = path
        .file_name()
        .ok_or_else(|| failed(io::Error::from(ErrorKind::InvalidInput)))?;
    let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
    let directory = File::open(parent.unwrap_or(Path::new("."))).map_err(failed)?;
    save_at(&directory, name, value)
}

pub fn save_at<T: Serialize>(directory: &File, name: &OsStr, value: &T) -> Result<()> {
    let publish = || -> io::Result<()> {
        let mut temporary = name.to_owned();
        temporary.push(format!(".{}.tmp", Uuid::new_v4()));
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let mut file = open_at(directory, &temporary, flags, Mode::RUSR | Mode::WUSR)?;
        let written = serde_json::to_vec(value)
            .map_err(io::Error::other)
            .and_then(|data| file.write_all(&data))
            .and_then(|()| file.sync_all())
            .and_then(|()| Ok(fd::renameat(directory, &temporary, directory, name)?));
        if written.is_err() {
            let _ = fd::unlinkat(directory, &temporary, AtFlags::empty());
        }
        written?;
        open_at(directory, ".", OFlags::RDONLY | DIRECTORY, Mode::empty())?.sync_all()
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
    Ok(metadata(path)?.map(|found| identity_of(&found)))
}

pub fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(io_error("A device record cannot be removed", error))
        }
        _ => Ok(()),
    }
}

pub fn remove_file_at(directory: &File, name: &str) -> Result<()> {
    match fd::unlinkat(directory, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(io_error("A device record cannot be removed", error.into())),
    }
}

/// Confirms a real directory of this account that nobody else can enter.
///
/// The directory is opened one name at a time from `/`, never through a link, and the
/// owner and mode are read from that open directory, so both checks are about the same
/// object. realpath(3) is not used: macOS answers it from a name cache that can still
/// hold the old name of a directory that was renamed away, for a directory that never
/// moved.
pub fn confirm_private(path: &Path) -> Result<File> {
    checked_private(open_unlinked(path))
}

pub fn confirm_private_child(parent: &File, name: &str) -> Result<File> {
    checked_private(open_directory_at(parent, name))
}

fn checked_private(directory: io::Result<File>) -> Result<File> {
    let directory = match directory {
        Ok(directory) => directory,
        Err(error) if not_a_directory(&error) => return private_directory_required(),
        Err(error) => return Err(io_error("Device storage cannot be inspected", error)),
    };
    let found = directory
        .metadata()
        .map_err(|error| io_error("Device storage cannot be inspected", error))?;
    if found.is_dir() && owned_by_us(found.uid()) && found.mode() & 0o077 == 0 {
        Ok(directory)
    } else {
        private_directory_required()
    }
}

fn private_directory_required<T>() -> Result<T> {
    refuse(
        Code::Ownership,
        "Device storage must be a real, private directory of this account.",
    )
}

fn owned_by_us(uid: u32) -> bool {
    uid == unsafe { libc::geteuid() }
}

/// Path-only tools still need a name. Check that it still names the checked directory.
pub fn recheck_private(path: &Path, held: &File) -> Result<()> {
    let inspected = |error| io_error("Device storage cannot be inspected", error);
    let original = held.metadata().map_err(inspected)?;
    let current = confirm_private(path)?.metadata().map_err(inspected)?;
    if same_identity(&original, &current) {
        Ok(())
    } else {
        private_directory_required()
    }
}

/// Nothing is there, or what is there is a link or no directory, on the way or at the end.
fn not_a_directory(error: &io::Error) -> bool {
    error.kind() == ErrorKind::NotFound
        || error.kind() == ErrorKind::InvalidInput
        || matches!(
            error.raw_os_error(),
            Some(libc::ELOOP | libc::ENOTDIR | libc::EMLINK)
        )
}

/// Opens a directory by walking down from `/` one name at a time, refusing a relative
/// path, `..` and a link at any step. Opening only for search keeps a directory that
/// may be entered but not listed, such as a home directory's parent, on the way.
fn open_unlinked(path: &Path) -> io::Result<File> {
    let invalid = || io::Error::new(ErrorKind::InvalidInput, "not an absolute path of names");
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(invalid());
    }
    let mut directory = open_directory_at(fd::CWD, "/")?;
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(invalid());
        };
        directory = open_directory_at(&directory, name)?;
    }
    Ok(directory)
}

const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn open_directory_at(parent: impl AsFd, name: impl rustix::path::Arg) -> io::Result<File> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const SEARCH: OFlags = OFlags::PATH;
    #[cfg(target_vendor = "apple")]
    const SEARCH: OFlags = OFlags::from_bits_retain(libc::O_SEARCH as _);
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    const SEARCH: OFlags = OFlags::RDONLY;
    open_at(parent, name, DIRECTORY | SEARCH, Mode::empty())
}

fn open_at(
    parent: impl AsFd,
    name: impl rustix::path::Arg,
    flags: OFlags,
    mode: Mode,
) -> io::Result<File> {
    name.into_with_c_str(|name| loop {
        match fd::openat(&parent, name, flags, mode) {
            Ok(file) => return Ok(File::from(file)),
            Err(error) if error == Errno::INTR => continue,
            Err(error) => return Err(error),
        }
    })
    .map_err(Into::into)
}

/// The same `dev/ino` form as [`identity`].
fn identity_of(found: &fs::Metadata) -> String {
    format!("{}/{}", found.dev(), found.ino())
}

fn same_identity(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    (left.dev(), left.ino()) == (right.dev(), right.ino())
}

pub fn private_dir(path: &Path) -> Result<File> {
    if !path.is_absolute() {
        return refuse(Code::InvalidSpec, "Device storage paths must be absolute.");
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| io_error("Device storage cannot be created", error))?;
    let owned = metadata(path)?.is_some_and(|found| found.is_dir() && owned_by_us(found.uid()));
    if owned {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|error| io_error("Device storage cannot be made private", error))?;
    }
    confirm_private(path)
}

pub fn private_child(parent: &File, name: &str) -> Result<File> {
    match fd::mkdirat(parent, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(io_error("Device storage cannot be created", error.into())),
    }
    let found = inspect_at(parent, name)?;
    if found.is_some_and(|found| {
        fd::FileType::from_raw_mode(found.st_mode).is_dir()
            && owned_by_us(found.st_uid)
            && found.st_mode & 0o7777 != 0o700
    }) {
        // The parent is private and the entry above was inspected without following links.
        fd::chmodat(parent, name, Mode::RWXU, AtFlags::empty())
            .map_err(|error| io_error("Device storage cannot be made private", error.into()))?;
    }
    confirm_private_child(parent, name)
}

fn inspect_at(parent: &File, name: &str) -> Result<Option<fd::Stat>> {
    match fd::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(io_error("Device storage cannot be inspected", error.into())),
    }
}

pub fn exists_at(parent: &File, name: &str) -> Result<bool> {
    Ok(inspect_at(parent, name)?.is_some())
}

pub fn remove_empty_child(parent: &File, name: &str, held: &File) -> io::Result<()> {
    let current = open_directory_at(parent, name)?.metadata()?;
    if !same_identity(&current, &held.metadata()?) {
        return Err(io::Error::other("the directory changed"));
    }
    fd::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    Ok(())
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
        Self::acquire(file, wait)
    }

    fn now_at(directory: &File, name: &str, what: &str) -> Result<Self> {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = match open_at(directory, name, flags, Mode::RUSR | Mode::WUSR) {
            Ok(file) => file,
            // A directory removed by forget cannot acquire a new lock file.
            Err(error) if error.kind() == ErrorKind::NotFound => return refuse(Code::Busy, what),
            Err(error) => return Err(io_error("A device lock cannot be opened", error)),
        };
        Self::acquire(file, false)
            .map_err(|error| io_error("A device lock cannot be opened", error))?
            .ok_or_else(|| MobileError::new(Code::Busy, what))
    }

    fn acquire(file: File, wait: bool) -> io::Result<Option<Self>> {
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

    /// Whether the locked file is still the assignment's named lock.
    fn is_at(&self, journals: &File, name: &str) -> Result<bool> {
        let current = || -> io::Result<File> {
            let directory = open_directory_at(journals, name)?;
            let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            open_at(&directory, ASSIGNMENT_LOCK, flags, Mode::empty())
        };
        let inspected = |error| io_error("A device lock cannot be inspected", error);
        let held = self.0.metadata().map_err(inspected)?;
        match current() {
            Ok(file) => Ok(same_identity(&file.metadata().map_err(inspected)?, &held)),
            Err(error) if not_a_directory(&error) => Ok(false),
            Err(error) => Err(inspected(error)),
        }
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
        self.journal(machine_id).join(MATERIALIZED)
    }

    /// The record that an assignment is fenced for good. Its name holds the assignment's
    /// fingerprint, so a claim by another assignment only ever fences itself.
    fn fence_name(binding: &Binding) -> String {
        format!("fenced-{}.json", binding.fingerprint)
    }

    pub fn fenced(&self, binding: &Binding) -> Result<bool> {
        exists(
            &self
                .journal(binding.machine_id)
                .join(Self::fence_name(binding)),
        )
    }

    /// Needs no storage, so it also holds for a device that was never created.
    pub fn record_fence(&self, binding: &Binding) -> Result<()> {
        let journals = private_dir(&self.journals)?;
        let journal = private_child(&journals, &binding.machine_id.to_string())?;
        let name = Self::fence_name(binding);
        if inspect_at(&journal, &name)?.is_none() {
            save_at(
                &journal,
                name.as_ref(),
                &serde_json::json!({ "version": 1 }),
            )?;
        }
        Ok(())
    }

    /// Serializes every change to one assignment, across processes.
    pub fn lock(&self, machine_id: Uuid) -> Result<FileLock> {
        self.lock_by(machine_id, &|directory| {
            FileLock::now_at(
                directory,
                ASSIGNMENT_LOCK,
                "Another operation is working on this device.",
            )
        })
    }

    fn lock_by(
        &self,
        machine_id: Uuid,
        take: &dyn Fn(&File) -> Result<FileLock>,
    ) -> Result<FileLock> {
        let journals = private_dir(&self.journals)?;
        let name = machine_id.to_string();
        let journal = self.journal(machine_id);
        // A failure that may have come from a directory `forget` took away, kept in case
        // the attempts run out on it.
        let mut unsure = None;
        for _ in 0..8 {
            // Held open for the attempt, the directory keeps its inode, so a directory made
            // after it went away never has the same number, also where numbers are reused.
            let before = open_directory_at(&journals, name.as_str()).ok();
            let was_missing = before.is_none();
            let (lock, attempted) = match private_child(&journals, &name) {
                Ok(directory) => (take(&directory), Some(directory)),
                Err(error) => (Err(error), before),
            };
            // `forget` may have moved the directory away at any point of this. A lock on a
            // file that is no longer there excludes nobody, and a failure in a directory
            // that went away says nothing about the one the next holder makes. A failure
            // in a directory that stayed where it was is real.
            let error = match lock {
                Ok(lock) if lock.is_at(&journals, &name)? => return Ok(lock),
                Ok(_) => {
                    unsure = None;
                    continue;
                }
                Err(error) => error,
            };
            let Some(attempted) = attempted else {
                // There was no directory to compare with.
                unsure = if error.code == Code::Ownership && !exists(&journal)? {
                    None
                } else {
                    Some(error)
                };
                continue;
            };
            let attempted = attempted
                .metadata()
                .map_err(|error| io_error("Removal journals cannot be inspected", error))?;
            if metadata(&journal)?.is_some_and(|named| same_identity(&named, &attempted)) {
                return Err(error);
            }
            unsure = if was_missing && error.code != Code::Busy {
                Some(error)
            } else {
                None
            };
        }
        match unsure {
            Some(error) => Err(error),
            None => refuse(Code::Busy, "This device's records are being dropped."),
        }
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
        let directory = confirm_private(&path)?;
        Ok(if has_owner(&directory, binding)? {
            Stored::Present(path)
        } else {
            Stored::Never
        })
    }

    /// Opens this assignment's storage, creating it only when it never existed.
    pub fn open(&self, binding: &Binding) -> Result<PathBuf> {
        let storage = private_dir(&self.storage)?;
        let name = binding.machine_id.to_string();
        let journal = self.journal(binding.machine_id);
        let (directory, owned) = if inspect_at(&storage, &name)?.is_some() {
            let directory = confirm_private_child(&storage, &name)?;
            let owned = has_owner(&directory, binding)?;
            (directory, owned)
        } else {
            if exists(&journal.join(MATERIALIZED))? {
                return refuse(
                    Code::StorageMissing,
                    "This device's storage is gone; the device is never created twice.",
                );
            }
            (private_child(&storage, &name)?, false)
        };
        if !owned {
            save_at(
                &directory,
                OWNER_RECEIPT.as_ref(),
                &OwnerReceipt {
                    fingerprint: binding.fingerprint.clone(),
                    binding: binding.value.clone(),
                },
            )?;
        }
        let journal = confirm_private(&journal)?;
        if inspect_at(&journal, MATERIALIZED)?.is_none() {
            save_at(
                &journal,
                MATERIALIZED.as_ref(),
                &serde_json::json!({ "version": 1 }),
            )?;
        }
        Ok(self.device(binding.machine_id))
    }

    /// Records that a finished removal left nothing, so absence is expected again.
    pub fn clear_materialized(&self, machine_id: Uuid) -> Result<()> {
        remove_file(&self.materialized(machine_id))
    }
}

fn has_owner(directory: &File, binding: &Binding) -> Result<bool> {
    let owner: Option<OwnerReceipt> = read_at(directory, OWNER_RECEIPT)?;
    match owner {
        Some(owner)
            if owner.fingerprint == binding.fingerprint && owner.binding == binding.value =>
        {
            Ok(true)
        }
        // The directory is created, then its receipt. A crash between them leaves it empty.
        None if empty(directory)? => Ok(false),
        _ => refuse(
            Code::Ownership,
            "Device storage belongs to another assignment or has no owner receipt.",
        ),
    }
}

/// Only an unfinished owner receipt, which is never anybody's data, may be inside.
fn empty(directory: &File) -> Result<bool> {
    let unfinished =
        |name: &str| name.starts_with("canaveral-owner.json.") && name.ends_with(".tmp");
    let scan = || -> io::Result<bool> {
        let readable = open_at(directory, ".", OFlags::RDONLY | DIRECTORY, Mode::empty())?;
        for entry in Dir::new(readable)? {
            let entry = entry?;
            let name = entry.file_name();
            if !matches!(name.to_bytes(), b"." | b"..")
                && !name.to_str().ok().is_some_and(unfinished)
            {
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
    fn privacy_is_checked_on_the_directory_that_was_opened() {
        let root = temp();
        let real = root.join("real");
        private_dir(&real).unwrap();
        confirm_private(&real).unwrap();
        let refused = |path: &Path| confirm_private(path).unwrap_err().code;
        std::os::unix::fs::symlink(&real, root.join("link")).unwrap();
        std::os::unix::fs::symlink(&root, root.join("up")).unwrap();
        fs::write(root.join("file"), "").unwrap();
        for path in [
            root.join("link"),
            root.join("up/real"),
            real.join("../real"),
            PathBuf::from("real"),
            root.join("gone"),
            root.join("file"),
            root.join("file/real"),
        ] {
            assert_eq!(refused(&path), Code::Ownership, "{}", path.display());
        }
        fs::set_permissions(&real, fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(refused(&real), Code::Ownership);
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();

        // A directory that took the name of one that was renamed away is checked for what
        // it is, whatever name a cache still holds for either of them.
        let moved = root.join(".forgotten-real");
        for _ in 0..64 {
            fs::rename(&real, &moved).unwrap();
            private_dir(&real).unwrap();
            confirm_private(&real).unwrap();
            fs::remove_dir_all(&moved).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn records_stay_with_the_checked_directory_after_a_rename() {
        let root = temp();
        let layout = layout(&root);
        let binding = Binding::new(Uuid::new_v4(), json!({ "lease": 1 }));
        let lock = layout.lock(binding.machine_id).unwrap();
        let path = layout.open(&binding).unwrap();
        let directory = confirm_private(&path).unwrap();
        let moved = root.join("moved");
        fs::rename(&path, &moved).unwrap();

        assert!(has_owner(&directory, &binding).unwrap());
        save_at(&directory, "record.json".as_ref(), &json!(17)).unwrap();
        assert_eq!(read::<u32>(&moved.join("record.json")).unwrap(), Some(17));
        assert!(!exists(&path).unwrap());
        assert_eq!(
            recheck_private(&path, &directory).unwrap_err().code,
            Code::Ownership
        );

        drop(lock);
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
            .lock_by(id, &|directory| {
                let lock = FileLock::now_at(directory, ASSIGNMENT_LOCK, "busy")?;
                if !dropped.replace(true) {
                    layout.forget(id)?;
                }
                Ok(lock)
            })
            .unwrap();
        let journals = confirm_private(&layout.journals).unwrap();
        assert!(held.is_at(&journals, &id.to_string()).unwrap());
        assert_eq!(layout.lock(id).unwrap_err().code, Code::Busy);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failure_in_records_that_were_dropped_is_not_a_failure() {
        let root = temp();
        let (layout, id) = (layout(&root), Uuid::new_v4());
        drop(layout.lock(id).unwrap());
        let calls = std::cell::Cell::new(0);
        // The holder before this one drops the records, and the one after it makes new
        // ones, while this attempt fails on the directory that went away.
        let held = layout
            .lock_by(id, &|directory| {
                calls.set(calls.get() + 1);
                if calls.get() > 1 {
                    return FileLock::now_at(directory, ASSIGNMENT_LOCK, "busy");
                }
                layout.forget(id)?;
                drop(layout.lock(id)?);
                refuse(Code::Ownership, "gone")
            })
            .unwrap();
        assert_eq!(calls.get(), 2);
        let journals = confirm_private(&layout.journals).unwrap();
        assert!(held.is_at(&journals, &id.to_string()).unwrap());
        drop(held);

        // A failure in a directory that stays where it is is reported, also the first time
        // the directory is made.
        for id in [id, Uuid::new_v4()] {
            let failed = layout
                .lock_by(id, &|_| refuse(Code::Ownership, "real"))
                .unwrap_err();
            assert_eq!(failed.code, Code::Ownership);
        }

        // So is one that keeps taking the directory with it, rather than being called busy.
        let always_dropped = Uuid::new_v4();
        let failed = layout
            .lock_by(always_dropped, &|_| {
                fs::remove_dir_all(layout.journal(always_dropped)).unwrap();
                refuse(Code::Ownership, "real")
            })
            .unwrap_err();
        assert_eq!(failed.code, Code::Ownership);
        fs::remove_dir_all(root).unwrap();
    }

    /// Four holders take the lock, write a record and drop the records, `rounds` times.
    fn forget_while_others_lock(layout: &Layout, id: Uuid, rounds: usize) {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let (inside, done) = (AtomicBool::new(false), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while done.load(SeqCst) < rounds {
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
                        done.fetch_add(1, SeqCst);
                        drop(held);
                    }
                });
            }
        });
    }

    #[test]
    fn forgetting_never_touches_what_the_next_holder_made() {
        let root = temp();
        let (layout, id) = (layout(&root), Uuid::new_v4());
        forget_while_others_lock(&layout, id, 100);
        // What a crash left half deleted goes with the next one.
        fs::create_dir(layout.journals.join(".forgotten-x")).unwrap();
        let held = layout.lock(id).unwrap();
        layout.forget(id).unwrap();
        drop(held);
        assert_eq!(fs::read_dir(&layout.journals).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    /// The queue failure of `forgetting_never_touches_what_the_next_holder_made` came about
    /// once in a few dozen runs, so the same contention runs here for far longer.
    #[test]
    fn forgetting_stays_safe_over_many_rounds() {
        let root = temp();
        let layout = layout(&root);
        for _ in 0..20 {
            forget_while_others_lock(&layout, Uuid::new_v4(), 100);
        }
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
