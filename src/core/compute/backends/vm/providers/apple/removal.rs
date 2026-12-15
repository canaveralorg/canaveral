//! Crash-safe removal of an instance directory.
//!
//! Prepare records the directory's device, inode and an owner marker in the
//! protected owner record. Destroy writes a durable removal intent carrying
//! that identity, moves the directory to a fixed detached name and removes it
//! there. Every step works relative to an open directory descriptor and
//! checks the recorded identity, so a swapped directory or a symbolic link is
//! never followed and only the directory this driver created is removed. A
//! retry after a crash finds the same names and finishes the removal.
//!
//! Where the platform offers no directory identity, the record carries none
//! and removal falls back to paths.

use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};
use uuid::Uuid;

/// The owner marker inside an instance directory. It is written once, when
/// the directory is created, and never replaced.
pub(super) const MARKER: &str = "owner.marker";

/// The identity of an instance directory, recorded when it is created.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Directory {
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) marker: Uuid,
}

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "instance directory identity is unconfirmed",
    )
}

/// Write the owner marker into a new, private directory and return the
/// directory's identity, or None where the platform has no identity.
pub(super) fn mark(directory: &Path) -> io::Result<Option<Directory>> {
    let marker = Uuid::new_v4();
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(directory.join(MARKER))?;
    io::Write::write_all(&mut file, marker.as_hyphenated().to_string().as_bytes())?;
    file.sync_all()?;
    imp::identity(directory, marker)
}

/// Check that `name` under `root` is the recorded directory.
pub(super) fn verify(root: &Path, name: &str, expected: Option<&Directory>) -> io::Result<()> {
    match expected {
        Some(expected) => imp::verify(root, name, expected),
        None => match fs::symlink_metadata(root.join(name)) {
            Ok(info) if info.is_dir() => Ok(()),
            Ok(_) => Err(refused()),
            Err(error) => Err(error),
        },
    }
}

/// Move the recorded directory from `name` to the unused name `detached`.
pub(super) fn detach(
    root: &Path,
    name: &str,
    detached: &str,
    expected: Option<&Directory>,
) -> io::Result<()> {
    match expected {
        Some(expected) => imp::detach(root, name, detached, expected),
        None => {
            verify(root, name, None)?;
            match fs::symlink_metadata(root.join(detached)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
                Err(error) => return Err(error),
            }
            fs::rename(root.join(name), root.join(detached))
        }
    }
}

/// Remove the detached directory and everything in it. An absent directory
/// is already removed. The owner marker may be gone after an earlier
/// interrupted attempt, so only the recorded device and inode are checked.
pub(super) fn remove(root: &Path, detached: &str, expected: Option<&Directory>) -> io::Result<()> {
    let path = root.join(detached);
    match (fs::symlink_metadata(&path), expected) {
        (Err(error), _) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        (Err(error), _) => Err(error),
        (Ok(_), Some(expected)) => imp::remove(root, detached, expected),
        (Ok(info), None) if info.is_dir() => fs::remove_dir_all(path),
        (Ok(_), None) => Err(refused()),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod imp {
    use super::{refused, Directory, MARKER};
    use std::{
        ffi::{CStr, CString},
        fs::File,
        io::{self, Read},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::MetadataExt,
        },
        path::Path,
    };
    use uuid::Uuid;

    /// Deeper trees are refused rather than followed.
    const DEPTH_LIMIT: usize = 128;
    /// A directory with more entries is refused.
    const ENTRY_LIMIT: usize = 100_000;

    pub(super) fn identity(directory: &Path, marker: Uuid) -> io::Result<Option<Directory>> {
        let info = std::fs::symlink_metadata(directory)?;
        if !info.is_dir() {
            return Err(refused());
        }
        Ok(Some(Directory {
            dev: info.dev(),
            ino: info.ino(),
            marker,
        }))
    }

    fn c_name(name: &str) -> io::Result<CString> {
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            return Err(refused());
        }
        CString::new(name).map_err(|_| refused())
    }

    fn root(path: &Path) -> io::Result<File> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(path)
    }

    /// Open a child without following a final symbolic link.
    fn child(parent: &File, name: &CStr, directory: bool) -> io::Result<File> {
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if directory { libc::O_DIRECTORY } else { 0 };
        // SAFETY: the name is a valid C string and the descriptor is open.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new descriptor that nothing else owns.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    fn pinned(file: &File, dev: u64, ino: u64) -> io::Result<()> {
        let info = file.metadata()?;
        if !info.is_dir() || info.dev() != dev || info.ino() != ino || info.uid() != euid() {
            return Err(refused());
        }
        Ok(())
    }

    fn owner_marked(directory: &File, expected: Uuid) -> io::Result<()> {
        let name = c_name(MARKER)?;
        let mut marker = child(directory, &name, false)?;
        let info = marker.metadata()?;
        if !info.is_file() || info.nlink() != 1 || info.len() > 64 || info.uid() != euid() {
            return Err(refused());
        }
        let mut actual = Vec::new();
        Read::by_ref(&mut marker)
            .take(65)
            .read_to_end(&mut actual)?;
        if actual != expected.as_hyphenated().to_string().as_bytes() {
            return Err(refused());
        }
        Ok(())
    }

    fn open_verified(root: &File, name: &CStr, expected: &Directory) -> io::Result<File> {
        let directory = child(root, name, true)?;
        pinned(&directory, expected.dev, expected.ino)?;
        owner_marked(&directory, expected.marker)?;
        Ok(directory)
    }

    pub(super) fn verify(path: &Path, name: &str, expected: &Directory) -> io::Result<()> {
        open_verified(&root(path)?, &c_name(name)?, expected).map(drop)
    }

    pub(super) fn detach(
        path: &Path,
        name: &str,
        detached: &str,
        expected: &Directory,
    ) -> io::Result<()> {
        let root = root(path)?;
        let (name, detached) = (c_name(name)?, c_name(detached)?);
        open_verified(&root, &name, expected)?;
        let fd = root.as_raw_fd();
        // SAFETY: both names are valid C strings and the descriptor is open.
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renameatx_np(fd, name.as_ptr(), fd, detached.as_ptr(), libc::RENAME_EXCL)
        };
        // SAFETY: both names are valid C strings and the descriptor is open.
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::renameat2(
                fd,
                name.as_ptr(),
                fd,
                detached.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        pinned(&child(&root, &detached, true)?, expected.dev, expected.ino)?;
        root.sync_all()
    }

    pub(super) fn remove(path: &Path, detached: &str, expected: &Directory) -> io::Result<()> {
        let root = root(path)?;
        remove_tree(&root, &c_name(detached)?, expected.dev, expected.ino, 0)
    }

    struct Stream(*mut libc::DIR);

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the stream came from fdopendir and is closed once.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }

    fn names(directory: &File) -> io::Result<Vec<CString>> {
        // SAFETY: the descriptor is open; the stream takes ownership of the copy.
        let copy = unsafe { libc::dup(directory.as_raw_fd()) };
        if copy < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: copy is an open directory descriptor owned by this call.
        let stream = unsafe { libc::fdopendir(copy) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: fdopendir failed, so copy is still owned here.
            unsafe {
                libc::close(copy);
            }
            return Err(error);
        }
        let stream = Stream(stream);
        let mut result = Vec::new();
        loop {
            clear_errno();
            // SAFETY: the stream is open until it is dropped.
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error().is_some_and(|code| code != 0) {
                    return Err(error);
                }
                break;
            }
            // SAFETY: readdir returned a valid entry with a terminated name.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name.to_bytes() == b"." || name.to_bytes() == b".." {
                continue;
            }
            result.push(name.to_owned());
            if result.len() > ENTRY_LIMIT {
                return Err(refused());
            }
        }
        Ok(result)
    }

    fn clear_errno() {
        // SAFETY: the thread's errno location is always valid.
        #[cfg(target_os = "macos")]
        unsafe {
            *libc::__error() = 0;
        }
        // SAFETY: the thread's errno location is always valid.
        #[cfg(target_os = "linux")]
        unsafe {
            *libc::__errno_location() = 0;
        }
    }

    /// The entry's own status, without following a symbolic link.
    fn status(parent: &File, name: &CStr) -> io::Result<libc::stat> {
        let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the name is a valid C string and info is writable.
        let result = unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                name.as_ptr(),
                info.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fstatat succeeded and filled info.
        Ok(unsafe { info.assume_init() })
    }

    fn unlink(parent: &File, name: &CStr, flags: libc::c_int) -> io::Result<()> {
        // SAFETY: the name is a valid C string and the descriptor is open.
        if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Remove the pinned directory `name` under `parent` and its contents.
    /// Symbolic links, sockets and other entries are unlinked, never
    /// followed, and a directory on another device is refused.
    fn remove_tree(parent: &File, name: &CStr, dev: u64, ino: u64, depth: usize) -> io::Result<()> {
        if depth > DEPTH_LIMIT {
            return Err(refused());
        }
        let directory = child(parent, name, true)?;
        pinned(&directory, dev, ino)?;
        for entry in names(&directory)? {
            let info = status(&directory, &entry)?;
            if info.st_mode & libc::S_IFMT == libc::S_IFDIR {
                #[allow(clippy::unnecessary_cast)]
                let (entry_dev, entry_ino) = (info.st_dev as u64, info.st_ino as u64);
                if entry_dev != dev {
                    return Err(refused());
                }
                remove_tree(&directory, &entry, dev, entry_ino, depth + 1)?;
            } else {
                unlink(&directory, &entry, 0)?;
            }
        }
        directory.sync_all()?;
        pinned(&child(parent, name, true)?, dev, ino)?;
        unlink(parent, name, libc::AT_REMOVEDIR)?;
        parent.sync_all()
    }

    /// Run by `super::tests` on every platform; these need an identity.
    #[cfg(test)]
    pub(super) mod tests {
        use super::super::{detach, mark, remove, verify};
        use std::{fs, os::unix::fs::symlink};

        fn root() -> tempfile::TempDir {
            tempfile::tempdir().unwrap()
        }

        pub(in crate::apple::removal) fn removal_never_follows_a_link_out_of_the_directory() {
            let root = root();
            let outside = tempfile::tempdir().unwrap();
            fs::write(outside.path().join("keep"), b"source image").unwrap();
            let owned = root.path().join("instance");
            fs::create_dir(&owned).unwrap();
            let identity = mark(&owned).unwrap().unwrap();
            fs::create_dir_all(owned.join("nested/deeper")).unwrap();
            fs::write(owned.join("nested/deeper/disk.img"), b"owned disk").unwrap();
            symlink(outside.path(), owned.join("source-link")).unwrap();
            symlink(outside.path().join("keep"), owned.join("nested/file-link")).unwrap();
            detach(root.path(), "instance", ".detached", Some(&identity)).unwrap();
            remove(root.path(), ".detached", Some(&identity)).unwrap();
            assert!(!root.path().join(".detached").exists());
            assert_eq!(
                fs::read(outside.path().join("keep")).unwrap(),
                b"source image"
            );
            remove(root.path(), ".detached", Some(&identity)).unwrap();
        }

        pub(in crate::apple::removal) fn a_replaced_directory_or_marker_is_never_detached_or_removed(
        ) {
            let root = root();
            let owned = root.path().join("instance");
            fs::create_dir(&owned).unwrap();
            let identity = mark(&owned).unwrap().unwrap();
            fs::rename(&owned, root.path().join("saved")).unwrap();
            fs::create_dir(&owned).unwrap();
            fs::copy(
                root.path().join("saved").join(super::MARKER),
                owned.join(super::MARKER),
            )
            .unwrap();
            assert!(verify(root.path(), "instance", Some(&identity)).is_err());
            assert!(detach(root.path(), "instance", ".detached", Some(&identity)).is_err());
            fs::rename(&owned, root.path().join(".detached")).unwrap();
            assert!(remove(root.path(), ".detached", Some(&identity)).is_err());
            assert!(root.path().join(".detached").exists());

            let saved = root.path().join("saved");
            fs::write(saved.join(super::MARKER), b"foreign").unwrap();
            assert!(verify(root.path(), "saved", Some(&identity)).is_err());
            fs::remove_file(saved.join(super::MARKER)).unwrap();
            symlink(saved.join("elsewhere"), saved.join(super::MARKER)).unwrap();
            assert!(verify(root.path(), "saved", Some(&identity)).is_err());
            symlink(&saved, root.path().join("alias")).unwrap();
            assert!(verify(root.path(), "alias", Some(&identity)).is_err());
        }

        pub(in crate::apple::removal) fn detach_never_replaces_an_existing_name() {
            let root = root();
            let owned = root.path().join("instance");
            fs::create_dir(&owned).unwrap();
            let identity = mark(&owned).unwrap().unwrap();
            fs::create_dir(root.path().join(".detached")).unwrap();
            assert!(detach(root.path(), "instance", ".detached", Some(&identity)).is_err());
            assert!(owned.join(super::MARKER).exists());
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::{refused, Directory};
    use std::{io, path::Path};
    use uuid::Uuid;

    pub(super) fn identity(_: &Path, _: Uuid) -> io::Result<Option<Directory>> {
        Ok(None)
    }

    pub(super) fn verify(_: &Path, _: &str, _: &Directory) -> io::Result<()> {
        Err(refused())
    }

    pub(super) fn detach(_: &Path, _: &str, _: &str, _: &Directory) -> io::Result<()> {
        Err(refused())
    }

    pub(super) fn remove(_: &Path, _: &str, _: &Directory) -> io::Result<()> {
        Err(refused())
    }
}

/// The descriptor-relative checks need a directory identity; elsewhere these
/// tests have nothing to check.
#[cfg(test)]
mod tests {
    #[test]
    fn removal_never_follows_a_link_out_of_the_directory() {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        super::imp::tests::removal_never_follows_a_link_out_of_the_directory();
    }

    #[test]
    fn a_replaced_directory_or_marker_is_never_detached_or_removed() {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        super::imp::tests::a_replaced_directory_or_marker_is_never_detached_or_removed();
    }

    #[test]
    fn detach_never_replaces_an_existing_name() {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        super::imp::tests::detach_never_replaces_an_existing_name();
    }
}
