//! The durable publication witness (D123): the record, outside the target
//! directory, that one frozen candidate store published its recovery epoch
//! to one exact target file.
//!
//! The witness lives in the candidate store's own directory, beside the
//! frozen database and never inside [`super::TARGET_DIRECTORY`], so losing or
//! moving the target, or its whole directory, leaves the witness behind. It
//! is written only while the candidate's ownership lock is held, through a
//! durable temporary file renamed into place, and the frozen database itself
//! is never written.
//!
//! A witness names the candidate's marker and the physical file of its
//! frozen database, the new epoch and the full publication receipt. It goes
//! through two states:
//!
//! - [`Stage::Staged`] is written once the staged store is durable and
//!   before it is renamed into place. A target may exist only under a
//!   witness, so a target without one is refused as replaced.
//! - [`Stage::Published`] adds the identity of the renamed target file and
//!   is written durably before publication returns the target as usable.
//!   From then on the target is never regenerated: a missing target refuses
//!   with [`SurrenderError::PublicationLost`] and another file at the target
//!   path with [`SurrenderError::PublicationReplaced`].
//!
//! A sealed digest over the record turns a torn or edited witness into
//! [`SurrenderError::PublicationWitnessInvalid`]. It detects damage, not an
//! adversary who can write the candidate's directory.

use super::{unavailable, PublishReceipt, SurrenderError};
use crate::StoreMarker;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// The witness file in the candidate store's directory.
pub(in crate::recovery) const WITNESS: &str = "recovery-publication.witness";
const TEMPORARY: &str = "recovery-publication.witness.tmp";
const FORMAT: u32 = 1;

/// Unix device and inode numbers survive a rename within the file system.
/// A new device number after reboot can cause a false refusal. A reused
/// inode or a snapshot rollback can reproduce this pair for older data.
/// See the publication module for the storage assumptions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::recovery) struct FileId {
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::recovery) enum Stage {
    /// The staged store is durable and about to become the target. It has
    /// never been returned as usable.
    Staged,
    /// The target file was returned as usable and may hold writes.
    Published { target: FileId },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::recovery) struct Witness {
    pub format: u32,
    /// The frozen candidate store's marker in the old epoch.
    pub candidate: StoreMarker,
    /// The frozen candidate database file.
    pub candidate_file: FileId,
    /// The recovery epoch the publication starts.
    pub epoch: u64,
    pub receipt: PublishReceipt,
    pub stage: Stage,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    witness: Witness,
    digest: String,
}

impl Witness {
    pub(in crate::recovery) fn new(
        candidate: StoreMarker,
        candidate_file: FileId,
        receipt: PublishReceipt,
    ) -> Self {
        Self {
            format: FORMAT,
            candidate,
            candidate_file,
            epoch: receipt.marker.epoch,
            receipt,
            stage: Stage::Staged,
        }
    }

    /// Whether the witness belongs to this frozen candidate file, this
    /// seed and this new marker. A witness copied from another candidate
    /// directory, left from another recovery or edited fails.
    pub(in crate::recovery) fn binds(
        &self,
        candidate: StoreMarker,
        candidate_file: FileId,
        receipt_seed: &crate::recovery::SeedReceipt,
        marker: StoreMarker,
    ) -> bool {
        self.format == FORMAT
            && self.candidate == candidate
            && self.candidate_file == candidate_file
            && self.epoch == marker.epoch
            && self.receipt.marker == marker
            && self.receipt.seed == *receipt_seed
    }
}

fn digest(witness: &Witness) -> Result<String, SurrenderError> {
    let body = serde_json::to_vec(witness).map_err(|_| unavailable())?;
    Ok(Sha256::digest(&body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(in crate::recovery) fn path(directory: &Path) -> PathBuf {
    directory.join(WITNESS)
}

/// The identity of the file `path` names, without following a final link.
#[cfg(unix)]
pub(in crate::recovery) fn file_id(path: &Path) -> Result<FileId, SurrenderError> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    Ok(FileId {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

/// Without a stable file identity a witness cannot bind a target, so
/// publication is unavailable.
#[cfg(not(unix))]
pub(in crate::recovery) fn file_id(_path: &Path) -> Result<FileId, SurrenderError> {
    Err(unavailable())
}

/// Read the witness in the candidate's directory, if there is one.
pub(in crate::recovery) fn read(directory: &Path) -> Result<Option<Witness>, SurrenderError> {
    let path = path(directory);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(SurrenderError::PublicationWitnessInvalid),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unavailable()),
    }
    let bytes = fs::read(&path).map_err(|_| unavailable())?;
    let Ok(sealed) = serde_json::from_slice::<Sealed>(&bytes) else {
        return Err(SurrenderError::PublicationWitnessInvalid);
    };
    if sealed.digest != digest(&sealed.witness)? || sealed.witness.format != FORMAT {
        return Err(SurrenderError::PublicationWitnessInvalid);
    }
    Ok(Some(sealed.witness))
}

/// Replace the witness durably: the new record is complete on disk and its
/// rename is synced before this returns, so a crash leaves the old or the
/// new witness, never a mix.
pub(in crate::recovery) fn write(
    directory: &Path,
    witness: &Witness,
) -> Result<(), SurrenderError> {
    let sealed = Sealed {
        witness: witness.clone(),
        digest: digest(witness)?,
    };
    let bytes = serde_json::to_vec(&sealed).map_err(|_| unavailable())?;
    let temporary = directory.join(TEMPORARY);
    match fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(unavailable()),
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(|_| unavailable())?;
    file.write_all(&bytes).map_err(|_| unavailable())?;
    file.sync_all().map_err(|_| unavailable())?;
    drop(file);
    fs::rename(&temporary, path(directory)).map_err(|_| unavailable())?;
    fs::File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| unavailable())
}
