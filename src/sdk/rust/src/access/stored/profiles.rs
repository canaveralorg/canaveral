//! Profiles: one sign-in per installation that a person uses.
//!
//! ```text
//! <state>/profiles/
//!   .generation          a number that every change increases
//!   <name>/profile.json  name, API origin, account
//!   <name>/ca.pem        a copy of the installation's CA certificate
//!   <name>/session.json  the profile's session
//! ```
//!
//! Every change holds an exclusive lock on the `profiles` directory, and every
//! read a shared one.

use super::{
    files::{read_private, write_private, Checked, Lock},
    SessionStore, StoreError, StoredSession,
};
use crate::ApiOrigin;
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};
use uuid::Uuid;

const DEFAULT: &str = "default";
const RECORD: &str = "profile.json";
const CA_CERTIFICATE: &str = "ca.pem";
const SESSION: &str = "session.json";
// No profile name starts with a dot.
const GENERATION: &str = ".generation";
/// A CA certificate bundle is public, but it has a limit all the same.
const MAX_CA_BYTES: u64 = 1024 * 1024;

/// The name of a profile: 1 to 64 lowercase letters, digits, `-` or `_`,
/// starting with a letter or a digit.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProfileName(String);

impl ProfileName {
    pub fn new(name: &str) -> Result<Self, StoreError> {
        let valid = (1..=64).contains(&name.len())
            && name.bytes().enumerate().all(|(index, byte)| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || (index > 0 && matches!(byte, b'-' | b'_'))
            });
        if valid {
            Ok(Self(name.to_owned()))
        } else {
            Err(StoreError::InvalidProfileName)
        }
    }

    /// The profile of a person who names none.
    pub fn default_profile() -> Self {
        Self(DEFAULT.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

impl FromStr for ProfileName {
    type Err = StoreError;

    fn from_str(name: &str) -> Result<Self, StoreError> {
        Self::new(name)
    }
}

/// One installation that a person uses, and the account they use it with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Profile {
    pub name: ProfileName,
    pub origin: ApiOrigin,
    /// The account of the latest sign-in, if the program knew it.
    pub account: Option<Uuid>,
    /// A copy of the PEM CA certificate to trust for an HTTPS origin.
    pub ca_certificate: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    name: String,
    origin: String,
    account: Option<Uuid>,
}

/// The profiles of one user. Clones are cheap and refer to the same files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileStore {
    root: PathBuf,
}

impl ProfileStore {
    /// Keep profiles in a directory of your own, for example in tests.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The profiles that first-party programs share. The first call moves a
    /// session from the single session file of earlier versions into the
    /// profile `default`.
    pub fn shared() -> Result<Self, StoreError> {
        let state = state_directory()?;
        let store = Self::new(state.join("profiles"));
        store.import_session(&state.join(SESSION))?;
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn lock(&self, exclusive: bool) -> Result<Option<Lock>, StoreError> {
        let otherwise = if exclusive {
            StoreError::UnwritableProfile
        } else {
            StoreError::UnreadableProfile
        };
        Lock::directory(&self.root, exclusive, otherwise)
    }

    fn directory(&self, name: &ProfileName) -> PathBuf {
        self.root.join(name.as_str())
    }

    /// The session of a profile. Saving one creates the profile if there is
    /// none, with the session's origin.
    pub fn session(&self, name: &ProfileName) -> SessionStore {
        SessionStore {
            path: self.directory(name).join(SESSION),
            profile: Some((self.clone(), name.clone())),
        }
    }

    /// A number that grows with every change that any program makes to these
    /// profiles or their sessions. Poll it to notice another program's
    /// sign-in or sign-out: it is one small file read.
    pub fn generation(&self) -> Result<u64, StoreError> {
        match read_private(&self.root.join(GENERATION), Checked::Directory) {
            Ok(text) => text
                .trim()
                .parse()
                .map_err(|_| StoreError::UnreadableProfile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(_) => Err(StoreError::UnreadableProfile),
        }
    }

    /// Record a change. The caller holds the exclusive lock.
    pub(super) fn bump(&self) -> Result<(), StoreError> {
        let next = self.generation()?.wrapping_add(1);
        write_private(&self.root.join(GENERATION), next.to_string().as_bytes())
            .map_err(|_| StoreError::UnwritableProfile)
    }

    /// Every profile, by name. A directory without a record yet is left out.
    pub fn list(&self) -> Result<Vec<Profile>, StoreError> {
        let _lock = self.lock(false)?;
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(StoreError::UnreadableProfile),
        };
        let mut profiles = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| StoreError::UnreadableProfile)?;
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|name| ProfileName::new(name).ok())
            else {
                continue;
            };
            if let Some(profile) = self.read(&name)? {
                profiles.push(profile);
            }
        }
        profiles.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(profiles)
    }

    pub fn get(&self, name: &ProfileName) -> Result<Option<Profile>, StoreError> {
        let _lock = self.lock(false)?;
        self.read(name)
    }

    fn read(&self, name: &ProfileName) -> Result<Option<Profile>, StoreError> {
        let directory = self.directory(name);
        let text = match read_private(&directory.join(RECORD), Checked::Directory) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StoreError::UnreadableProfile),
        };
        let record: Record =
            serde_json::from_str(&text).map_err(|_| StoreError::UnreadableProfile)?;
        let origin = record
            .origin
            .parse()
            .ok()
            .and_then(|url| ApiOrigin::new(url).ok())
            .filter(|_| record.version == 1 && record.name == name.as_str())
            .ok_or(StoreError::UnreadableProfile)?;
        let ca_certificate = match fs::File::open(directory.join(CA_CERTIFICATE)) {
            Ok(file) => {
                let mut bytes = Vec::new();
                io::Read::read_to_end(&mut io::Read::take(file, MAX_CA_BYTES), &mut bytes)
                    .map_err(|_| StoreError::UnreadableProfile)?;
                Some(bytes)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(StoreError::UnreadableProfile),
        };
        Ok(Some(Profile {
            name: name.clone(),
            origin,
            account: record.account,
            ca_certificate,
        }))
    }

    /// Create a profile or replace its record and CA certificate. Its session
    /// stays; one for another origin no longer loads.
    pub fn save(&self, profile: &Profile) -> Result<(), StoreError> {
        let _lock = self.lock(true)?;
        self.write(profile)?;
        self.bump()
    }

    fn write(&self, profile: &Profile) -> Result<(), StoreError> {
        let directory = self.directory(&profile.name);
        let failed = |_| StoreError::UnwritableProfile;
        let record = serde_json::to_vec_pretty(&Record {
            version: 1,
            name: profile.name.to_string(),
            origin: profile.origin.to_string(),
            account: profile.account,
        })
        .map_err(|_| StoreError::UnwritableProfile)?;
        match &profile.ca_certificate {
            Some(pem) => write_private(&directory.join(CA_CERTIFICATE), pem).map_err(failed)?,
            None => match fs::remove_file(directory.join(CA_CERTIFICATE)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(failed(error)),
                _ => {}
            },
        }
        write_private(&directory.join(RECORD), &record).map_err(failed)
    }

    /// Give a profile whose session is being saved a record, if it has none.
    /// The caller holds the exclusive lock.
    pub(super) fn ensure(&self, name: &ProfileName, origin: &ApiOrigin) -> Result<(), StoreError> {
        if self.read(name)?.is_none() {
            self.write(&Profile {
                name: name.clone(),
                origin: origin.clone(),
                account: None,
                ca_certificate: None,
            })?;
        }
        Ok(())
    }

    /// Delete a profile with its session. Sign the session out first: this
    /// only forgets it. Returns whether there was a profile.
    pub fn remove(&self, name: &ProfileName) -> Result<bool, StoreError> {
        let _lock = self.lock(true)?;
        let directory = self.directory(name);
        // Out of sight in one step, so that a reader never sees half of it.
        let removed = self.root.join(format!(".removed-{}", Uuid::new_v4()));
        match fs::rename(&directory, &removed) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(StoreError::UnwritableProfile),
        }
        fs::remove_dir_all(&removed).map_err(|_| StoreError::UnwritableProfile)?;
        self.bump()?;
        Ok(true)
    }

    /// Move the session from the single session file of earlier versions into
    /// the profile `default`, once: only while that profile does not exist. A
    /// file that is not a valid session stays where it is. Returns whether a
    /// session moved.
    pub fn import_session(&self, file: &Path) -> Result<bool, StoreError> {
        let name = ProfileName::default_profile();
        let directory = self.directory(&name);
        // Most calls find nothing to do, and need no lock for that.
        if !file.exists() || directory.exists() {
            return Ok(false);
        }
        let _lock = self.lock(true)?;
        if directory.exists() {
            return Ok(false);
        }
        let Ok(text) = read_private(file, Checked::Directory) else {
            return Ok(false);
        };
        let Some(origin) = StoredSession::parse(&text)
            .ok()
            .and_then(|(origin, _)| ApiOrigin::new(origin.parse().ok()?).ok())
        else {
            return Ok(false);
        };
        self.write(&Profile {
            name: name.clone(),
            origin,
            account: None,
            ca_certificate: None,
        })?;
        // The state directory and the profiles share a file system, so the
        // session moves in one step with its permissions.
        fs::rename(file, directory.join(SESSION)).map_err(|_| StoreError::UnwritableProfile)?;
        self.bump()?;
        Ok(true)
    }
}

/// Where first-party programs keep their state.
fn state_directory() -> Result<PathBuf, StoreError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(StoreError::NoHome)?;
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Canaveral Core/state")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local/state"))
            .join("canaveral-core")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate_credential, CredentialKind, Credentials};

    fn origin(text: &str) -> ApiOrigin {
        ApiOrigin::new(text.parse().unwrap()).unwrap()
    }

    fn token() -> String {
        generate_credential(CredentialKind::Session)
            .unwrap()
            .expose()
            .to_owned()
    }

    #[test]
    fn profile_names_are_safe_file_names() {
        for name in ["default", "prod", "a", "staging-2", "eu_west"] {
            assert_eq!(ProfileName::new(name).unwrap().as_str(), name);
        }
        for name in [
            "",
            "-a",
            "_a",
            "Prod",
            "a/b",
            "..",
            ".hidden",
            "a b",
            &"a".repeat(65),
        ] {
            assert_eq!(ProfileName::new(name), Err(StoreError::InvalidProfileName));
        }
    }

    #[test]
    fn profiles_keep_their_origin_account_certificate_and_session() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        assert_eq!(store.list(), Ok(Vec::new()));
        assert_eq!(store.generation(), Ok(0));

        let prod = Profile {
            name: ProfileName::new("prod").unwrap(),
            origin: origin("https://canaveral.example"),
            account: Some(Uuid::from_u128(7)),
            ca_certificate: Some(b"-----BEGIN CERTIFICATE-----\n".to_vec()),
        };
        store.save(&prod).unwrap();
        assert_eq!(store.generation(), Ok(1));
        let local = ProfileName::new("local").unwrap();
        let here = origin("http://127.0.0.1:8080");
        let session = token();
        store.session(&local).save(&here, &session).unwrap();
        assert_eq!(store.generation(), Ok(2));

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, local);
        assert_eq!(listed[0].origin, here);
        assert_eq!(listed[1], prod);
        assert_eq!(
            store.session(&local).load(&here),
            Ok(Credentials::bearer(session).unwrap())
        );
        assert_eq!(
            store.session(&prod.name).load(&prod.origin),
            Err(StoreError::NotSignedIn)
        );

        // Without its certificate the record keeps the rest.
        let plain = Profile {
            ca_certificate: None,
            ..prod.clone()
        };
        store.save(&plain).unwrap();
        assert_eq!(store.get(&prod.name), Ok(Some(plain)));

        assert_eq!(store.remove(&local), Ok(true));
        assert_eq!(store.remove(&local), Ok(false));
        assert_eq!(store.get(&local), Ok(None));
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.generation(), Ok(4));
    }

    #[test]
    fn a_sign_out_in_one_program_keeps_the_newer_session_of_another() {
        let directory = tempfile::tempdir().unwrap();
        let first = ProfileStore::new(directory.path().join("profiles"));
        let second = first.clone();
        let name = ProfileName::default_profile();
        let here = origin("http://127.0.0.1:8080");

        first.session(&name).save(&here, &token()).unwrap();
        let signed_out = first.session(&name).load(&here).unwrap();
        let seen = first.generation().unwrap();
        let newer = token();
        second.session(&name).save(&here, &newer).unwrap();
        assert!(first.generation().unwrap() > seen);

        assert_eq!(first.session(&name).forget(&signed_out), Ok(false));
        assert_eq!(
            first.session(&name).load(&here),
            Ok(Credentials::bearer(newer).unwrap())
        );
    }

    #[test]
    fn changes_wait_for_each_other() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        let here = origin("http://127.0.0.1:8080");
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let store = store.clone();
                let here = here.clone();
                std::thread::spawn(move || {
                    let name = ProfileName::new(&format!("p{index}")).unwrap();
                    for _ in 0..5 {
                        store.session(&name).save(&here, &token()).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        // Every change counted once: none read the generation while another
        // wrote it. Each first save also wrote its record.
        assert_eq!(store.generation(), Ok(40));
        assert_eq!(store.list().unwrap().len(), 8);
    }

    #[test]
    fn the_single_session_file_moves_into_the_default_profile_once() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        let legacy = state.join("session.json");
        let here = origin("http://127.0.0.1:8080");
        let session = token();
        SessionStore::new(legacy.clone())
            .save(&here, &session)
            .unwrap();

        let store = ProfileStore::new(state.join("profiles"));
        assert_eq!(store.import_session(&legacy), Ok(true));
        assert!(!legacy.exists());
        let default = ProfileName::default_profile();
        assert_eq!(store.get(&default).unwrap().unwrap().origin, here);
        assert_eq!(
            store.session(&default).load(&here),
            Ok(Credentials::bearer(session).unwrap())
        );

        // A file that an older program writes later does not replace it.
        SessionStore::new(legacy.clone())
            .save(&here, &token())
            .unwrap();
        assert_eq!(store.import_session(&legacy), Ok(false));
        assert!(legacy.exists());

        // An invalid file stays where it is.
        let other = ProfileStore::new(directory.path().join("other"));
        fs::write(directory.path().join("broken.json"), b"{}").unwrap();
        assert_eq!(
            other.import_session(&directory.path().join("broken.json")),
            Ok(false)
        );
        assert_eq!(other.list(), Ok(Vec::new()));
    }
}
