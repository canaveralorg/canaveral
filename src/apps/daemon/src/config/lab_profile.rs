//! The measured-lab loss timing profile that a managed lab control unit reads
//! at startup.
//!
//! The installer opts a lab control unit in with `lab_loss_timing_profile`.
//! The lab writes the profile to a fixed root-owned path under `/run`, which
//! a reboot clears, and restarts the unit. The file names the installation it
//! was measured for, so a file left over from an earlier installation on the
//! same boot is ignored rather than committed to a new one.

use crate::{local, local_cli::Failure};
use canaveral_domain::{LossTimingProfile, LossTimingProvenance};
use canaveral_store::replication::MAX_COMMAND_BYTES;
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use uuid::Uuid;

/// The root-owned guest directory and file the lab writes.
pub(crate) const DIRECTORY: &str = "/run/canaveral-lab";
pub(crate) const FILE: &str = "loss-timing.json";
/// The marker the lab image carries. The Raft cut hook requires it as well.
pub(crate) const GUEST_MARKER: &str = "/etc/canaveral-lab-guest";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    installation_id: Uuid,
    profile: LossTimingProfile,
}

/// Where to look and whom to trust. Production uses the fixed paths and root.
pub(crate) struct Source<'a> {
    pub marker: &'a Path,
    pub directory: &'a Path,
    pub owner: u32,
}

impl Source<'static> {
    pub(crate) fn guest() -> Self {
        Self {
            marker: Path::new(GUEST_MARKER),
            directory: Path::new(DIRECTORY),
            owner: 0,
        }
    }
}

/// The trusted owner's file, not a link, that no one else can write.
fn trusted(metadata: &fs::Metadata, owner: u32) -> bool {
    metadata.uid() == owner && metadata.mode() & 0o022 == 0
}

/// Read the profile for this installation. An absent directory or file means
/// no profile. A file for another installation is stale and is ignored.
pub(crate) fn read(
    source: &Source<'_>,
    installation: Uuid,
) -> Result<Option<LossTimingProfile>, Failure> {
    if !fs::symlink_metadata(source.marker).is_ok_and(|marker| marker.file_type().is_file()) {
        return Err(local("lab_loss_timing_profile_requires_lab_guest"));
    }
    let untrusted = || local("lab_loss_timing_profile_untrusted");
    match fs::symlink_metadata(source.directory) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(local("lab_loss_timing_profile_unreadable")),
        Ok(directory) if !directory.file_type().is_dir() || !trusted(&directory, source.owner) => {
            return Err(untrusted());
        }
        Ok(_) => {}
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source.directory.join(FILE))
    {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        // O_NOFOLLOW refuses a link with ELOOP.
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Err(untrusted()),
        Err(_) => return Err(local("lab_loss_timing_profile_unreadable")),
        Ok(file) => file,
    };
    let metadata = file
        .metadata()
        .map_err(|_| local("lab_loss_timing_profile_unreadable"))?;
    if !metadata.file_type().is_file() || !trusted(&metadata, source.owner) {
        return Err(untrusted());
    }
    let bytes = bounded(file)?;
    let Envelope {
        installation_id,
        profile,
    } = serde_json::from_slice(&bytes).map_err(|_| local("lab_loss_timing_profile_invalid"))?;
    if !profile.valid() || profile.provenance != LossTimingProvenance::MeasuredLab {
        return Err(local("lab_loss_timing_profile_invalid"));
    }
    if installation_id != installation {
        tracing::warn!(
            condition = "lab_loss_timing_profile_stale",
            version = profile.version,
            "the lab timing profile names another installation and is ignored",
        );
        return Ok(None);
    }
    Ok(Some(profile))
}

fn bounded(file: File) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    file.take(MAX_COMMAND_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| local("lab_loss_timing_profile_unreadable"))?;
    if bytes.len() > MAX_COMMAND_BYTES {
        return Err(local("lab_loss_timing_profile_too_large"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn profile(provenance: &str) -> serde_json::Value {
        serde_json::json!({
            "version": 3,
            "provenance": provenance,
            "evidence": "lab run",
            "executions": {
                "00000000-0000-0000-0000-000000000007": {
                    "slowHostPpm": 999_000,
                    "fastControllerPpm": 1_001_000,
                    "stopHostNs": 1,
                    "lostHostNs": 1,
                    "initiationRealNs": 1,
                    "controllerErrorNs": 1,
                }
            }
        })
    }

    fn message(result: Result<Option<LossTimingProfile>, Failure>) -> String {
        result.expect_err("the profile was accepted").to_string()
    }

    #[test]
    fn reads_only_a_trusted_measured_lab_profile_for_this_installation() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("guest");
        let directory = root.path().join("lab");
        let owner = fs::metadata(root.path()).unwrap().uid();
        let installation = Uuid::from_u128(40);
        let source = Source {
            marker: &marker,
            directory: &directory,
            owner,
        };
        assert_eq!(
            message(read(&source, installation)),
            "lab_loss_timing_profile_requires_lab_guest"
        );
        fs::write(&marker, b"").unwrap();
        // No directory and no file both mean no profile.
        assert!(read(&source, installation).unwrap().is_none());
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(read(&source, installation).unwrap().is_none());

        let path = directory.join(FILE);
        let write = |value: serde_json::Value| {
            fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        };
        write(serde_json::json!({
            "installationId": installation,
            "profile": profile("measured-lab"),
        }));
        let accepted = read(&source, installation).unwrap().unwrap();
        assert_eq!(accepted.version, 3);
        assert_eq!(accepted.provenance, LossTimingProvenance::MeasuredLab);

        // A file left from another installation on this boot is ignored.
        assert!(read(&source, Uuid::from_u128(41)).unwrap().is_none());

        // Never a native or unqualified profile, a bare profile or extra keys.
        for value in [
            serde_json::json!({"installationId": installation, "profile": profile("measured-native")}),
            serde_json::json!({"installationId": installation, "profile": profile("unqualified")}),
            profile("measured-lab"),
            serde_json::json!({"installationId": installation, "profile": profile("measured-lab"), "extra": 1}),
        ] {
            write(value);
            assert_eq!(
                message(read(&source, installation)),
                "lab_loss_timing_profile_invalid"
            );
        }

        fs::write(&path, vec![b' '; MAX_COMMAND_BYTES + 1]).unwrap();
        assert_eq!(
            message(read(&source, installation)),
            "lab_loss_timing_profile_too_large"
        );

        // Anyone else able to write the file or directory, or a link, is refused.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        assert_eq!(
            message(read(&source, installation)),
            "lab_loss_timing_profile_untrusted"
        );
        fs::remove_file(&path).unwrap();
        let elsewhere = root.path().join("elsewhere.json");
        fs::write(
            &elsewhere,
            serde_json::to_vec(&serde_json::json!({
                "installationId": installation,
                "profile": profile("measured-lab"),
            }))
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&elsewhere, &path).unwrap();
        assert_eq!(
            message(read(&source, installation)),
            "lab_loss_timing_profile_untrusted"
        );
        fs::remove_file(&path).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(
            message(read(&source, installation)),
            "lab_loss_timing_profile_untrusted"
        );
        let other = Source {
            owner: owner + 1,
            ..source
        };
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            message(read(&other, installation)),
            "lab_loss_timing_profile_untrusted"
        );
    }
}
