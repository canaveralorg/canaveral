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
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::MetadataExt;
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
pub fn read_at<T: DeserializeOwned>(directory: &File, name: &str) -> Result<Option<T>> {
    decode_record(read_regular_at(directory, name, RECORD_LIMIT))
}

/// Like [`read_at`], for a record that something else may have put there: one that this
/// account does not own is refused as foreign.
pub fn read_owned_at<T: DeserializeOwned>(directory: &File, name: &str) -> Result<Option<T>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match open_at(directory, name, flags, Mode::empty()) {
        Ok(file) => file,
        Err(error) => return decode_record(Err(error)),
    };
    let found = file
        .metadata()
        .map_err(|error| io_error("A device record cannot be read", error))?;
    if !owned_by_us(found.uid()) {
        return refuse(
            Code::Ownership,
            "A device record belongs to another account.",
        );
    }
    decode_record(bounded_record(file, RECORD_LIMIT))
}

/// Reads a bounded regular file in a held directory without following a final link.
pub fn read_regular_at(directory: &File, name: &str, limit: u64) -> io::Result<Vec<u8>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    bounded_record(open_at(directory, name, flags, Mode::empty())?, limit)
}

/// Like [`read_regular_at`], with the `dev/ino` identity of the file that was read.
pub fn read_identified_at(
    directory: &File,
    name: &str,
    limit: u64,
) -> io::Result<(String, Vec<u8>)> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = open_at(directory, name, flags, Mode::empty())?;
    let identity = identity_of(&file.metadata()?);
    Ok((identity, bounded_record(file, limit)?))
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

/// Publishes a record by rename, durable before this returns.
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

pub fn checked_private(directory: io::Result<File>) -> Result<File> {
    let directory = match directory {
        Ok(directory) => directory,
        Err(error) if not_a_directory(&error) => return private_directory_required(),
        Err(error) => return Err(io_error("Device storage cannot be inspected", error)),
    };
    let found = directory
        .metadata()
        .map_err(|error| io_error("Device storage cannot be inspected", error))?;
    if found.is_dir()
        && owned_by_us(found.uid())
        && found.mode() & 0o077 == 0
        && !acl::allows(&directory, acl::Rights::Any)?
    {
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
    #[cfg(test)]
    if let Some(account) = tests::ACCOUNT.get() {
        return uid == account;
    }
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

pub fn open_directory_at(parent: impl AsFd, name: impl rustix::path::Arg) -> io::Result<File> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const SEARCH: OFlags = OFlags::PATH;
    #[cfg(target_vendor = "apple")]
    const SEARCH: OFlags = OFlags::from_bits_retain(libc::O_SEARCH as _);
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    const SEARCH: OFlags = OFlags::RDONLY;
    open_at(parent, name, DIRECTORY | SEARCH, Mode::empty())
}

pub fn open_at(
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

/// A `dev/ino` identity, as removal journals record it.
pub fn identity_of(found: &fs::Metadata) -> String {
    format!("{}/{}", found.dev(), found.ino())
}

pub fn same_identity(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    (left.dev(), left.ino()) == (right.dev(), right.ino())
}

pub fn private_dir(path: &Path) -> Result<File> {
    if !path.is_absolute() {
        return refuse(Code::InvalidSpec, "Device storage paths must be absolute.");
    }
    root_directory(path, true)?
        .ok_or_else(|| MobileError::new(Code::Storage, "Device storage cannot be created."))
}

pub fn private_child(parent: &File, name: &str) -> Result<File> {
    match fd::mkdirat(parent, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(io_error("Device storage cannot be created", error.into())),
    }
    make_private_at(parent, name.as_ref())
}

/// Makes an existing directory of this account in a checked parent private and returns it
/// checked. Its mode is only ever changed through a descriptor held on the directory, so a
/// link is never followed and the name is never resolved again. When no descriptor can be
/// had, as for a macOS directory of mode `0000`, it is refused as not private. Before
/// anything changes, a directory that group or others could write, or that an ACL opens to
/// others, is refused: it may already hold what they put there. One that others could only
/// read or enter, such as `0755` from before the store held descriptors, is tightened.
fn make_private_at(parent: &File, name: &OsStr) -> Result<File> {
    let inspected = |error| io_error("Device storage cannot be inspected", error);
    let directory = match open_repairable_at(parent, name) {
        Ok(directory) => directory,
        Err(error) if not_a_directory(&error) => return private_directory_required(),
        Err(error) if error.raw_os_error() == Some(libc::EACCES) => {
            return private_directory_required()
        }
        Err(error) => return Err(inspected(error)),
    };
    let found = directory.metadata().map_err(inspected)?;
    if !owned_by_us(found.uid())
        || found.mode() & 0o022 != 0
        || acl::allows(&directory, acl::Rights::Any)?
    {
        return private_directory_required();
    }
    if found.mode() & 0o7777 != 0o700 {
        chmod_held(&directory)
            .map_err(|error| io_error("Device storage cannot be made private", error))?;
    }
    checked_private(Ok(directory))
}

/// Opens a directory that may need its mode repaired. macOS opens for search, which a mode
/// without the owner's search bit such as `0600` refuses; such a directory is opened for
/// reading instead, which still holds exactly that directory.
fn open_repairable_at(parent: &File, name: &OsStr) -> io::Result<File> {
    match open_directory_at(parent, name) {
        Err(error)
            if cfg!(target_vendor = "apple") && error.raw_os_error() == Some(libc::EACCES) =>
        {
            open_at(parent, name, DIRECTORY | OFlags::RDONLY, Mode::empty())
        }
        opened => opened,
    }
}

/// `fchmod` on the held directory. Linux holds it with `O_PATH`, which `fchmod` refuses;
/// its `/proc/self/fd` link resolves to exactly the held directory instead. Without
/// `/proc`, the directory has to be readable by its owner to be repaired.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn chmod_held(directory: &File) -> io::Result<()> {
    let link = format!("/proc/self/fd/{}", directory.as_raw_fd());
    match fd::chmodat(fd::CWD, link.as_str(), Mode::RWXU, AtFlags::empty()) {
        Err(Errno::NOENT) => {
            let readable = open_at(directory, ".", OFlags::RDONLY | DIRECTORY, Mode::empty())?;
            Ok(fd::fchmod(&readable, Mode::RWXU)?)
        }
        changed => Ok(changed?),
    }
}

/// `fchmod` on the held directory, which macOS opened for search.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn chmod_held(directory: &File) -> io::Result<()> {
    Ok(fd::fchmod(directory, Mode::RWXU)?)
}

/// Opens a storage or journal root by walking down from `/`, never through a link, and
/// checks every directory on the way like sshd's `StrictModes`. Device tools only take a
/// path, so nobody but root and this account may be able to change what a name on the
/// way refers to. The root itself is made private through a descriptor held on it, the
/// same repair whether it was just created or found at startup. `None` when the root does
/// not exist and `create` is false; with `create`, missing directories are made `0700`.
pub fn root_directory(path: &Path, create: bool) -> Result<Option<File>> {
    let inspected = |error| io_error("Device storage cannot be inspected", error);
    let created = |error: Errno| io_error("Device storage cannot be created", error.into());
    let mut parts = path.components().peekable();
    if parts.next() != Some(Component::RootDir) || parts.peek().is_none() {
        return private_directory_required();
    }
    let mut directory = open_directory_at(fd::CWD, "/").map_err(inspected)?;
    trusted_ancestor(&directory)?;
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return private_directory_required();
        };
        if parts.peek().is_none() {
            if create {
                match fd::mkdirat(&directory, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(created(error)),
                }
            } else if inspect_at(&directory, name)?.is_none() {
                return Ok(None);
            }
            return make_private_at(&directory, name).map(Some);
        }
        let opened = match open_directory_at(&directory, name) {
            Err(error) if error.kind() == ErrorKind::NotFound && create => {
                match fd::mkdirat(&directory, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(created(error)),
                }
                open_directory_at(&directory, name)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            opened => opened,
        };
        let opened = match opened {
            Ok(opened) => opened,
            Err(error) if not_a_directory(&error) => return private_directory_required(),
            Err(error) => return Err(inspected(error)),
        };
        trusted_ancestor(&opened)?;
        directory = opened;
    }
    private_directory_required()
}

/// Owned by root or this account and writable by nobody else, also through an ACL. A
/// root-owned sticky directory such as `/tmp` is also accepted: others may add names there,
/// but they cannot rename or remove one of ours, and a name they made first is theirs and
/// is refused.
fn trusted_ancestor(directory: &File) -> Result<()> {
    let found = directory
        .metadata()
        .map_err(|error| io_error("Device storage cannot be inspected", error))?;
    let sticky = found.mode() & 0o1000 != 0;
    let trusted = match found.uid() {
        0 => found.mode() & 0o022 == 0 || sticky,
        uid => owned_by_us(uid) && found.mode() & 0o022 == 0,
    };
    if trusted && !acl::allows(directory, acl::Rights::Changes)? {
        Ok(())
    } else {
        private_directory_required()
    }
}

/// Access control lists that could let others change a directory despite its mode.
///
/// On macOS an extended ACL is checked besides the mode. Each allow entry is read with its
/// full rights mask, which the kernel also expands from generic rights, and is accepted
/// only when every bit it grants is on a short list of read-only rights: listing,
/// searching and reading attributes, extended attributes or the ACL itself. A mutating,
/// generic or unknown bit refuses the directory, whoever the entry names, and so does an
/// entry kind other than allow and deny. Deny entries only take rights away. A private
/// directory refuses an allow entry of any kind, because nobody else may enter it.
///
/// On Linux a POSIX access ACL that names users or groups also sets the mask, and the
/// mode's group bits show that mask. Every named entry is limited by it, so the group
/// write bit that the mode checks already reflects any write such an entry grants. A
/// default ACL only applies to new entries, which the store checks when it opens them.
mod acl {
    use crate::Result;
    use std::fs::File;

    #[derive(Clone, Copy, PartialEq)]
    pub enum Rights {
        /// Anything beyond reading, which could change the entries a directory holds or
        /// who may change it.
        Changes,
        /// Any right at all, for a directory that nobody else may enter.
        Any,
    }

    /// Whether an entry grants others any of `rights`.
    #[cfg(target_vendor = "apple")]
    pub fn allows(directory: &File, rights: Rights) -> Result<bool> {
        use crate::{Code, MobileError};
        use std::os::fd::AsRawFd;
        use std::os::raw::{c_int, c_void};
        const ACL_TYPE_EXTENDED: c_int = 0x100;
        extern "C" {
            fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
            fn acl_size(acl: *mut c_void) -> isize;
            fn acl_copy_ext_native(buffer: *mut c_void, acl: *mut c_void, size: isize) -> isize;
            fn acl_free(object: *mut c_void) -> c_int;
        }
        let unreadable = || {
            MobileError::new(
                Code::Storage,
                "Device storage's access control list cannot be read.",
            )
        };
        // SAFETY: the descriptor stays open for the call. The list it returns is only
        // copied out through its own functions, into a buffer of the size it reports, and
        // freed once.
        let record = unsafe {
            let acl = acl_get_fd_np(directory.as_raw_fd(), ACL_TYPE_EXTENDED);
            if acl.is_null() {
                return match std::io::Error::last_os_error().raw_os_error() {
                    Some(libc::ENOENT) => Ok(false),
                    _ => Err(unreadable()),
                };
            }
            let size = acl_size(acl);
            let mut record = vec![0u8; usize::try_from(size).unwrap_or(0)];
            let copied = match record.is_empty() {
                true => -1,
                false => acl_copy_ext_native(record.as_mut_ptr().cast(), acl, size),
            };
            acl_free(acl);
            record.truncate(usize::try_from(copied).map_err(|_| unreadable())?);
            record
        };
        grants(&record, rights).ok_or_else(unreadable)
    }

    /// Reads a native `kauth_filesec` record from `<sys/kauth.h>`: a magic number, owner
    /// and group GUIDs, then an entry count, flags and 24-byte entries of a GUID, flags and
    /// rights. `None` when the record is malformed.
    #[cfg(target_vendor = "apple")]
    fn grants(record: &[u8], rights: Rights) -> Option<bool> {
        const MAGIC: u32 = 0x012c_c16d;
        const NO_ACL: u32 = u32::MAX;
        const ENTRIES: usize = 44;
        const ENTRY: usize = 24;
        const PERMIT: u32 = 1;
        const DENY: u32 = 2;
        /// `KAUTH_VNODE_LIST_DIRECTORY`, `SEARCH`, `READ_ATTRIBUTES`, `READ_EXTATTRIBUTES`,
        /// `READ_SECURITY` and `SYNCHRONIZE`. Generic rights are not on it.
        const READ_ONLY: u32 = 1 << 1 | 1 << 3 | 1 << 7 | 1 << 9 | 1 << 11 | 1 << 20;
        let word = |at: usize| Some(u32::from_ne_bytes(record.get(at..at + 4)?.try_into().ok()?));
        if word(0)? != MAGIC {
            return None;
        }
        let count = word(36)?;
        if count == NO_ACL {
            return Some(false);
        }
        let entries = record.get(ENTRIES..)?;
        let entries = entries.get(..usize::try_from(count).ok()?.checked_mul(ENTRY)?)?;
        let mut grants = false;
        for entry in entries.as_chunks::<ENTRY>().0 {
            let flags = u32::from_ne_bytes(entry[16..20].try_into().ok()?);
            let granted = u32::from_ne_bytes(entry[20..24].try_into().ok()?);
            grants |= match flags & 0xf {
                DENY => false,
                PERMIT => rights == Rights::Any || granted & !READ_ONLY != 0,
                _ => true,
            };
        }
        Some(grants)
    }

    #[cfg(not(target_vendor = "apple"))]
    pub fn allows(_: &File, _: Rights) -> Result<bool> {
        Ok(false)
    }
}

pub fn inspect_at(parent: &File, name: impl rustix::path::Arg) -> Result<Option<fd::Stat>> {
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
    still_named(parent, name.as_ref(), held)?;
    fd::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

pub fn sync_at(directory: &File) -> io::Result<()> {
    open_at(directory, ".", OFlags::RDONLY | DIRECTORY, Mode::empty())?.sync_all()
}

pub fn entries(directory: &File) -> io::Result<Dir> {
    Ok(Dir::new(open_at(
        directory,
        ".",
        OFlags::RDONLY | DIRECTORY,
        Mode::empty(),
    )?)?)
}

/// The same `dev/ino` form as [`identity_of`], for an entry inspected without following it.
// `st_dev` and `st_ino` are `u64` on Linux but not on macOS; std casts the same way.
#[allow(clippy::unnecessary_cast)]
pub fn stat_identity(found: &fd::Stat) -> String {
    format!("{}/{}", found.st_dev as u64, found.st_ino as u64)
}

/// Fails unless `name` in `parent` is the held directory.
fn still_named(parent: &File, name: &OsStr, held: &File) -> io::Result<()> {
    let current = open_directory_at(parent, name)?.metadata()?;
    if same_identity(&current, &held.metadata()?) {
        Ok(())
    } else {
        Err(io::Error::other("the directory changed"))
    }
}

/// Renames the held directory within its held parent, after checking that the old name
/// is still that directory. The new name must be free: the rename never replaces anything
/// (`renameatx_np` with `RENAME_EXCL` on macOS, `renameat2` with `RENAME_NOREPLACE` on
/// Linux, which fails on a file system without it rather than replacing).
///
/// No call renames a directory by descriptor, so the check and the rename are two steps.
/// Whoever can write to the parent, only root and this account in a trusted root, could
/// put another directory at the old name in between, and that one would be renamed. It is
/// still never deleted: [`remove_tree_at`] compares the new name with the held directory
/// first and refuses.
pub fn rename_held_at(parent: &File, from: &str, to: &str, held: &File) -> io::Result<()> {
    still_named(parent, from.as_ref(), held)?;
    fd::renameat_with(parent, from, parent, to, fd::RenameFlags::NOREPLACE)?;
    Ok(())
}

/// Deletes the contents of the held directory through its descriptor, then its name, which
/// has to be that directory before and after. Entries are deleted only through the held
/// directory, never through a name. The last step, removing the name, cannot be bound to
/// the descriptor: if the name is swapped just before it, `rmdir` takes away only a
/// directory that is empty, and the held one stays behind empty.
pub fn remove_tree_at(parent: &File, name: &OsStr, directory: &File) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    still_named(parent, name, directory)?;
    // Listed first, because some file systems skip entries that go during a listing.
    let mut children = Vec::new();
    for entry in entries(directory)? {
        let entry = entry?;
        let child = entry.file_name().to_bytes();
        if !matches!(child, b"." | b"..") {
            children.push(OsStr::from_bytes(child).to_owned());
        }
    }
    for child in children {
        match open_directory_at(directory, &*child) {
            Ok(held) => remove_tree_at(directory, &child, &held)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) if not_a_directory(&error) => {
                match fd::unlinkat(directory, &*child, AtFlags::empty()) {
                    Ok(()) | Err(Errno::NOENT) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error),
        }
    }
    still_named(parent, name, directory)?;
    fd::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

/// A kernel lock that a crashed holder releases. Work it left half done is recovered from
/// its own intent records, so the lock never has to be cleared by hand.
#[derive(Debug)]
pub struct FileLock(File);

impl FileLock {
    pub fn now_at(directory: &File, name: &str, what: &str) -> Result<Self> {
        Self::take_at(directory, name, false)
            .map_err(|error| io_error("A device lock cannot be opened", error))?
            .ok_or_else(|| MobileError::new(Code::Busy, what))
    }

    /// `None` when another holder has the lock and `wait` is false.
    pub fn take_at(directory: &File, name: &str, wait: bool) -> io::Result<Option<Self>> {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = open_at(directory, name, flags, Mode::RUSR | Mode::WUSR)?;
        Self::acquire(file, wait)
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
    Present(Directory),
    /// This host never created storage for the assignment, or finished removing it.
    Never(Option<Directory>),
    /// It was created, and it is gone without a removal. A volume may be unmounted.
    Missing,
}

#[derive(Debug)]
pub struct Directory {
    pub file: File,
    pub path: PathBuf,
}

impl Directory {
    pub fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        read_at(&self.file, name)
    }

    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        save_at(&self.file, name.as_ref(), value)
    }

    pub fn exists(&self, name: &str) -> Result<bool> {
        exists_at(&self.file, name)
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        remove_file_at(&self.file, name)
    }

    /// The path of the held directory, for a tool that only takes a path, after checking
    /// that the path still names the held directory. Ask again at every handoff.
    pub fn checked_path(&self) -> Result<&Path> {
        recheck_private(&self.path, &self.file)?;
        Ok(&self.path)
    }

    /// A private directory inside this one, held and checked.
    pub fn child(&self, name: &str) -> Result<Directory> {
        Ok(Directory {
            file: confirm_private_child(&self.file, name)?,
            path: self.path.join(name),
        })
    }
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
        root_directory(&storage, false)?;
        root_directory(&journals, false)?;
        Ok(Self { storage, journals })
    }

    pub fn device(&self, machine_id: Uuid) -> PathBuf {
        self.storage.join(machine_id.to_string())
    }

    #[cfg(test)]
    fn journal(&self, machine_id: Uuid) -> PathBuf {
        self.journals.join(machine_id.to_string())
    }

    /// The assignment's checked journal directory, `None` when it does not exist.
    pub fn journal_directory(&self, machine_id: Uuid) -> Result<Option<File>> {
        Ok(self.journal_held(machine_id)?.map(|(_, journal)| journal))
    }

    /// The checked journals root and the assignment's checked journal directory in it.
    pub fn journal_held(&self, machine_id: Uuid) -> Result<Option<(File, File)>> {
        let Some(journals) = root_directory(&self.journals, false)? else {
            return Ok(None);
        };
        let journal = optional_private_child(&journals, &machine_id.to_string())?;
        Ok(journal.map(|journal| (journals, journal)))
    }

    /// The assignment's checked journal directory, made private when it does not exist.
    pub fn journal_created(&self, machine_id: Uuid) -> Result<File> {
        let journals = private_dir(&self.journals)?;
        private_child(&journals, &machine_id.to_string())
    }

    /// The record that an assignment is fenced for good. Its name holds the assignment's
    /// fingerprint, so a claim by another assignment only ever fences itself.
    fn fence_name(binding: &Binding) -> String {
        format!("fenced-{}.json", binding.fingerprint)
    }

    pub fn fenced(&self, binding: &Binding) -> Result<bool> {
        self.journal_directory(binding.machine_id)?
            .map_or(Ok(false), |journal| {
                exists_at(&journal, &Self::fence_name(binding))
            })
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
            let busy =
                || MobileError::new(Code::Busy, "Another operation is working on this device.");
            match FileLock::take_at(directory, ASSIGNMENT_LOCK, false) {
                Ok(lock) => lock.ok_or_else(busy),
                Err(error) if error.kind() == ErrorKind::NotFound => Err(busy()),
                Err(error) => Err(io_error("A device lock cannot be opened", error)),
            }
        })
    }

    fn lock_by(
        &self,
        machine_id: Uuid,
        take: &dyn Fn(&File) -> Result<FileLock>,
    ) -> Result<FileLock> {
        let journals = private_dir(&self.journals)?;
        let name = machine_id.to_string();
        let named = || -> Result<Option<fs::Metadata>> {
            match open_directory_at(&journals, name.as_str()).and_then(|found| found.metadata()) {
                Ok(found) => Ok(Some(found)),
                Err(error) if not_a_directory(&error) => Ok(None),
                Err(error) => Err(io_error("Removal journals cannot be inspected", error)),
            }
        };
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
                unsure = if error.code == Code::Ownership
                    && inspect_at(&journals, name.as_str())?.is_none()
                {
                    None
                } else {
                    Some(error)
                };
                continue;
            };
            let attempted = attempted
                .metadata()
                .map_err(|error| io_error("Removal journals cannot be inspected", error))?;
            if named()?.is_some_and(|named| same_identity(&named, &attempted)) {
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

    /// [`Layout::forget_held`] for a journal directory opened here.
    #[cfg(test)]
    fn forget(&self, machine_id: Uuid) -> Result<()> {
        let failed = |error| io_error("Removal journals cannot be deleted", error);
        let journals = private_dir(&self.journals)?;
        let journal =
            open_directory_at(&journals, machine_id.to_string().as_str()).map_err(failed)?;
        self.forget_held(machine_id, &journals, &journal)
    }

    /// Drops every record of one assignment: the journal directory the caller holds and
    /// checked, in the journals root it opened. The caller holds the assignment's lock. The
    /// directory leaves its name in one step, so whoever comes next starts with a new
    /// directory and a new lock that nothing here touches any more.
    pub fn forget_held(&self, machine_id: Uuid, journals: &File, journal: &File) -> Result<()> {
        let failed = |error| io_error("Removal journals cannot be deleted", error);
        let name = machine_id.to_string();
        let dropped = format!("{FORGOTTEN}{machine_id}-{}", Uuid::new_v4());
        rename_held_at(journals, &name, &dropped, journal).map_err(failed)?;
        sync_at(journals).map_err(failed)?;
        // What a crash leaves here is nobody's any more, and the next call takes it away.
        let mut leftovers = Vec::new();
        for entry in entries(journals).map_err(failed)?.flatten() {
            if let Ok(name) = entry.file_name().to_str() {
                if name.starts_with(FORGOTTEN) {
                    leftovers.push(name.to_owned());
                }
            }
        }
        for name in leftovers {
            if let Ok(held) = open_directory_at(journals, name.as_str()) {
                let _ = remove_tree_at(journals, name.as_ref(), &held);
            }
        }
        Ok(())
    }

    /// Finds storage without creating it and confirms that it is this assignment's.
    pub fn find(&self, binding: &Binding) -> Result<Stored> {
        let directory = match root_directory(&self.storage, false)? {
            Some(root) => optional_private_child(&root, &binding.machine_id.to_string())?,
            None => None,
        };
        let journal = self.journal_directory(binding.machine_id)?;
        self.classify(binding, directory, journal.as_ref())
    }

    fn classify(
        &self,
        binding: &Binding,
        file: Option<File>,
        journal: Option<&File>,
    ) -> Result<Stored> {
        match file {
            Some(file) => {
                let owned = has_owner(&file, binding)?;
                let directory = Directory {
                    file,
                    path: self.device(binding.machine_id),
                };
                Ok(if owned {
                    Stored::Present(directory)
                } else {
                    Stored::Never(Some(directory))
                })
            }
            None if journal.map_or(Ok(false), |journal| exists_at(journal, MATERIALIZED))? => {
                Ok(Stored::Missing)
            }
            None => Ok(Stored::Never(None)),
        }
    }

    /// Opens this assignment's storage, creating it only when it never existed.
    pub fn open(&self, binding: &Binding) -> Result<Directory> {
        let storage = private_dir(&self.storage)?;
        let name = binding.machine_id.to_string();
        // Checked once and used for both the look and the record below.
        let journal = self.journal_created(binding.machine_id)?;
        let file = optional_private_child(&storage, &name)?;
        let (directory, owned) = match self.classify(binding, file, Some(&journal))? {
            Stored::Present(directory) => (directory, true),
            Stored::Never(Some(directory)) => (directory, false),
            Stored::Never(None) => {
                let file = private_child(&storage, &name)?;
                let path = self.device(binding.machine_id);
                (Directory { file, path }, false)
            }
            Stored::Missing => {
                return refuse(
                    Code::StorageMissing,
                    "This device's storage is gone; the device is never created twice.",
                );
            }
        };
        if !owned {
            directory.save(
                OWNER_RECEIPT,
                &OwnerReceipt {
                    fingerprint: binding.fingerprint.clone(),
                    binding: binding.value.clone(),
                },
            )?;
        }
        if inspect_at(&journal, MATERIALIZED)?.is_none() {
            save_at(
                &journal,
                MATERIALIZED.as_ref(),
                &serde_json::json!({ "version": 1 }),
            )?;
        }
        Ok(directory)
    }

    /// Records that a finished removal left nothing, so absence is expected again.
    #[cfg(test)]
    fn clear_materialized(&self, machine_id: Uuid) -> Result<()> {
        if let Some(journal) = self.journal_directory(machine_id)? {
            remove_file_at(&journal, MATERIALIZED)?;
        }
        Ok(())
    }

    /// Records that a finished removal left nothing, so absence is expected again, in the
    /// journal directory the caller holds.
    pub fn clear_materialized_in(journal: &File) -> Result<()> {
        remove_file_at(journal, MATERIALIZED)
    }
}

pub fn optional_private_child(parent: &File, name: &str) -> Result<Option<File>> {
    match open_directory_at(parent, name) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        directory => checked_private(directory).map(Some),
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
    use std::os::unix::fs::PermissionsExt;

    thread_local! {
        /// The account this thread's store acts as, instead of the effective user.
        pub static ACCOUNT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    }

    /// Test access by path, through the same descriptor-relative calls the store uses.
    fn parent_of(path: &Path) -> (File, &str) {
        let directory = open_unlinked(path.parent().unwrap()).unwrap();
        (directory, path.file_name().unwrap().to_str().unwrap())
    }

    fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
        let (directory, name) = parent_of(path);
        read_at(&directory, name)
    }

    fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
        let (directory, name) = parent_of(path);
        save_at(&directory, name.as_ref(), value)
    }

    fn exists(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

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
        assert_eq!(mode(&path), 0o600);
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

    fn same_directory(left: &Directory, right: &Directory) -> bool {
        left.path == right.path
            && same_identity(
                &left.file.metadata().unwrap(),
                &right.file.metadata().unwrap(),
            )
    }

    #[test]
    fn storage_is_bound_to_one_assignment() {
        let root = temp();
        let layout = layout(&root);
        let id = Uuid::new_v4();
        let mine = Binding::new(id, json!({"lease": 1}));
        let other = Binding::new(id, json!({"lease": 2}));
        assert!(matches!(layout.find(&mine).unwrap(), Stored::Never(None)));
        drop(layout.lock(id).unwrap());
        let storage = layout.open(&mine).unwrap();
        assert!(same_directory(&layout.open(&mine).unwrap(), &storage));
        let Stored::Present(found) = layout.find(&mine).unwrap() else {
            panic!("the storage was not found");
        };
        assert!(same_directory(&found, &storage));
        assert_eq!(layout.open(&other).unwrap_err().code, Code::Ownership);
        let path = storage.path.clone();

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
        chmod(&path, 0o755);
        assert_eq!(layout.find(&mine).err().unwrap().code, Code::Ownership);
        chmod(&path, 0o700);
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
        chmod(&real, 0o750);
        assert_eq!(refused(&real), Code::Ownership);
        chmod(&real, 0o700);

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
    fn making_storage_private_changes_the_opened_directory_only() {
        let root = temp();
        // An own directory that others could only enter is made private, as before.
        let open = root.join("open");
        fs::create_dir(&open).unwrap();
        chmod(&open, 0o755);
        private_dir(&open).unwrap();
        assert_eq!(mode(&open), 0o700);
        let child = private_dir(&root.join("parent")).unwrap();
        fs::create_dir(root.join("parent/child")).unwrap();
        chmod(&root.join("parent/child"), 0o750);
        private_child(&child, "child").unwrap();
        assert_eq!(mode(&root.join("parent/child")), 0o700);

        // A link is refused, and what it points at keeps its mode.
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        chmod(&target, 0o755);
        std::os::unix::fs::symlink(&target, root.join("link")).unwrap();
        std::os::unix::fs::symlink(&target, root.join("parent/link")).unwrap();
        assert_eq!(
            private_dir(&root.join("link")).unwrap_err().code,
            Code::Ownership
        );
        assert_eq!(
            private_child(&child, "link").unwrap_err().code,
            Code::Ownership
        );
        assert_eq!(mode(&target), 0o755);
        fs::remove_dir_all(root).unwrap();
    }

    /// A directory that group or others could change may already hold what they put there,
    /// so it is refused before any repair and keeps its mode and contents.
    #[test]
    fn directories_others_could_change_are_refused_before_any_repair() {
        let root = temp();
        let parent = private_dir(&root.join("parent")).unwrap();
        for reachable in [0o777, 0o770, 0o707, 0o775, 0o757, 0o720, 0o702] {
            let name = format!("d{reachable:o}");
            for (path, by_parent) in [
                (root.join(&name), false),
                (root.join("parent").join(&name), true),
            ] {
                fs::create_dir(&path).unwrap();
                fs::write(path.join("planted"), "theirs").unwrap();
                chmod(&path, reachable);
                let made = match by_parent {
                    true => private_child(&parent, &name),
                    false => private_dir(&path),
                };
                let shown = format!("{reachable:o} {}", path.display());
                assert_eq!(made.unwrap_err().code, Code::Ownership, "{shown}");
                assert_eq!(mode(&path), reachable, "{shown}");
                assert!(path.join("planted").exists(), "{shown}");
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// A record that another account owns is foreign where something else may have put
    /// it, even in a directory of this account.
    #[test]
    fn records_of_another_account_are_refused() {
        let root = temp();
        let directory = private_dir(&root.join("storage")).unwrap();
        save_at(&directory, "record.json".as_ref(), &json!({"port": 5554})).unwrap();
        let read = || read_owned_at::<Value>(&directory, "record.json");
        assert_eq!(read().unwrap(), Some(json!({"port": 5554})));
        assert_eq!(
            read_owned_at::<Value>(&directory, "absent.json").unwrap(),
            None
        );
        ACCOUNT.set(Some(unsafe { libc::geteuid() } + 1));
        let foreign = read();
        ACCOUNT.set(None);
        assert_eq!(foreign.unwrap_err().code, Code::Ownership);
        fs::remove_dir_all(root).unwrap();
    }

    /// The repair needs neither read nor search access to the directory itself, as the
    /// path-based `chmod` it replaces did not.
    #[test]
    fn restrictive_modes_of_own_directories_are_repaired() {
        let root = temp();
        let parent = private_dir(&root.join("parent")).unwrap();
        for restrictive in [0o300, 0o600, 0o000, 0o100, 0o500, 0o200] {
            // macOS can hold a directory only for search or reading, so one the owner can
            // do neither with stays as it is and is refused, never changed by name.
            let held = !cfg!(target_vendor = "apple") || restrictive & 0o500 != 0;
            let name = format!("d{restrictive:o}");
            for (path, by_parent) in [
                (root.join(&name), false),
                (root.join("parent").join(&name), true),
            ] {
                fs::create_dir(&path).unwrap();
                chmod(&path, restrictive);
                let made = match by_parent {
                    true => private_child(&parent, &name),
                    false => private_dir(&path),
                };
                let shown = format!("{restrictive:o} {}", path.display());
                if held {
                    made.unwrap();
                    assert_eq!(mode(&path), 0o700, "{shown}");
                } else {
                    assert_eq!(made.unwrap_err().code, Code::Ownership, "{shown}");
                    assert_eq!(mode(&path), restrictive, "{shown}");
                    chmod(&path, 0o700);
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// Hands a directory an extended ACL entry with the `chmod` of macOS.
    #[cfg(target_vendor = "apple")]
    fn add_acl(path: &Path, entry: &str) {
        let status = std::process::Command::new("/bin/chmod")
            .args(["+a", entry])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn acl_entries_that_let_others_change_a_directory_are_refused() {
        let root = temp();
        let roots = |base: &Path| Layout::new(base.join("devices"), base.join("journals"));
        // Deny entries take rights away, like the one macOS puts on a home directory.
        let denied = root.join("denied");
        fs::create_dir(&denied).unwrap();
        add_acl(&denied, "everyone deny delete");
        assert!(roots(&denied).is_ok());
        for right in [
            "add_file",
            "add_subdirectory",
            "delete_child",
            "delete",
            "writesecurity",
            "chown",
        ] {
            let parent = root.join(format!("allowed-{right}"));
            fs::create_dir(&parent).unwrap();
            add_acl(&parent, &format!("everyone allow {right}"));
            assert_eq!(
                roots(&parent).err().unwrap().code,
                Code::Ownership,
                "{right}"
            );
        }
        // Reading an ancestor changes nothing, but nobody else may enter private storage.
        let readable = root.join("readable");
        fs::create_dir(&readable).unwrap();
        add_acl(&readable, "everyone allow list,search");
        assert!(roots(&readable).is_ok());
        let storage = private_dir(&readable.join("devices")).unwrap();
        drop(storage);
        add_acl(&readable.join("devices"), "everyone allow list");
        assert_eq!(
            confirm_private(&readable.join("devices")).unwrap_err().code,
            Code::Ownership
        );
        // The deny entry also keeps this test from deleting its own directory.
        assert!(std::process::Command::new("/bin/chmod")
            .args(["-R", "-N"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::remove_dir_all(root).unwrap();
    }

    /// Replaces a directory's extended ACL with one entry for everyone, built from its raw
    /// kernel form so that generic and unknown rights can be granted too.
    #[cfg(target_vendor = "apple")]
    fn set_raw_acl(path: &Path, flags: u32, rights: u32) {
        use std::os::raw::{c_int, c_void};
        extern "C" {
            fn acl_copy_int_native(buffer: *const c_void) -> *mut c_void;
            fn acl_set_fd_np(fd: c_int, acl: *mut c_void, kind: c_int) -> c_int;
            fn acl_free(object: *mut c_void) -> c_int;
        }
        let everyone = [
            0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef,
        ];
        let mut record = 0x012c_c16du32.to_ne_bytes().to_vec();
        record.extend([0; 32]);
        record.extend(1u32.to_ne_bytes());
        record.extend(0u32.to_ne_bytes());
        record.extend(everyone);
        record.extend([0, 0, 0, 0x0c]);
        record.extend(flags.to_ne_bytes());
        record.extend(rights.to_ne_bytes());
        let directory = File::open(path).unwrap();
        unsafe {
            let acl = acl_copy_int_native(record.as_ptr().cast());
            assert!(!acl.is_null(), "{}", io::Error::last_os_error());
            let set = acl_set_fd_np(directory.as_raw_fd(), acl, 0x100);
            acl_free(acl);
            assert_eq!(set, 0, "{}", io::Error::last_os_error());
        }
    }

    /// Allow entries are judged by their full rights mask against a list of read-only
    /// rights, so a generic right that the kernel expands into writes, or a right this
    /// store does not know, is refused like a named one.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn acl_entries_with_generic_or_unknown_rights_are_refused() {
        let root = temp();
        let roots = |base: &Path| Layout::new(base.join("devices"), base.join("journals"));
        const PERMIT: u32 = 1;
        for (flags, rights, accepted) in [
            // List, search, read attributes, extended attributes and security, synchronize.
            (PERMIT, 0x0010_0a8a, true),
            // Deny entries only take rights away, whatever they name.
            (2, 1 << 27, true),
            (PERMIT, 1 << 21, false),
            (PERMIT, 1 << 23, false),
            (PERMIT, 1 << 24, false),
            (PERMIT, 1 << 27, false),
            (PERMIT, 1 << 3 | 1 << 8, false),
        ] {
            let parent = root.join(format!("acl-{flags}-{rights:x}"));
            fs::create_dir(&parent).unwrap();
            set_raw_acl(&parent, flags, rights);
            let found = roots(&parent);
            assert_eq!(found.is_ok(), accepted, "{flags} {rights:x}");
            if !accepted {
                assert_eq!(found.err().unwrap().code, Code::Ownership);
            }
        }
        assert!(std::process::Command::new("/bin/chmod")
            .args(["-R", "-N"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::remove_dir_all(root).unwrap();
    }

    /// Sets a POSIX access ACL that names one other user, as `setfacl -m u:UID:PERM,m:MASK`
    /// would, in the kernel's `system.posix_acl_access` form.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn set_named_user_acl(path: &Path, perm: u16, mask: u16) {
        use std::os::unix::ffi::OsStrExt;
        let uid = unsafe { libc::geteuid() } + 1;
        let mut value = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [
            (0x01u16, 7u16, u32::MAX),
            (0x02, perm, uid),
            (0x04, 5, u32::MAX),
            (0x10, mask, u32::MAX),
            (0x20, 5, u32::MAX),
        ] {
            value.extend(tag.to_le_bytes());
            value.extend(perm.to_le_bytes());
            value.extend(id.to_le_bytes());
        }
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let name = c"system.posix_acl_access";
        let set = unsafe {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        assert_eq!(set, 0, "{}", io::Error::last_os_error());
    }

    /// A named entry that may write raises the mask, which the group bits show, so the
    /// mode check refuses it. One that may only read leaves the guard as it is.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn acl_entries_that_let_others_change_a_directory_are_refused() {
        let root = temp();
        let roots = |base: &Path| Layout::new(base.join("devices"), base.join("journals"));
        let writable = root.join("writable");
        fs::create_dir(&writable).unwrap();
        set_named_user_acl(&writable, 7, 7);
        assert_eq!(mode(&writable) & 0o070, 0o070);
        assert_eq!(roots(&writable).err().unwrap().code, Code::Ownership);
        let readable = root.join("readable");
        fs::create_dir(&readable).unwrap();
        set_named_user_acl(&readable, 5, 5);
        assert!(roots(&readable).is_ok());
        // Nobody else may enter private storage, which the mask in the group bits shows.
        private_dir(&readable.join("devices")).unwrap();
        set_named_user_acl(&readable.join("devices"), 5, 5);
        assert_eq!(
            confirm_private(&readable.join("devices")).unwrap_err().code,
            Code::Ownership
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_held_directory_is_never_renamed_over_another() {
        let root = temp();
        let parent = private_dir(&root.join("parent")).unwrap();
        fs::create_dir(root.join("parent/held")).unwrap();
        fs::create_dir(root.join("parent/taken")).unwrap();
        fs::write(root.join("parent/taken/theirs"), "x").unwrap();
        let held = open_directory_at(&parent, "held").unwrap();
        let error = rename_held_at(&parent, "held", "taken", &held).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert!(exists(&root.join("parent/held")));
        assert!(exists(&root.join("parent/taken/theirs")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn roots_need_ancestors_that_nobody_else_can_change() {
        let root = temp();
        let parent = root.join("parent");
        fs::create_dir(&parent).unwrap();
        let roots = |base: &Path| Layout::new(base.join("devices"), base.join("journals"));
        assert!(roots(&parent).is_ok());
        private_dir(&parent.join("devices")).unwrap();
        for unsafe_mode in [0o775, 0o757, 0o777, 0o1777] {
            chmod(&parent, unsafe_mode);
            // At startup, and when a root is used later, whether it exists or not.
            assert_eq!(roots(&parent).err().unwrap().code, Code::Ownership);
            assert_eq!(
                private_dir(&parent.join("devices")).unwrap_err().code,
                Code::Ownership
            );
            assert_eq!(
                root_directory(&parent.join("journals"), true)
                    .unwrap_err()
                    .code,
                Code::Ownership
            );
        }
        chmod(&parent, 0o755);
        assert!(roots(&parent).is_ok());

        // A link anywhere on the way is refused too.
        std::os::unix::fs::symlink(&parent, root.join("link")).unwrap();
        assert_eq!(
            roots(&root.join("link")).err().unwrap().code,
            Code::Ownership
        );
        // Root-owned directories on the way, including a sticky one such as `/tmp`, pass.
        let sticky = fs::canonicalize("/tmp").unwrap();
        assert!(roots(&sticky.join(format!("cvm-missing-{}", Uuid::new_v4()))).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    /// The issue's scenario: storage is found or opened and checked, then the real directory
    /// is moved away and a different private directory takes its name before the write.
    /// Every record still goes to the directory that was checked.
    #[test]
    fn records_go_to_the_checked_directory_when_another_takes_its_name() {
        let root = temp();
        let layout = layout(&root);
        let binding = Binding::new(Uuid::new_v4(), json!({ "lease": 1 }));
        let lock = layout.lock(binding.machine_id).unwrap();
        let opened = layout.open(&binding).unwrap();
        let Stored::Present(found) = layout.find(&binding).unwrap() else {
            panic!("the storage was not found");
        };
        let path = layout.device(binding.machine_id);
        let moved = root.join("moved");
        fs::rename(&path, &moved).unwrap();
        private_dir(&path).unwrap();
        // The impostor even carries the assignment's receipt.
        fs::copy(moved.join(OWNER_RECEIPT), path.join(OWNER_RECEIPT)).unwrap();

        for (storage, value) in [(&opened, 17), (&found, 18)] {
            storage.save("record.json", &json!(value)).unwrap();
            assert_eq!(
                read::<u32>(&moved.join("record.json")).unwrap(),
                Some(value)
            );
            assert_eq!(storage.read::<u32>("record.json").unwrap(), Some(value));
            assert!(!exists(&path.join("record.json")));
            let lock = FileLock::now_at(&storage.file, "record.lock", "busy").unwrap();
            assert!(exists(&moved.join("record.lock")));
            assert!(!exists(&path.join("record.lock")));
            drop(lock);
            // A tool that only takes a path is never handed the impostor.
            assert_eq!(storage.checked_path().unwrap_err().code, Code::Ownership);
        }

        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_tree_is_removed_only_through_the_directory_that_was_checked() {
        let root = temp();
        let parent = private_dir(&root.join("parent")).unwrap();
        let tree = root.join("parent/tree");
        fs::create_dir_all(tree.join("a/b")).unwrap();
        fs::write(tree.join("a/b/file"), "x").unwrap();
        std::os::unix::fs::symlink(&root, tree.join("a/link")).unwrap();
        let held = open_directory_at(&parent, "tree").unwrap();

        // Another directory took the name: neither is touched.
        fs::rename(&tree, root.join("parent/moved")).unwrap();
        fs::create_dir_all(tree.join("other")).unwrap();
        assert!(remove_tree_at(&parent, "tree".as_ref(), &held).is_err());
        assert!(exists(&tree.join("other")));
        assert!(exists(&root.join("parent/moved/a/b/file")));

        // Under its own name it goes, and a link inside it is removed, not followed.
        rename_held_at(&parent, "moved", "staged", &held).unwrap();
        assert!(rename_held_at(&parent, "tree", "x", &held).is_err());
        remove_tree_at(&parent, "staged".as_ref(), &held).unwrap();
        assert!(!exists(&root.join("parent/staged")));
        assert!(exists(&tree.join("other")));
        assert!(exists(&root.join("parent")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vanished_storage_is_never_created_again() {
        let root = temp();
        let layout = layout(&root);
        let mine = Binding::new(Uuid::new_v4(), json!({}));
        drop(layout.lock(mine.machine_id).unwrap());
        let storage = layout.open(&mine).unwrap();
        fs::remove_dir_all(&storage.path).unwrap();
        assert!(matches!(layout.find(&mine).unwrap(), Stored::Missing));
        assert_eq!(layout.open(&mine).unwrap_err().code, Code::StorageMissing);
        layout.clear_materialized(mine.machine_id).unwrap();
        assert!(matches!(layout.find(&mine).unwrap(), Stored::Never(None)));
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
        assert!(matches!(
            layout.find(&mine).unwrap(),
            Stored::Never(Some(_))
        ));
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
        assert!(exists(&layout.journal(id).join("assignment.lock")));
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

    fn check_handoff_record(layout: &Layout, id: Uuid, held: &FileLock) -> (File, File) {
        // Use the store's checked directories, then reopen by name after the yield.
        // A detached directory or a replacement record must not satisfy the check.
        let journal = layout.journal_directory(id).unwrap().unwrap();
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let mut mine = open_at(&journal, "mine", flags, Mode::RUSR | Mode::WUSR).unwrap();
        let marker = Uuid::new_v4();
        mine.write_all(marker.as_bytes()).unwrap();
        std::thread::yield_now();

        let (journals, current) = layout
            .journal_held(id)
            .unwrap()
            .expect("journal disappeared");
        assert!(
            held.is_at(&journals, &id.to_string()).unwrap(),
            "lock replaced"
        );
        assert!(
            same_identity(&journal.metadata().unwrap(), &current.metadata().unwrap()),
            "journal replaced"
        );
        let (identity, bytes) =
            read_identified_at(&current, "mine", marker.as_bytes().len() as u64)
                .expect("cannot read the holder's record");
        assert_eq!(
            identity,
            identity_of(&mine.metadata().unwrap()),
            "record replaced"
        );
        assert_eq!(bytes.as_slice(), marker.as_bytes());
        (journals, current)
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
                        let (journals, current) = check_handoff_record(layout, id, &held);
                        inside.store(false, SeqCst);
                        // As in Removal::forget, retire the checked directory itself.
                        layout.forget_held(id, &journals, &current).unwrap();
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
