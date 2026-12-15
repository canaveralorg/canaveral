//! Files that only their owner can read or change.
//!
//! A private file is a regular file with one name, owned by the user who runs
//! the program, with no permission for the group or others and, on macOS, no
//! extended ACL. A private directory belongs to that user or to root, and
//! nobody else can change it, unless its sticky bit stops others from
//! replacing a file they do not own, as on `/tmp`.

use super::{acl, StoreError};
use std::{
    fmt,
    fs::{DirBuilder, File, Metadata, OpenOptions, TryLockError},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const MAX_FILE_BYTES: u64 = 8192;
/// How long a change waits for another program to finish its own.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// What `read_private` checks besides the file itself.
#[derive(Clone, Copy)]
pub(super) enum Checked {
    File,
    /// Also the directory that holds the file.
    Directory,
}

#[derive(Debug)]
struct UnsafeDirectory;

impl fmt::Display for UnsafeDirectory {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("another user can change the directory")
    }
}

impl std::error::Error for UnsafeDirectory {}

/// Whether the error reports a directory that is not private.
pub(super) fn unsafe_directory(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|error| error.is::<UnsafeDirectory>())
}

fn denied(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

fn user() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn private_file(file: &File, metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_file()
        || metadata.uid() != user()
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err(denied(
            "expected a regular file with one name that only its owner can use",
        ));
    }
    if acl::extended(file)? {
        return Err(denied("the file carries an access control list"));
    }
    Ok(())
}

fn private_directory(metadata: &Metadata) -> io::Result<()> {
    let sticky = metadata.mode() & 0o1000 != 0;
    if !metadata.is_dir()
        || (metadata.uid() != user() && metadata.uid() != 0)
        || (metadata.mode() & 0o022 != 0 && !sticky)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            UnsafeDirectory,
        ));
    }
    Ok(())
}

fn parent(path: &Path) -> &Path {
    super::parent(path)
}

pub(super) fn read_private(path: &Path, checked: Checked) -> io::Result<Zeroizing<String>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    private_file(&file, &file.metadata()?)?;
    if let Checked::Directory = checked {
        private_directory(&std::fs::metadata(parent(path))?)?;
    }
    read_small(file)
}

fn read_small(file: File) -> io::Result<Zeroizing<String>> {
    // Large enough that reading never leaves a copy behind by growing it.
    let mut text = Zeroizing::new(String::with_capacity(MAX_FILE_BYTES as usize + 1));
    file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "credential file is too large",
        ));
    }
    Ok(text)
}

/// Create a directory that only its owner can use, with its parents, or
/// check the one that is there.
pub(super) fn create_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).recursive(true).create(path)?;
    private_directory(&std::fs::metadata(path)?)
}

/// Replace the file in one step, readable only by its owner.
pub(super) fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = parent(path);
    create_directory(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    // A new file inherits the entries of its directory's ACL.
    acl::clear(file.as_file())?;
    private_file(file.as_file(), &file.as_file().metadata()?)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// A lock on a directory. Changes hold it exclusively and reads share it. It
/// is released when dropped, also when the program ends.
pub(super) struct Lock(#[allow(dead_code)] File);

impl Lock {
    /// Lock `directory`. A change creates the directory; a read of one that
    /// is not there has nothing to lock. `otherwise` reports a failure that
    /// is neither of the directory's owner nor of a busy lock.
    pub fn directory(
        directory: &Path,
        exclusive: bool,
        otherwise: StoreError,
    ) -> Result<Option<Self>, StoreError> {
        let failed = |error: io::Error| {
            if unsafe_directory(&error) {
                StoreError::UnsafeDirectory
            } else {
                otherwise
            }
        };
        if exclusive {
            create_directory(directory).map_err(failed)?;
        }
        let file = match File::open(directory) {
            Ok(file) => file,
            Err(error) if !exclusive && error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(failed(error)),
        };
        private_directory(&file.metadata().map_err(failed)?).map_err(failed)?;
        let started = Instant::now();
        loop {
            let attempt = if exclusive {
                file.try_lock()
            } else {
                file.try_lock_shared()
            };
            match attempt {
                Ok(()) => return Ok(Some(Self(file))),
                Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => return Err(StoreError::Busy),
                Err(TryLockError::Error(error)) => return Err(failed(error)),
            }
        }
    }
}
