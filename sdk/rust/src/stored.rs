//! Sign-in state and trust settings on disk (feature `stored-credentials`).
//!
//! First-party programs share this module, so a person who signs in with one
//! is signed in to the others. The client itself never reads a file: load what
//! it needs here and pass it on. These functions block for a short file
//! operation, so call them outside a UI thread.

use crate::{ApiOrigin, CredentialKind, Credentials, Secret};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fmt,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const MAX_FILE_BYTES: u64 = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    /// There is no session file.
    NotSignedIn,
    /// The session file is unreadable, or others can read it.
    UnreadableSession,
    /// The session file does not hold a session.
    InvalidSession,
    /// The session belongs to another API origin.
    WrongOrigin,
    UnwritableSession,
    UnremovableSession,
    /// `HOME` is not set.
    NoHome,
    /// The credential file is unreadable, or others can read it.
    UnreadableCredential,
    UnreadableCaCertificate,
}

impl fmt::Display for StoreError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "credential store: {self:?}")
    }
}

impl std::error::Error for StoreError {}

#[derive(Serialize, Deserialize)]
struct StoredSession<'a> {
    origin: Cow<'a, str>,
    token: Cow<'a, str>,
}

/// The file that holds a signed-in session. A session belongs to the exact
/// API origin that issued it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionStore {
    path: PathBuf,
}

impl SessionStore {
    /// Keep the session in a file of its own, for a separate sign-in.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The sign-in that first-party programs share by default.
    pub fn shared() -> Result<Self, StoreError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(StoreError::NoHome)?;
        let state = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/Canaveral Core/state")
        } else {
            std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(".local/state"))
                .join("canaveral-core")
        };
        Ok(Self::new(state.join("session.json")))
    }

    pub fn load(&self, origin: &ApiOrigin) -> Result<Credentials, StoreError> {
        let text = read_private(&self.path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                StoreError::NotSignedIn
            } else {
                StoreError::UnreadableSession
            }
        })?;
        let StoredSession {
            origin: issuer,
            token,
        } = serde_json::from_str(&text).map_err(|_| StoreError::InvalidSession)?;
        let token = Secret::new(token.into_owned());
        if issuer != origin.to_string() || CredentialKind::Session.check(token.expose()).is_err() {
            return Err(StoreError::WrongOrigin);
        }
        Credentials::bearer(token.expose().to_owned()).map_err(|_| StoreError::InvalidSession)
    }

    /// Keep the token that `sign_in` returned with `delivery: "bearer"`.
    pub fn save(&self, origin: &ApiOrigin, token: &str) -> Result<(), StoreError> {
        CredentialKind::Session
            .check(token)
            .map_err(|_| StoreError::InvalidSession)?;
        let session = serde_json::to_vec(&StoredSession {
            origin: origin.to_string().into(),
            token: token.into(),
        })
        .map(Zeroizing::new)
        .map_err(|_| StoreError::UnwritableSession)?;
        write_private(&self.path, &session).map_err(|_| StoreError::UnwritableSession)
    }

    /// Forget the session, also when there is none.
    pub fn remove(&self) -> Result<(), StoreError> {
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(StoreError::UnremovableSession)
            }
            _ => Ok(()),
        }
    }
}

/// Read a secret from a file that only its owner can read, without the line
/// break at its end.
pub fn read_credential(path: &Path) -> Result<Secret, StoreError> {
    read_private(path)
        .map(|text| Secret::new(text.trim_end_matches(['\r', '\n']).to_owned()))
        .map_err(|_| StoreError::UnreadableCredential)
}

/// Read [`crate::ClientOptions::ca_certificate`].
pub fn read_ca_certificate(path: &Path) -> Result<Vec<u8>, StoreError> {
    fs::read(path).map_err(|_| StoreError::UnreadableCaCertificate)
}

fn read_private(path: &Path) -> io::Result<Zeroizing<String>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected a regular user-only file",
        ));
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

/// Replace the file in one step, readable only by its owner.
fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate_credential;

    #[test]
    fn a_session_belongs_to_its_origin_and_its_owner() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state/session.json");
        let store = SessionStore::new(path.clone());
        let origin = |text: &str| ApiOrigin::new(text.parse().unwrap()).unwrap();
        let here = origin("http://127.0.0.1:8080");
        assert_eq!(store.load(&here), Err(StoreError::NotSignedIn));
        store.remove().unwrap();

        let token = generate_credential(CredentialKind::Session).unwrap();
        let token = token.expose().to_owned();
        store.save(&here, &token).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(store.load(&here), Ok(Credentials::bearer(token).unwrap()));
        let there = origin("http://127.0.0.1:8081");
        assert_eq!(store.load(&there), Err(StoreError::WrongOrigin));
        assert_eq!(store.save(&here, "token"), Err(StoreError::InvalidSession));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(store.load(&here), Err(StoreError::UnreadableSession));
        store.remove().unwrap();
        write_private(&path, b"{}").unwrap();
        assert_eq!(store.load(&here), Err(StoreError::InvalidSession));
        write_private(&path, &vec![b'a'; 8193]).unwrap();
        assert_eq!(store.load(&here), Err(StoreError::UnreadableSession));
    }

    #[test]
    fn credential_files_are_private() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("password");
        write_private(&path, b"a secret\r\n").unwrap();
        assert_eq!(read_credential(&path).unwrap().expose(), "a secret");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(
            read_credential(&path),
            Err(StoreError::UnreadableCredential)
        );
    }
}
