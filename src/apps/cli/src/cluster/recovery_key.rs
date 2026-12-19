//! The installation recovery key (D124). The key pair is generated here, on
//! the operator's machine. The private key goes only to a new user-only file
//! for the operator to move offline; Canaveral receives the public key alone.

use super::{Api, Failure};
use crate::local;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use canaveral_sdk::{Body, Credentials};
use clap::Subcommand;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Must equal the domain's `RECOVERY_ROTATION_CONTEXT`; a test compares them.
const ROTATION_CONTEXT: &[u8] = b"canaveral recovery key rotation v1\0";
const PRIVATE_KEY_LINE: &str = "private-key: ";

#[path = "recovery_approval.rs"]
mod approval;

#[derive(Subcommand)]
pub(super) enum RecoveryKey {
    /// Generate the installation recovery key on this machine and register
    /// its public key. For installations set up before recovery keys.
    Create {
        /// Where to write the private key. It must not exist yet.
        #[arg(long)]
        key_file: Option<PathBuf>,
    },
    /// Replace the recovery key, signing the change with the current key.
    Rotate {
        /// The current private key file.
        #[arg(long)]
        key_file: PathBuf,
        /// Where to write the new private key. It must not exist yet.
        #[arg(long)]
        new_key_file: Option<PathBuf>,
    },
    /// Print the fingerprint of the registered recovery key.
    Show,
    /// Sign a recovery approval with the offline recovery key. Needs no
    /// connection: survivors verify the signature themselves.
    Approve {
        /// The private key file. A symlink is never followed.
        #[arg(long)]
        key_file: PathBuf,
        /// The recovery manifest to approve, as JSON.
        #[arg(long)]
        manifest: PathBuf,
        /// Minutes until survivors refuse the approval, at most 60.
        #[arg(long, default_value_t = 15)]
        expires_in_minutes: u64,
    },
    /// Check that a key file holds the registered recovery key, recomputing
    /// the public key from the private key in it.
    Verify {
        /// The private key file. A symlink is never followed.
        #[arg(long)]
        key_file: PathBuf,
        /// Compare with this fingerprint instead of asking the installation.
        #[arg(long)]
        fingerprint: Option<String>,
        /// Before reading, give the file to the user running this command
        /// with mode 0600, through the same descriptor that was checked.
        #[arg(long)]
        take_ownership: bool,
    },
}

impl RecoveryKey {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        match self {
            Self::Create { key_file } => {
                let credentials = api.session()?;
                create(api, &credentials, key_file).await
            }
            Self::Rotate {
                key_file,
                new_key_file,
            } => rotate(api, &key_file, new_key_file).await,
            Self::Show => {
                let status = api.send(api.client.get_recovery_key()).await?;
                let fingerprint = status
                    .get("fingerprint")
                    .and_then(Value::as_str)
                    .ok_or(Failure::Network)?;
                Ok(json!({ "fingerprint": fingerprint }))
            }
            Self::Approve {
                key_file,
                manifest,
                expires_in_minutes,
            } => approval::approve(&key_file, &manifest, expires_in_minutes),
            Self::Verify {
                key_file,
                fingerprint,
                take_ownership,
            } => verify(api, &key_file, fingerprint, take_ownership).await,
        }
    }
}

/// `sha256:` and the lowercase hex SHA-256 of the raw public key, as the
/// daemon reports it.
pub(super) fn fingerprint(public_key: &[u8; 32]) -> String {
    let mut out = String::from("sha256:");
    for byte in Sha256::digest(public_key) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// The bytes the current key signs to rotate to `new_key`.
pub(super) fn rotation_message(installation_id: Uuid, nonce: Uuid, new_key: &[u8; 32]) -> Vec<u8> {
    let mut message = ROTATION_CONTEXT.to_vec();
    message.extend_from_slice(installation_id.as_bytes());
    message.extend_from_slice(nonce.as_bytes());
    message.extend_from_slice(new_key);
    message
}

fn generate() -> Result<SigningKey, Failure> {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).map_err(|_| local("could not generate a recovery key"))?;
    let key = SigningKey::from_bytes(&seed);
    seed.fill(0);
    Ok(key)
}

fn default_path(installation_id: Uuid, revision: u64) -> PathBuf {
    PathBuf::from(format!(
        "canaveral-recovery-key-{installation_id}-{revision}.txt"
    ))
}

/// Writes the private key to a new file that only this user can read. An
/// existing file is never replaced, and the final path only ever holds a
/// complete, synced key: see [`publish_new_file`]. Returns the identity of
/// the file it published, so a later discard removes only that file.
fn write_key_file(
    path: &Path,
    key: &SigningKey,
    installation_id: Uuid,
) -> Result<Identity, Failure> {
    let contents = format!(
        "# Canaveral installation recovery key. Keep it offline and secret.\n\
         installation: {installation_id}\n\
         fingerprint: {}\n\
         {PRIVATE_KEY_LINE}{}\n",
        fingerprint(&key.verifying_key().to_bytes()),
        URL_SAFE_NO_PAD.encode(key.to_bytes()),
    );
    match publish_new_file(path, contents.as_bytes(), &mut Publish) {
        Ok(identity) => Ok(identity),
        Err(Unpublished::Refused(error)) => Err(local(
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                "the recovery key file already exists; choose another path"
            } else {
                "could not write the recovery key file"
            },
        )),
        Err(Unpublished::Unconfirmed(error)) => {
            eprintln!(
                "Wrote a recovery key to {} but could not confirm it is stored durably ({error}). \
                 It was not registered: delete the file and try again.",
                path.display()
            );
            Err(local(
                "could not store the recovery key file durably; it was not registered",
            ))
        }
    }
}

/// The device and inode of a file this run published. Paths alone are never
/// trusted to name it: another process may replace the entry at any time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl Identity {
    fn of(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                device: metadata.dev(),
                inode: metadata.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            Self {}
        }
    }

    /// Whether `path` itself, not following a symlink, is still this file.
    /// Off Unix there is no identity to compare, so nothing matches.
    fn names(self, path: &Path) -> bool {
        cfg!(unix)
            && path
                .symlink_metadata()
                .is_ok_and(|metadata| Identity::of(&metadata) == self)
    }
}

/// Why [`publish_new_file`] did not finish.
#[derive(Debug)]
enum Unpublished {
    /// Nothing is at the final path: it was never linked.
    Refused(std::io::Error),
    /// The file is at the final path, but removing the scratch name or
    /// syncing the directory failed. It is left in place and never rolled
    /// back, because the entry may no longer be this file by then.
    Unconfirmed(std::io::Error),
}

/// The steps of [`publish_new_file`] that tests replace to interrupt it.
trait Steps {
    fn before_link(&mut self, _scratch: &Path) -> std::io::Result<()> {
        Ok(())
    }
    fn link(&mut self, scratch: &Path, path: &Path) -> std::io::Result<()> {
        std::fs::hard_link(scratch, path)
    }
    fn after_link(&mut self, _path: &Path) -> std::io::Result<()> {
        Ok(())
    }
}

struct Publish;
impl Steps for Publish {}

/// Creates `path` holding `contents`, all or nothing. The contents go to a
/// new user-only scratch file beside `path` (exclusive creation, so neither
/// an existing file nor a symlink is followed), which is synced and then
/// hard-linked to `path`. Linking never replaces an existing file, and a
/// failed link (including a filesystem without hard links) stops before
/// anything is at `path`: there is no fallback that could replace a file.
/// The final name appears only once its contents are durable.
///
/// After the link succeeds nothing is ever removed from `path`. If removing
/// the scratch name or syncing the directory then fails, the complete,
/// unregistered file stays at `path` and the caller reports it, because by
/// then the entry may name a file another process put there. An interrupted
/// run leaves at most an unregistered scratch file, never a partial file at
/// `path`, and a retry with the same path succeeds.
fn publish_new_file(
    path: &Path,
    contents: &[u8],
    steps: &mut impl Steps,
) -> Result<Identity, Unpublished> {
    use std::io::{Error, ErrorKind};
    if path.symlink_metadata().is_ok() {
        return Err(Unpublished::Refused(ErrorKind::AlreadyExists.into()));
    }
    let name = path
        .file_name()
        .ok_or_else(|| Unpublished::Refused(Error::from(ErrorKind::InvalidInput)))?;
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let mut scratch_name = std::ffi::OsString::from(".");
    scratch_name.push(name);
    scratch_name.push(format!(".{}.partial", Uuid::new_v4().simple()));
    let scratch = directory.join(scratch_name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&scratch).map_err(Unpublished::Refused)?;
    let linked = file
        .write_all(contents)
        .and_then(|()| file.sync_all())
        .and_then(|()| file.metadata())
        .and_then(|metadata| {
            steps.before_link(&scratch)?;
            steps.link(&scratch, path)?;
            Ok(Identity::of(&metadata))
        });
    drop(file);
    let removed = std::fs::remove_file(&scratch);
    let identity = linked.map_err(Unpublished::Refused)?;
    steps
        .after_link(path)
        .and(removed)
        .and_then(|()| sync_directory(directory))
        .map_err(Unpublished::Unconfirmed)?;
    Ok(identity)
}

fn sync_directory(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

/// The private key in a key file's text. A `fingerprint:` label, when the
/// file has one, must be the fingerprint of that key.
fn parse_key(text: &str) -> Result<SigningKey, Failure> {
    let seed: [u8; 32] = text
        .lines()
        .find_map(|line| line.strip_prefix(PRIVATE_KEY_LINE))
        .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded.trim()).ok())
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| local("the recovery key file holds no private key"))?;
    let key = SigningKey::from_bytes(&seed);
    let derived = fingerprint(&key.verifying_key().to_bytes());
    if text
        .lines()
        .filter_map(|line| line.strip_prefix("fingerprint:"))
        .any(|label| label.trim() != derived)
    {
        return Err(local(
            "the recovery key file's fingerprint does not match its private key",
        ));
    }
    Ok(key)
}

fn read_key_file(path: &Path) -> Result<SigningKey, Failure> {
    let text =
        std::fs::read_to_string(path).map_err(|_| local("could not read the recovery key file"))?;
    parse_key(&text)
}

/// The most a key file may hold; ours are a few hundred bytes.
const KEY_FILE_LIMIT: u64 = 64 * 1024;

/// Opens `path` once without following a symlink or blocking on a FIFO,
/// accepts only a regular file with a single link and, with
/// `take_ownership`, gives it to the user running this command with mode
/// 0600 through that same descriptor before reading it. Nothing here acts
/// on the path again after the open, so a concurrent swap of the entry can
/// only make the check fail, never redirect it to another file.
fn open_key_file(path: &Path, take_ownership: bool) -> Result<SigningKey, Failure> {
    parse_key(&open_key_text(path, take_ownership)?)
}

/// The text of a key file, opened as [`open_key_file`] describes.
fn open_key_text(path: &Path, take_ownership: bool) -> Result<String, Failure> {
    use std::io::Read;
    let unreadable = || local("could not read the recovery key file");
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        std::fs::File::from(rustix::fs::open(path, flags, Mode::empty()).map_err(|_| unreadable())?)
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path).map_err(|_| unreadable())?;
    let metadata = file.metadata().map_err(|_| unreadable())?;
    #[cfg(unix)]
    let single = std::os::unix::fs::MetadataExt::nlink(&metadata) == 1;
    #[cfg(not(unix))]
    let single = true;
    if !metadata.is_file() || !single {
        return Err(local(
            "the recovery key file must be a regular file with a single link",
        ));
    }
    if take_ownership {
        claim(&file)?;
    }
    let mut text = String::new();
    file.take(KEY_FILE_LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(|_| unreadable())?;
    if text.len() as u64 > KEY_FILE_LIMIT {
        return Err(local("the recovery key file is too large"));
    }
    Ok(text)
}

#[cfg(unix)]
fn claim(file: &std::fs::File) -> Result<(), Failure> {
    use rustix::{
        fs::{fchmod, fchown, Mode},
        process::{getegid, geteuid},
    };
    fchown(file, Some(geteuid()), Some(getegid()))
        .and_then(|()| fchmod(file, Mode::from_raw_mode(0o600)))
        .map_err(|_| local("could not take ownership of the recovery key file"))
}

#[cfg(not(unix))]
fn claim(_file: &std::fs::File) -> Result<(), Failure> {
    Err(local("taking ownership of a key file needs Unix"))
}

/// Checks the private key in `key_file` against `expected`, or against the
/// registered key when no fingerprint is given.
async fn verify(
    api: &Api,
    key_file: &Path,
    expected: Option<String>,
    take_ownership: bool,
) -> Result<Value, Failure> {
    let key = open_key_file(key_file, take_ownership)?;
    let derived = fingerprint(&key.verifying_key().to_bytes());
    drop(key);
    let expected = match expected {
        Some(expected) => expected,
        None => api
            .send(api.client.get_recovery_key())
            .await?
            .get("fingerprint")
            .and_then(Value::as_str)
            .ok_or(Failure::Network)?
            .to_owned(),
    };
    if expected != derived {
        return Err(local(
            "the key file does not hold the registered recovery key",
        ));
    }
    Ok(json!({ "fingerprint": derived }))
}

fn instructions(path: &Path) {
    eprintln!(
        "Wrote the installation recovery private key to {}.\n\
         Move it offline now: print it or store it in a password manager, then delete the file from this machine.\n\
         Canaveral keeps only the public key. Without the private key, recovery by approval is impossible.",
        path.display()
    );
}

/// Keeps a key file the daemon may have registered, and removes one it
/// certainly refused, so a refused attempt leaves nothing behind. It
/// removes the entry only while it is still the file this run published.
fn discard_if_refused(path: &Path, published: Identity, failure: &Failure) {
    if !matches!(failure, Failure::Api(_) | Failure::CurrentVersion { .. }) {
        eprintln!(
            "The recovery key may have been registered. Keep {} until `canaveral recovery-key show` confirms its fingerprint.",
            path.display()
        );
    } else if !published.names(path) || std::fs::remove_file(path).is_err() {
        eprintln!(
            "The recovery key was not registered. Could not confirm that {} is still the key file this command wrote, so it was left in place: delete it.",
            path.display()
        );
    }
}

async fn installation_id(api: &Api, credentials: &Credentials) -> Result<Uuid, Failure> {
    let installation = api
        .send_signed_out(
            api.client
                .get_installation()
                .credentials(credentials.clone()),
        )
        .await?;
    installation
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| id.parse().ok())
        .ok_or(Failure::Network)
}

/// Generates a key pair, writes the private key and registers only the
/// public key as `credentials`, an operator's session.
pub(super) async fn create(
    api: &Api,
    credentials: &Credentials,
    key_file: Option<PathBuf>,
) -> Result<Value, Failure> {
    let installation_id = installation_id(api, credentials).await?;
    let path = key_file.unwrap_or_else(|| default_path(installation_id, 1));
    let key = generate()?;
    let published = write_key_file(&path, &key, installation_id)?;
    let public_key = key.verifying_key().to_bytes();
    drop(key);
    let body = json!({ "publicKey": URL_SAFE_NO_PAD.encode(public_key) });
    let call = api
        .client
        .register_recovery_key(Body::raw(body))
        .credentials(credentials.clone());
    if let Err(failure) = api.send_signed_out(call).await {
        discard_if_refused(&path, published, &failure);
        return Err(failure);
    }
    instructions(&path);
    Ok(json!({ "file": path, "fingerprint": fingerprint(&public_key) }))
}

async fn rotate(
    api: &Api,
    key_file: &Path,
    new_key_file: Option<PathBuf>,
) -> Result<Value, Failure> {
    let credentials = api.session()?;
    let current = read_key_file(key_file)?;
    let status = api.send(api.client.get_recovery_key()).await?;
    if status.get("fingerprint").and_then(Value::as_str)
        != Some(fingerprint(&current.verifying_key().to_bytes()).as_str())
    {
        return Err(local(
            "the key file does not hold the registered recovery key; check `canaveral recovery-key show`",
        ));
    }
    let revision = status
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or(Failure::Network)?;
    let installation_id = installation_id(api, &credentials).await?;
    let path = new_key_file.unwrap_or_else(|| default_path(installation_id, revision + 1));
    let next = generate()?;
    let published = write_key_file(&path, &next, installation_id)?;
    let public_key = next.verifying_key().to_bytes();
    drop(next);
    let nonce = Uuid::new_v4();
    let signature = current
        .sign(&rotation_message(installation_id, nonce, &public_key))
        .to_bytes();
    drop(current);
    let body = json!({
        "publicKey": URL_SAFE_NO_PAD.encode(public_key),
        "nonce": nonce,
        "signature": URL_SAFE_NO_PAD.encode(signature),
    });
    if let Err(failure) = api
        .send(api.client.rotate_recovery_key(revision, Body::raw(body)))
        .await
    {
        discard_if_refused(&path, published, &failure);
        return Err(failure);
    }
    instructions(&path);
    eprintln!(
        "Destroy every copy of the previous recovery key in {}: it no longer authorises recovery.",
        key_file.display()
    );
    Ok(json!({ "file": path, "fingerprint": fingerprint(&public_key) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_bytes_and_fingerprints_match_the_daemon() {
        let key = SigningKey::from_bytes(&[5; 32]).verifying_key().to_bytes();
        let (installation, nonce) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert_eq!(
            ROTATION_CONTEXT,
            canaveral_domain::RECOVERY_ROTATION_CONTEXT
        );
        assert_eq!(
            rotation_message(installation, nonce, &key),
            canaveral_domain::rotation_message(installation, nonce, &key)
        );
        assert_eq!(
            fingerprint(&key),
            canaveral_domain::recovery_key_fingerprint(&key)
        );
    }

    #[test]
    fn key_files_are_user_only_and_never_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.txt");
        let key = generate().unwrap();
        write_key_file(&path, &key, Uuid::from_u128(9)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(read_key_file(&path).unwrap().to_bytes(), key.to_bytes());
        let before = std::fs::read(&path).unwrap();
        assert!(write_key_file(&path, &generate().unwrap(), Uuid::from_u128(9)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);

        // A symlink at the final path is never followed or replaced.
        #[cfg(unix)]
        {
            let target = directory.path().join("target.txt");
            let link = directory.path().join("link.txt");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(write_key_file(&link, &key, Uuid::from_u128(9)).is_err());
            assert!(!target.exists());
            assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        }
        assert_eq!(entries(directory.path()).len(), 1 + usize::from(cfg!(unix)));
    }

    fn entries(directory: &Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    /// Interrupts [`publish_new_file`] at a chosen step.
    #[derive(Default)]
    struct Interrupt {
        before_link: Option<fn(&Path) -> std::io::Result<()>>,
        link: Option<fn(&Path, &Path) -> std::io::Result<()>>,
        after_link: Option<fn(&Path) -> std::io::Result<()>>,
        scratch: Option<PathBuf>,
    }

    impl Steps for Interrupt {
        fn before_link(&mut self, scratch: &Path) -> std::io::Result<()> {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(scratch).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "the scratch file must start user-only");
            }
            self.scratch = Some(scratch.to_owned());
            self.before_link.map_or(Ok(()), |step| step(scratch))
        }
        fn link(&mut self, scratch: &Path, path: &Path) -> std::io::Result<()> {
            match self.link {
                Some(step) => step(scratch, path),
                None => std::fs::hard_link(scratch, path),
            }
        }
        fn after_link(&mut self, path: &Path) -> std::io::Result<()> {
            self.after_link.map_or(Ok(()), |step| step(path))
        }
    }

    #[test]
    fn an_interrupted_write_leaves_no_key_file_and_a_retry_succeeds() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.txt");

        // Interrupted after the contents are written but before publishing.
        let mut steps = Interrupt {
            before_link: Some(|_| Err(std::io::ErrorKind::Interrupted.into())),
            ..Interrupt::default()
        };
        let interrupted = publish_new_file(&path, b"partial", &mut steps);
        assert!(matches!(interrupted, Err(Unpublished::Refused(_))));
        let scratch = steps.scratch.unwrap();
        assert_eq!(scratch.parent(), Some(directory.path()));
        assert!(!path.exists() && !scratch.exists());

        // A crash would leave the scratch file behind: it blocks nothing.
        std::fs::write(&scratch, b"stale").unwrap();
        let key = generate().unwrap();
        write_key_file(&path, &key, Uuid::from_u128(9)).unwrap();
        assert_eq!(read_key_file(&path).unwrap().to_bytes(), key.to_bytes());
        assert_eq!(std::fs::read(&scratch).unwrap(), b"stale");
        assert_eq!(entries(directory.path()).len(), 2);
    }

    #[test]
    fn a_failed_link_publishes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.txt");

        // A filesystem without hard links: no fallback writes the file.
        let mut steps = Interrupt {
            link: Some(|_, _| Err(std::io::ErrorKind::Unsupported.into())),
            ..Interrupt::default()
        };
        let failed = publish_new_file(&path, b"key", &mut steps);
        assert!(
            matches!(failed, Err(Unpublished::Refused(error)) if error.kind() == std::io::ErrorKind::Unsupported)
        );
        assert!(entries(directory.path()).is_empty());

        // A file that appears at the final path just before the link is
        // neither replaced nor removed.
        let mut steps = Interrupt {
            before_link: Some(|scratch| {
                std::fs::write(scratch.parent().unwrap().join("recovery.txt"), b"theirs")
            }),
            ..Interrupt::default()
        };
        let raced = publish_new_file(&path, b"key", &mut steps);
        assert!(
            matches!(raced, Err(Unpublished::Refused(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        assert_eq!(entries(directory.path()), ["recovery.txt"]);
    }

    #[test]
    fn a_published_file_is_never_rolled_back() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.txt");

        // Another process replaces the entry after the link, and the
        // directory sync then fails: the replacement is left alone.
        let mut steps = Interrupt {
            after_link: Some(|path| {
                std::fs::remove_file(path)?;
                std::fs::write(path, b"theirs")?;
                Err(std::io::ErrorKind::Other.into())
            }),
            ..Interrupt::default()
        };
        let unconfirmed = publish_new_file(&path, b"key", &mut steps);
        assert!(matches!(unconfirmed, Err(Unpublished::Unconfirmed(_))));
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        assert_eq!(entries(directory.path()), ["recovery.txt"]);

        // Without a replacement, the complete file stays for the caller to
        // report, since nothing was registered.
        std::fs::remove_file(&path).unwrap();
        let mut steps = Interrupt {
            after_link: Some(|_| Err(std::io::ErrorKind::Other.into())),
            ..Interrupt::default()
        };
        let unconfirmed = publish_new_file(&path, b"key", &mut steps);
        assert!(matches!(unconfirmed, Err(Unpublished::Unconfirmed(_))));
        assert_eq!(std::fs::read(&path).unwrap(), b"key");
        assert_eq!(entries(directory.path()), ["recovery.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_key_is_discarded_only_while_it_is_still_the_published_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.txt");
        let refused = Failure::Api(super::super::Refusal::unauthenticated());

        let published = write_key_file(&path, &generate().unwrap(), Uuid::from_u128(9)).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"theirs").unwrap();
        discard_if_refused(&path, published, &refused);
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");

        // A symlink to the published file is not the published entry.
        let original = directory.path().join("original.txt");
        let published =
            write_key_file(&original, &generate().unwrap(), Uuid::from_u128(9)).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&original, &path).unwrap();
        discard_if_refused(&path, published, &refused);
        assert!(path.symlink_metadata().unwrap().file_type().is_symlink());

        // A failure that may follow registration keeps even our own file.
        discard_if_refused(&original, published, &Failure::Network);
        assert!(original.exists());
        discard_if_refused(&original, published, &refused);
        assert!(!original.exists());
    }

    fn key_text(key: &SigningKey) -> String {
        format!(
            "fingerprint: {}\n{PRIVATE_KEY_LINE}{}\n",
            fingerprint(&key.verifying_key().to_bytes()),
            URL_SAFE_NO_PAD.encode(key.to_bytes())
        )
    }

    #[test]
    fn verification_recomputes_the_public_key_from_the_private_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.txt");
        let key = generate().unwrap();
        write_key_file(&path, &key, Uuid::from_u128(9)).unwrap();
        assert_eq!(
            open_key_file(&path, false).unwrap().to_bytes(),
            key.to_bytes()
        );

        let label = format!(
            "fingerprint: {}\n",
            fingerprint(&key.verifying_key().to_bytes())
        );
        let other = URL_SAFE_NO_PAD.encode(generate().unwrap().to_bytes());
        for (contents, reason) in [
            (label.clone(), "a fingerprint label alone"),
            (
                format!("{label}{PRIVATE_KEY_LINE}\n"),
                "an empty private key",
            ),
            (
                format!("{label}{PRIVATE_KEY_LINE}not base64!\n"),
                "a corrupt private key",
            ),
            (
                format!("{label}{PRIVATE_KEY_LINE}AAAA\n"),
                "a truncated private key",
            ),
            (
                format!("{label}{PRIVATE_KEY_LINE}{other}\n"),
                "a label for another key",
            ),
        ] {
            let file = directory.path().join("bad.txt");
            std::fs::write(&file, contents).unwrap();
            assert!(open_key_file(&file, false).is_err(), "accepted {reason}");
            assert!(read_key_file(&file).is_err(), "accepted {reason}");
        }
        let large = directory.path().join("large.txt");
        std::fs::write(
            &large,
            key_text(&key) + &"#".repeat(KEY_FILE_LIMIT as usize),
        )
        .unwrap();
        assert!(open_key_file(&large, false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn verification_opens_only_a_regular_file_with_one_link() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.txt");
        let key = generate().unwrap();
        std::fs::write(&path, key_text(&key)).unwrap();

        let link = directory.path().join("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_key_file(&link, true).is_err());

        let hard = directory.path().join("hard.txt");
        std::fs::hard_link(&path, &hard).unwrap();
        assert!(open_key_file(&path, true).is_err());
        std::fs::remove_file(&hard).unwrap();

        // A FIFO is refused without blocking on the open.
        let fifo = directory.path().join("fifo.txt");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());
        assert!(open_key_file(&fifo, true).is_err());

        // Taking ownership makes the checked file user-only.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            open_key_file(&path, true).unwrap().to_bytes(),
            key.to_bytes()
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    fn installation(fake: &FakeApi, id: Uuid) {
        fake.reply(
            "getInstallation",
            FakeResponse::new(
                200,
                json!({"id": id, "createdAt": 1, "version": 1, "name": "Canaveral"}),
            ),
        );
    }

    #[tokio::test]
    async fn create_sends_only_the_public_key_and_discards_a_refused_file() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let session = api.session().unwrap();
        let id = Uuid::from_u128(7);
        let path = directory.path().join("recovery.txt");

        installation(&fake, id);
        fake.reply("registerRecoveryKey", FakeResponse::new(204, Value::Null));
        let created = create(&api, &session, Some(path.clone())).await.unwrap();
        let key = read_key_file(&path).unwrap();
        let public_key = key.verifying_key().to_bytes();
        assert_eq!(created["fingerprint"], fingerprint(&public_key));
        let requests = fake.requests();
        let operations: Vec<_> = requests
            .iter()
            .map(|request| request.operation.as_str())
            .collect();
        assert_eq!(operations, ["getInstallation", "registerRecoveryKey"]);
        assert_eq!(
            requests[1].body,
            json!({"publicKey": URL_SAFE_NO_PAD.encode(public_key)})
        );
        let sent = format!("{requests:?}");
        let secret = key.to_bytes();
        for needle in [
            URL_SAFE_NO_PAD.encode(secret),
            base64::engine::general_purpose::STANDARD.encode(secret),
            secret.iter().map(|byte| format!("{byte:02x}")).collect(),
            format!("{secret:?}"),
        ] {
            assert!(!sent.contains(&needle), "a request carried the private key");
        }

        // An existing file is never replaced, and nothing is sent.
        let before = std::fs::read(&path).unwrap();
        installation(&fake, id);
        assert!(create(&api, &session, Some(path.clone())).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!fake
            .requests()
            .iter()
            .skip(2)
            .any(|request| request.operation == "registerRecoveryKey"));

        // A refused registration leaves no key file behind.
        let refused = directory.path().join("refused.txt");
        installation(&fake, id);
        fake.reply(
            "registerRecoveryKey",
            FakeResponse::problem(409, "already_exists"),
        );
        assert!(create(&api, &session, Some(refused.clone())).await.is_err());
        assert!(!refused.exists());
    }

    #[tokio::test]
    async fn show_prints_the_fingerprint_only() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let fingerprint = format!("sha256:{}", "ab".repeat(32));
        fake.reply(
            "getRecoveryKey",
            FakeResponse::new(
                200,
                json!({"fingerprint": fingerprint, "revision": 3, "registeredAt": 9}),
            ),
        );
        let shown = RecoveryKey::Show.run(&api).await.unwrap();
        assert_eq!(shown, json!({ "fingerprint": fingerprint }));
    }

    #[tokio::test]
    async fn verify_compares_the_derived_key_with_the_registered_one() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let path = directory.path().join("recovery.txt");
        let key = generate().unwrap();
        write_key_file(&path, &key, Uuid::from_u128(9)).unwrap();
        let derived = fingerprint(&key.verifying_key().to_bytes());
        let verify = |fingerprint: Option<String>| RecoveryKey::Verify {
            key_file: path.clone(),
            fingerprint,
            take_ownership: false,
        };

        let given = verify(Some(derived.clone())).run(&api).await.unwrap();
        assert_eq!(given, json!({ "fingerprint": derived }));
        let other = format!("sha256:{}", "ab".repeat(32));
        assert!(verify(Some(other.clone())).run(&api).await.is_err());
        assert!(
            fake.requests().is_empty(),
            "a given fingerprint needs no request"
        );

        for (registered, accepted) in [(&derived, true), (&other, false)] {
            fake.reply(
                "getRecoveryKey",
                FakeResponse::new(
                    200,
                    json!({"fingerprint": registered, "revision": 1, "registeredAt": 9}),
                ),
            );
            assert_eq!(verify(None).run(&api).await.is_ok(), accepted);
        }
    }
}
