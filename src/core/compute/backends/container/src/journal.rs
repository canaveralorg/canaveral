use crate::Error;
use rustix::fs::{self, FlockOperation, Mode, OFlags, XattrFlags};
use rustix::io::Errno;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
use uuid::Uuid;

/// The envelope this release writes. Its replica entries record their
/// object prefix (CVRL-205).
const MAGIC: &[u8; 8] = b"CNVREPL5";
/// The envelope 0.10.0-rc.1 wrote, read for one release through the
/// caller's upgrade. Every checkpoint is written as [`MAGIC`], so once this
/// release stores the journal a binary that knows only `CNVREPL4` refuses
/// to open it instead of misreading entries it cannot interpret.
const PREVIOUS: &[u8; 8] = b"CNVREPL4";
pub(crate) const NAME: &str = ".replicas";
const STAGING: &str = ".replicas-next";
const ANCHOR: &str = "user.canaveral.replica-v2";
const LIMIT: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Boundary {
    FileFlushed,
    StageDirectoryFlushed,
    WatermarkFlushed,
    Renamed,
    PublicationFlushed,
    Dispatch,
}

#[derive(Deserialize, Serialize)]
struct Anchor {
    root: Uuid,
    device: u64,
    inode: u64,
    digest: [u8; 32],
    initializing: bool,
}

pub(crate) struct Journal {
    directory: File,
    lock: File,
    anchor: Option<Anchor>,
    failed: bool,
    #[cfg(test)]
    pub(crate) cut: Option<usize>,
    #[cfg(test)]
    pub(crate) trace: Vec<Boundary>,
}

fn private(file: &File, mask: u32) -> Result<bool, Error> {
    let attributes = file.metadata()?;
    Ok(attributes.uid() == rustix::process::geteuid().as_raw()
        && attributes.mode() & 0o7777 == mask
        && !extended_acl(file)?)
}

#[cfg(target_os = "linux")]
fn extended_acl(_: &File) -> Result<bool, Error> {
    // Owner-only mode masks POSIX ACL grants to other users.
    Ok(false)
}

#[cfg(target_os = "macos")]
fn extended_acl(file: &File) -> Result<bool, Error> {
    use std::ffi::{c_int, c_void};
    use std::os::fd::AsRawFd;

    const ACL_TYPE_EXTENDED: c_int = 0x100;
    extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> c_int;
    }

    // Darwin extended ACLs can grant access despite 0700 or 0600 mode.
    // The File owns the live descriptor and acl_free releases the result.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            Ok(false)
        } else {
            Err(error.into())
        }
    } else if unsafe { acl_free(acl) } == 0 {
        Ok(true)
    } else {
        Err(std::io::Error::last_os_error().into())
    }
}

#[cfg(target_os = "linux")]
fn local_directory(directory: &File) -> bool {
    fs::fstatfs(directory).is_ok_and(|stat| {
        // ext2/3/4, XFS and Btrfs.
        matches!(stat.f_type as u32, 0x0000_ef53 | 0x5846_5342 | 0x9123_683e)
    })
}

#[cfg(target_os = "macos")]
fn local_directory(directory: &File) -> bool {
    const LOCAL: u32 = 0x0000_1000;
    const IGNORE_OWNERSHIP: u32 = 0x0020_0000;
    fs::fstatfs(directory).is_ok_and(|stat| stat.f_flags & (LOCAL | IGNORE_OWNERSHIP) == LOCAL)
}

fn private_file(file: &File) -> Result<bool, Error> {
    let attributes = file.metadata()?;
    Ok(attributes.is_file() && attributes.nlink() == 1 && private(file, 0o600)?)
}

fn full_sync(file: &File) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    file.sync_all()?;
    #[cfg(target_os = "macos")]
    fs::fcntl_fullfsync(file)?;
    Ok(())
}

impl Journal {
    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut components = path.components();
        if path == Path::new("/") || components.next() != Some(Component::RootDir) {
            return Err(Error::PrivateDirectory);
        }
        let mut directory = fs::open("/", flags, Mode::empty())?;
        for component in components {
            let Component::Normal(name) = component else {
                return Err(Error::PrivateDirectory);
            };
            directory = fs::openat(directory, name, flags, Mode::empty())?;
        }
        let directory = File::from(directory);
        if !private(&directory, 0o700)? || !local_directory(&directory) {
            return Err(Error::PrivateDirectory);
        }
        let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let lock = match fs::openat(
            &directory,
            ".lock",
            flags | OFlags::CREATE | OFlags::EXCL,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(lock) => {
                fs::fchmod(&lock, Mode::RUSR | Mode::WUSR)?;
                lock
            }
            Err(Errno::EXIST) => fs::openat(&directory, ".lock", flags, Mode::empty())?,
            Err(error) => return Err(error.into()),
        };
        let lock = File::from(lock);
        if !private_file(&lock)? {
            return Err(Error::PrivateDirectory);
        }
        fs::flock(&lock, FlockOperation::NonBlockingLockExclusive)?;
        let named = File::from(fs::openat(&directory, ".lock", flags, Mode::empty())?);
        let attributes = lock.metadata()?;
        let named_attributes = named.metadata()?;
        if !private_file(&named)?
            || (attributes.dev(), attributes.ino())
                != (named_attributes.dev(), named_attributes.ino())
        {
            return Err(Error::PrivateDirectory);
        }
        let mut buffer = [0; 1024];
        let anchor: Option<Anchor> = match fs::fgetxattr(&directory, ANCHOR, &mut buffer[..]) {
            Ok(length) => {
                Some(serde_json::from_slice(&buffer[..length]).map_err(|_| Error::Journal)?)
            }
            #[cfg(target_os = "macos")]
            Err(Errno::NOATTR) => None,
            #[cfg(target_os = "linux")]
            Err(Errno::NODATA) => None,
            Err(error) => return Err(error.into()),
        };
        if anchor.as_ref().is_some_and(|anchor| {
            (anchor.device, anchor.inode) != (attributes.dev(), attributes.ino())
        }) {
            return Err(Error::Journal);
        }
        Ok(Self {
            directory,
            lock,
            anchor,
            failed: false,
            #[cfg(test)]
            cut: None,
            #[cfg(test)]
            trace: Vec::new(),
        })
    }

    pub(crate) fn root(&self) -> Result<Uuid, Error> {
        Ok(self.anchor.as_ref().ok_or(Error::Journal)?.root)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = match fs::openat(&self.directory, name, flags, Mode::empty()) {
            Ok(file) => File::from(file),
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !private_file(&file)? {
            return Err(Error::Journal);
        }
        let mut bytes = Vec::new();
        file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > LIMIT {
            return Err(Error::Journal);
        }
        Ok(Some(bytes))
    }

    /// Loads the published checkpoint, or stores and returns `initial` in a
    /// fresh root. A `CNVREPL4` payload passes through `upgrade` before it
    /// is decoded; any other envelope refuses with [`Error::Journal`]. The
    /// upgraded state is written as `CNVREPL5` at the next store.
    pub(crate) fn load<T: DeserializeOwned + Serialize>(
        &mut self,
        initial: T,
        upgrade: impl FnOnce(serde_json::Value) -> Result<serde_json::Value, Error>,
    ) -> Result<T, Error> {
        let current = self.read(NAME)?;
        let Some(anchor) = &self.anchor else {
            if current.is_some() {
                return Err(Error::Journal);
            }
            self.store(&initial)?;
            return Ok(initial);
        };
        if current.is_none() && !anchor.initializing {
            return Err(Error::Journal);
        }
        let bytes = match current {
            Some(bytes) if digest(&bytes) == anchor.digest => bytes,
            _ => {
                let staged = self.read(STAGING)?.ok_or(Error::Journal)?;
                if digest(&staged) != anchor.digest {
                    return Err(Error::Journal);
                }
                self.rename()?;
                staged
            }
        };
        self.sync_directory(Boundary::PublicationFlushed)?;
        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| anchor.initializing)
        {
            self.anchor.as_mut().ok_or(Error::Journal)?.initializing = false;
            self.pin()?;
        }
        let (magic, framed) = bytes.split_at_checked(MAGIC.len()).ok_or(Error::Journal)?;
        let (checksum, payload) = framed.split_at_checked(32).ok_or(Error::Journal)?;
        if checksum != digest(payload) {
            return Err(Error::Journal);
        }
        if magic == MAGIC {
            serde_json::from_slice(payload).map_err(|_| Error::Journal)
        } else if magic == PREVIOUS {
            let previous = serde_json::from_slice(payload).map_err(|_| Error::Journal)?;
            serde_json::from_value(upgrade(previous)?).map_err(|_| Error::Journal)
        } else {
            Err(Error::Journal)
        }
    }

    pub(crate) fn healthy(&self) -> Result<(), Error> {
        if self.failed {
            Err(Error::Journal)
        } else {
            Ok(())
        }
    }

    pub(crate) fn store(&mut self, data: &impl Serialize) -> Result<(), Error> {
        self.healthy()?;
        let result = self.publish(data);
        self.failed = result.is_err();
        result
    }

    fn publish(&mut self, data: &impl Serialize) -> Result<(), Error> {
        let payload = serde_json::to_vec(data).map_err(|_| Error::Journal)?;
        if payload.len() + MAGIC.len() + 32 > LIMIT || !private(&self.directory, 0o700)? {
            return Err(Error::Journal);
        }
        let flags = OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let mut staged = match fs::openat(
            &self.directory,
            STAGING,
            flags | OFlags::CREATE | OFlags::EXCL,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(file) => {
                fs::fchmod(&file, Mode::RUSR | Mode::WUSR)?;
                File::from(file)
            }
            Err(Errno::EXIST) => {
                File::from(fs::openat(&self.directory, STAGING, flags, Mode::empty())?)
            }
            Err(error) => return Err(error.into()),
        };
        if !private_file(&staged)? {
            return Err(Error::Journal);
        }
        let bytes = frame(MAGIC, payload);
        staged.set_len(0)?;
        staged.write_all(&bytes)?;
        self.sync_file(&staged)?;
        self.sync_directory(Boundary::StageDirectoryFlushed)?;
        let attributes = self.lock.metadata()?;
        let initializing = self.anchor.is_none();
        let root = self
            .anchor
            .as_ref()
            .map_or_else(Uuid::new_v4, |anchor| anchor.root);
        self.anchor = Some(Anchor {
            root,
            device: attributes.dev(),
            inode: attributes.ino(),
            digest: digest(&bytes),
            initializing,
        });
        self.pin()?;
        self.rename()?;
        self.sync_directory(Boundary::PublicationFlushed)?;
        if initializing {
            self.anchor.as_mut().ok_or(Error::Journal)?.initializing = false;
            self.pin()?;
        }
        Ok(())
    }

    fn pin(&mut self) -> Result<(), Error> {
        let anchor = serde_json::to_vec(self.anchor.as_ref().ok_or(Error::Journal)?)
            .map_err(|_| Error::Journal)?;
        fs::fsetxattr(&self.directory, ANCHOR, &anchor, XattrFlags::empty())?;
        self.sync_directory(Boundary::WatermarkFlushed)
    }

    fn rename(&mut self) -> Result<(), Error> {
        fs::renameat(&self.directory, STAGING, &self.directory, NAME)?;
        self.boundary(Boundary::Renamed)
    }

    fn sync_file(&mut self, file: &File) -> Result<(), Error> {
        full_sync(file)?;
        self.boundary(Boundary::FileFlushed)
    }

    fn sync_directory(&mut self, boundary: Boundary) -> Result<(), Error> {
        self.directory.sync_all()?;
        self.boundary(boundary)
    }

    pub(crate) fn boundary(&mut self, boundary: Boundary) -> Result<(), Error> {
        #[cfg(test)]
        {
            self.trace.push(boundary);
            if let Some(next) = self.cut.as_mut() {
                if *next == 0 {
                    self.cut = None;
                    self.failed = true;
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                }
                *next -= 1;
            }
        }
        let _ = boundary;
        Ok(())
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        let _ = fs::flock(&self.lock, FlockOperation::Unlock);
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The envelope: magic, the SHA-256 of the payload, then the payload.
fn frame(magic: &[u8; 8], payload: Vec<u8>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(magic.len() + 32 + payload.len());
    bytes.extend(magic);
    bytes.extend(digest(&payload));
    bytes.extend(payload);
    bytes
}

#[cfg(test)]
impl Journal {
    /// Writes `data` in the `CNVREPL4` envelope 0.10.0-rc.1 wrote, as the
    /// state an upgrade finds. Only tests write the previous envelope.
    pub(crate) fn store_previous(&mut self, data: &impl Serialize) -> Result<(), Error> {
        let payload = serde_json::to_vec(data).map_err(|_| Error::Journal)?;
        let image = frame(PREVIOUS, payload);
        self.anchor.as_mut().ok_or(Error::Journal)?.digest = digest(&image);
        self.pin()?;
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC;
        let file = fs::openat(&self.directory, NAME, flags, Mode::RUSR | Mode::WUSR)?;
        File::from(file).write_all(&image)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The journal frames any payload; this stands in for the runtime state.
    #[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
    struct Sample {
        organisation: Uuid,
        replicas: Vec<String>,
        floor: Option<u64>,
        sequence: u64,
    }

    /// Pins the bytes 0.10.0-rc.1 wrote to the replica journal file
    /// `.replicas`: magic `CNVREPL4`, the SHA-256 of the payload, then the
    /// JSON payload; and the JSON shape of the directory anchor that vouches
    /// for it. The constants are frozen. This release still opens the image
    /// through the caller's upgrade and writes its next checkpoint as
    /// `CNVREPL5`, which a `CNVREPL4` reader refuses.
    #[test]
    fn cnvrepl4_golden() {
        // golden:begin container-cnvrepl4
        const HEADER: &str = concat!(
            // CNVREPL4
            "434e565245504c34",
            // SHA-256 of the payload
            "68ffd763fbcbcfe9faf3dcdc3a59237e9f2e513b4675861a19f84587f669e425",
        );
        const PAYLOAD: &str = r#"{"organisation":"00000000-0000-0000-0000-000000000011","replicas":["web","sidecar"],"floor":4,"sequence":9}"#;
        const ANCHOR_JSON: &str = r#"{"root":"00000000-0000-0000-0000-000000000021","device":7,"inode":8,"digest":[161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161,161],"initializing":false}"#;
        // golden:end container-cnvrepl4
        let dir = private_root();
        let path = dir.path().canonicalize().unwrap();
        let file = path.join(NAME);
        let golden = image(HEADER, PAYLOAD);
        assert_eq!(&golden[..8], PREVIOUS);
        assert_eq!(frame(PREVIOUS, PAYLOAD.as_bytes().to_vec()), golden);
        pins_anchor_shape(ANCHOR_JSON);

        // The previous envelope reaches the decoder only through the upgrade.
        let mut upgraded = Vec::new();
        let loaded = vouch_and_load(&path, &golden, |previous| {
            upgraded.push(previous.clone());
            Ok(previous)
        })
        .unwrap();
        assert_eq!(loaded, sample());
        assert_eq!(
            upgraded,
            [serde_json::from_str::<serde_json::Value>(PAYLOAD).unwrap()]
        );
        // A refused upgrade refuses the open.
        assert!(matches!(
            vouch_and_load(&path, &golden, |_| Err(Error::Journal)),
            Err(Error::Journal)
        ));
        let mut tampered = golden.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(matches!(
            vouch_and_load(&path, &tampered, |_| panic!("upgraded a corrupt payload")),
            Err(Error::Journal)
        ));

        // The next checkpoint is written in the current envelope, which the
        // previous release refuses: its reader strips `CNVREPL4` only.
        assert_eq!(vouch_and_load(&path, &golden, Ok).unwrap(), sample());
        let mut journal = Journal::open(&path).unwrap();
        let state: Sample = journal.load(initial(), Ok).unwrap();
        journal.store(&state).unwrap();
        drop(journal);
        let written = std::fs::read(&file).unwrap();
        assert_eq!(&written[..8], MAGIC);
        assert!(written.strip_prefix(PREVIOUS.as_slice()).is_none());
        assert_eq!(
            Journal::open(&path)
                .unwrap()
                .load(initial(), |_| panic!("upgraded the current envelope"))
                .unwrap(),
            sample()
        );
    }

    /// Pins the bytes of the replica journal file `.replicas`: magic
    /// `CNVREPL5`, the SHA-256 of the payload, then the JSON payload. The
    /// anchor keeps the shape `container-cnvrepl4` pins. Changing them needs
    /// a new magic and a migration, never an edit of this constant alone.
    #[test]
    fn cnvrepl5_golden() {
        // golden:begin container-cnvrepl5
        const HEADER: &str = concat!(
            // CNVREPL5
            "434e565245504c35",
            // SHA-256 of the payload
            "68ffd763fbcbcfe9faf3dcdc3a59237e9f2e513b4675861a19f84587f669e425",
        );
        const PAYLOAD: &str = r#"{"organisation":"00000000-0000-0000-0000-000000000011","replicas":["web","sidecar"],"floor":4,"sequence":9}"#;
        // golden:end container-cnvrepl5
        let dir = private_root();
        let path = dir.path().canonicalize().unwrap();
        let file = path.join(NAME);

        let mut journal = Journal::open(&path).unwrap();
        let fresh = journal.load(initial(), |_| panic!("upgraded a fresh journal"));
        assert_eq!(fresh.unwrap(), initial());
        journal.store(&sample()).unwrap();
        drop(journal);
        let encoded = std::fs::read(&file).unwrap();
        let golden = image(HEADER, PAYLOAD);
        assert_eq!(encoded, golden);
        let loaded = vouch_and_load(&path, &golden, |_| panic!("upgraded the current envelope"));
        assert_eq!(loaded.unwrap(), sample());

        // Neither an older nor a newer envelope opens, nor a truncated one.
        for magic in [b"CNVREPL3", b"CNVREPL6", b"CNVREPL0"] {
            let mut other = golden.clone();
            other[..8].copy_from_slice(magic);
            assert!(
                matches!(vouch_and_load(&path, &other, Ok), Err(Error::Journal)),
                "{} opened",
                String::from_utf8_lossy(magic)
            );
        }
        for length in [0, 7, 8, 39, 40, golden.len() - 1] {
            assert!(
                matches!(
                    vouch_and_load(&path, &golden[..length], Ok),
                    Err(Error::Journal)
                ),
                "a journal truncated to {length} bytes loaded"
            );
        }
    }

    fn sample() -> Sample {
        Sample {
            organisation: Uuid::from_u128(0x11),
            replicas: vec!["web".into(), "sidecar".into()],
            floor: Some(4),
            sequence: 9,
        }
    }

    fn initial() -> Sample {
        Sample {
            organisation: Uuid::from_u128(0x11),
            replicas: Vec::new(),
            floor: None,
            sequence: 0,
        }
    }

    /// An initialized private root.
    fn private_root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut journal = Journal::open(&path).unwrap();
        journal.load(initial(), Ok).unwrap();
        dir
    }

    fn image(header: &str, payload: &str) -> Vec<u8> {
        let header: Vec<u8> = (0..header.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&header[at..at + 2], 16).unwrap())
            .collect();
        [header, payload.as_bytes().to_vec()].concat()
    }

    /// The anchor is pinned with fixed identities; a live one names the
    /// real lock file and a random root.
    fn pins_anchor_shape(json: &str) {
        let anchor = Anchor {
            root: Uuid::from_u128(0x21),
            device: 7,
            inode: 8,
            digest: [0xa1; 32],
            initializing: false,
        };
        assert_eq!(serde_json::to_string(&anchor).unwrap(), json);
        let decoded: Anchor = serde_json::from_str(json).unwrap();
        assert_eq!(
            (decoded.root, decoded.device, decoded.inode, decoded.digest),
            (anchor.root, anchor.device, anchor.inode, anchor.digest)
        );
        assert!(!decoded.initializing);
    }

    /// Writes an image and makes the anchor vouch for it, so that only the
    /// envelope check stands between the image and a load.
    fn vouch_and_load(
        path: &Path,
        image: &[u8],
        upgrade: impl FnOnce(serde_json::Value) -> Result<serde_json::Value, Error>,
    ) -> Result<Sample, Error> {
        let mut journal = Journal::open(path).unwrap();
        journal.anchor.as_mut().unwrap().digest = digest(image);
        journal.pin().unwrap();
        drop(journal);
        std::fs::write(path.join(NAME), image).unwrap();
        Journal::open(path).unwrap().load(initial(), upgrade)
    }
}
