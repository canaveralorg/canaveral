//! Sign-in state and trust settings on disk (feature `stored-credentials`).
//!
//! First-party programs share this module, so a person who signs in with one
//! is signed in to the others. Each installation a person uses is a
//! [`Profile`] with a session of its own; see [`ProfileStore`]. The client
//! itself never reads a file: load what it needs here and pass it on.
//!
//! These functions block for a short file operation, and for up to five
//! seconds while another program holds the lock, so call them outside a UI
//! thread.

mod acl;
mod files;
mod profiles;

pub use profiles::{Profile, ProfileName, ProfileStore};

use crate::{ApiOrigin, CredentialKind, Credentials, Secret};
use files::{read_private, write_private, Checked, Lock};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fmt, fs, io,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    /// There is no session file.
    NotSignedIn,
    /// The session file is unreadable, not owned by this user, or others can
    /// read or change it.
    UnreadableSession,
    /// The session file does not hold a session.
    InvalidSession,
    /// The session belongs to another API origin.
    WrongOrigin,
    UnwritableSession,
    UnremovableSession,
    /// `HOME` is not set.
    NoHome,
    /// The credential file is unreadable, not owned by this user, or others
    /// can read it.
    UnreadableCredential,
    UnreadableCaCertificate,
    /// The directory that holds the file belongs to another user, or another
    /// user can change it.
    UnsafeDirectory,
    /// Another program held the lock for too long.
    Busy,
    /// A profile name is 1 to 64 lowercase letters, digits, `-` or `_`, and
    /// starts with a letter or a digit.
    InvalidProfileName,
    /// The profile record is unreadable or invalid.
    UnreadableProfile,
    UnwritableProfile,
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

impl StoredSession<'_> {
    fn parse(text: &str) -> Result<(String, Secret), StoreError> {
        let StoredSession { origin, token } =
            serde_json::from_str(text).map_err(|_| StoreError::InvalidSession)?;
        Ok((origin.into_owned(), Secret::new(token.into_owned())))
    }
}

/// The file that holds a signed-in session. A session belongs to the exact
/// API origin that issued it.
///
/// Every change holds a lock on the directory that holds the file, so two
/// programs never interleave their changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionStore {
    path: PathBuf,
    /// The profile this session belongs to, if it is one.
    profile: Option<(ProfileStore, ProfileName)>,
}

impl SessionStore {
    /// Keep the session in a file of its own, for a separate sign-in.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            profile: None,
        }
    }

    /// The sign-in that first-party programs share when a person names no
    /// profile: the session of the profile `default`.
    pub fn shared() -> Result<Self, StoreError> {
        Ok(ProfileStore::shared()?.session(&ProfileName::default_profile()))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self, exclusive: bool) -> Result<Option<Lock>, StoreError> {
        match &self.profile {
            Some((profiles, _)) => profiles.lock(exclusive),
            None if exclusive => {
                Lock::directory(parent(&self.path), true, StoreError::UnwritableSession)
            }
            None => Lock::directory(parent(&self.path), false, StoreError::UnreadableSession),
        }
    }

    /// Read the session, if it belongs to `origin`.
    pub fn load(&self, origin: &ApiOrigin) -> Result<Credentials, StoreError> {
        let _lock = self.lock(false)?;
        let text = self.read()?;
        let (issuer, token) = StoredSession::parse(&text)?;
        if issuer != origin.to_string() || CredentialKind::Session.check(token.expose()).is_err() {
            return Err(StoreError::WrongOrigin);
        }
        Credentials::bearer(token.expose().to_owned()).map_err(|_| StoreError::InvalidSession)
    }

    fn read(&self) -> Result<Zeroizing<String>, StoreError> {
        read_private(&self.path, Checked::Directory).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => StoreError::NotSignedIn,
            _ if files::unsafe_directory(&error) => StoreError::UnsafeDirectory,
            _ => StoreError::UnreadableSession,
        })
    }

    /// Keep the token that `sign_in` returned with `delivery: "bearer"`. It
    /// replaces any session in the file.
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
        let _lock = self.lock(true)?;
        if let Some((profiles, name)) = &self.profile {
            profiles.ensure(name, origin)?;
        }
        write_private(&self.path, &session).map_err(|error| {
            if files::unsafe_directory(&error) {
                StoreError::UnsafeDirectory
            } else {
                StoreError::UnwritableSession
            }
        })?;
        self.changed()
    }

    /// Forget the session after signing it out, but only if the file still
    /// holds that session. Another program may have signed in again since,
    /// and its newer session stays. Returns whether the file was removed.
    pub fn forget(&self, signed_out: &Credentials) -> Result<bool, StoreError> {
        let _lock = self.lock(true)?;
        let stored = match self.read() {
            Ok(text) => StoredSession::parse(&text).ok(),
            Err(StoreError::NotSignedIn) => return Ok(false),
            // Not a session this program can have signed out.
            Err(_) => None,
        };
        let same = stored.is_some_and(|(_, token)| signed_out.is_token(token.expose()));
        if !same {
            return Ok(false);
        }
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(StoreError::UnremovableSession),
        }
        self.changed()?;
        Ok(true)
    }

    fn changed(&self) -> Result<(), StoreError> {
        match &self.profile {
            Some((profiles, _)) => profiles.bump(),
            None => Ok(()),
        }
    }
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Read a secret from a file that only its owner can read, without the line
/// break at its end.
pub fn read_credential(path: &Path) -> Result<Secret, StoreError> {
    read_private(path, Checked::File)
        .map(|text| Secret::new(text.trim_end_matches(['\r', '\n']).to_owned()))
        .map_err(|_| StoreError::UnreadableCredential)
}

/// Read [`crate::ClientOptions::ca_certificate`].
pub fn read_ca_certificate(path: &Path) -> Result<Vec<u8>, StoreError> {
    fs::read(path).map_err(|_| StoreError::UnreadableCaCertificate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate_credential;
    use std::os::unix::fs::PermissionsExt;

    fn origin(text: &str) -> ApiOrigin {
        ApiOrigin::new(text.parse().unwrap()).unwrap()
    }

    fn session() -> String {
        let token = generate_credential(CredentialKind::Session).unwrap();
        token.expose().to_owned()
    }

    #[test]
    fn a_session_belongs_to_its_origin_and_its_owner() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state/session.json");
        let store = SessionStore::new(path.clone());
        let here = origin("http://127.0.0.1:8080");
        assert_eq!(store.load(&here), Err(StoreError::NotSignedIn));

        let token = session();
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
        fs::remove_file(&path).unwrap();
        write_private(&path, b"{}").unwrap();
        assert_eq!(store.load(&here), Err(StoreError::InvalidSession));
        write_private(&path, &vec![b'a'; 8193]).unwrap();
        assert_eq!(store.load(&here), Err(StoreError::UnreadableSession));

        // A second name for the file, which another program could change.
        store.save(&here, &session()).unwrap();
        fs::hard_link(&path, directory.path().join("link")).unwrap();
        assert_eq!(store.load(&here), Err(StoreError::UnreadableSession));
    }

    #[test]
    fn a_session_in_a_directory_that_others_can_change_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        let store = SessionStore::new(state.join("session.json"));
        let here = origin("http://127.0.0.1:8080");
        let token = session();
        store.save(&here, &token).unwrap();
        for mode in [0o770, 0o702] {
            fs::set_permissions(&state, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(store.load(&here), Err(StoreError::UnsafeDirectory));
            assert_eq!(store.save(&here, &token), Err(StoreError::UnsafeDirectory));
        }
        // Like /tmp: others can add files but not replace this one.
        fs::set_permissions(&state, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(store.load(&here).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_session_with_an_access_control_list_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        let path = state.join("session.json");
        let store = SessionStore::new(path.clone());
        let here = origin("http://127.0.0.1:8080");
        let chmod = |entry: &str, path: &Path| {
            let status = std::process::Command::new("/bin/chmod")
                .args(["+a", entry])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success());
        };
        store.save(&here, &session()).unwrap();
        chmod("everyone allow read,file_inherit", &state);
        // A new file inherits that entry, and saving removes it.
        let token = session();
        store.save(&here, &token).unwrap();
        assert_eq!(store.load(&here), Ok(Credentials::bearer(token).unwrap()));

        chmod("everyone allow read", &path);
        assert_eq!(store.load(&here), Err(StoreError::UnreadableSession));
    }

    #[test]
    fn signing_out_keeps_a_newer_session() {
        let directory = tempfile::tempdir().unwrap();
        let store = SessionStore::new(directory.path().join("session.json"));
        let here = origin("http://127.0.0.1:8080");
        let old = session();
        store.save(&here, &old).unwrap();
        let signed_out = store.load(&here).unwrap();

        // Another program signs in again before this one forgets its session.
        let newer = session();
        store.save(&here, &newer).unwrap();
        assert_eq!(store.forget(&signed_out), Ok(false));
        assert_eq!(store.load(&here), Ok(Credentials::bearer(newer).unwrap()));

        let current = store.load(&here).unwrap();
        assert_eq!(store.forget(&current), Ok(true));
        assert_eq!(store.load(&here), Err(StoreError::NotSignedIn));
        assert_eq!(store.forget(&current), Ok(false));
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
