//! Publish and Start (D123): turn the candidate's durable seed into the
//! store that boots the recovery epoch under the candidate's own node ID,
//! with the replayed state and the candidate as its sole voter.
//!
//! Publication is offline. It reads the candidate's frozen store under its
//! ownership lock and never writes it, writes no Raft message, signs
//! nothing and replies to no one. The frozen stores keep their surrender,
//! log, snapshot and seed as evidence. The result is written beside the
//! target, rewritten in one transaction, made durable and only then renamed
//! into place, so a crash leaves either no store or the complete one, and a
//! retry finishes or confirms the same publication.
//!
//! The sole-voter roster drops every other old issuer's CA from the trust
//! bundle, so the same transaction takes their control authority away in
//! the domain as well (D34), exactly as an applied membership change does
//! for each issuer it drops.
//!
//! The same transaction also revokes the mesh key of every node the
//! verified approval lists, voter or host-only, so the epoch never runs with
//! a listed key admitted. Each revocation is the one an ordinary lost host
//! gets (D110), committed by the sole-voter entry: its revision is that
//! entry's log index, the revision of the first mesh plan of the epoch, and
//! the listed nodes take consecutive slots at it. No read-back of the old
//! epoch reaches that index, so none acknowledges the cut.
//!
//! A candidate store publishes to one place only: a directory named
//! [`TARGET_DIRECTORY`] inside the candidate store's own directory, derived
//! from the physical location of the frozen store and never chosen by the
//! caller. Every retry, restart or path alias of the same frozen store
//! therefore reaches the same target, finds the publication there and
//! confirms it, so one frozen candidate can never produce two stores of the
//! recovery epoch.
//!
//! Once a target has been returned as usable it may hold acknowledged
//! writes of the recovery epoch, so it is never built again from the seed.
//! A durable witness in the candidate's directory, outside the target
//! directory, binds the exact frozen candidate file, the publication
//! receipt, the new epoch and the target file. Publication writes it as
//! staged before the rename and as published, naming the target file,
//! before it returns. A missing target, a missing target directory or
//! another file in the target's place then refuses with a named error
//! instead of regenerating it. A crash at any step converges:
//!
//! | crash after              | retry finds                        | retry does                        |
//! |--------------------------|------------------------------------|-----------------------------------|
//! | staging, before witness  | no witness, no target              | stages again                      |
//! | staged witness           | staged witness, no target          | stages the same store again       |
//! | rename                   | staged witness, unstarted target   | confirms and publishes witness    |
//! | published witness        | published witness, same target     | confirms                          |
//!
//! These guarantees assume the witness and the files it names never go
//! backwards. A file-by-file restore with different device or inode numbers
//! refuses. Device renumbering can also reject the original files after a
//! reboot. Keep the candidate offline until the original storage identity
//! is verified and restored. Never delete or edit the witness to recover.
//!
//! A snapshot or block restore can preserve both file identities while
//! losing acknowledged writes. Writing an earlier image into the same
//! inode, or reusing an inode, can also escape detection. Losing both the
//! witness and the target, or restoring the witness to Staged while losing
//! the target, can look like an interrupted first publication and allow
//! restaging. Never start from a rolled-back candidate, target or witness.

use super::{seed::SEED, *};
#[path = "witness.rs"]
pub(super) mod witness;
use crate::{
    database::save_raft_state,
    raft::{Member, Vote, Voters},
    records::Rows,
    replication::{AppliedTrust, MembershipDomainEffect, PeerIdentity},
};
use canaveral_domain::{
    persistence::{
        installation_epoch, installation_row, mesh_fences, Reader, Record, RecordKey, Transaction,
    },
    Collection, MeshFences, MeshRevision, MeshRevocation, Node, NodeActor, Object, Resource,
    Subject,
};
use openraft::vote::RaftLeaderId;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The local record of a publication, kept in the published store.
pub(super) const PUBLICATION: &str = "recovery_publication";
/// The directory beside the candidate store that holds its one publication.
/// A store owns its directory, so the candidate's directory names exactly
/// one frozen store and this directory exactly one publication target.
pub const TARGET_DIRECTORY: &str = "recovery-publication";
/// The database file of the publication inside [`TARGET_DIRECTORY`].
pub const TARGET_NAME: &str = "store.db";
const STAGING: &str = ".publish";
/// The files SQLite may keep beside the staging database. A crash can
/// leave any of them; none may survive into the next attempt, because a
/// stale write-ahead log would replay into a fresh copy of the image.
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// What a publication produced. The same seed always produces the same
/// receipt, so a retry after a crash can confirm it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishReceipt {
    pub seed: SeedReceipt,
    /// The candidate's marker in the recovery epoch. Persist it, as after
    /// any store creation, before opening the store.
    pub marker: StoreMarker,
    /// The sole-voter membership entry that opens the epoch.
    pub membership: LogPosition,
    /// The version of the membership domain effect that removed the old
    /// issuers' control authority.
    pub domain_effect: String,
}

/// Publish the candidate's durable seed as its store for the recovery epoch.
///
/// The candidate's frozen store must hold its own self-pledge taken in from
/// a signed approval that verifies under its durable recovery key, every
/// survivor's receipt and the seed journal written after the full drain.
/// The seed's image must still be exactly the selected survivor's frozen log
/// and snapshot base, replayed, with one stable roster that names the
/// candidate and no membership change, seal or leader command in flight. A
/// missing premise refuses with a named error and leaves no store.
///
/// The published store keeps every replayed domain record, loss pin,
/// renewal and promise hold, maintenance offer and revocation. It also
/// revokes each listed node’s mesh key (see [`revoke_listed_mesh_keys`]). Each
/// replicated hold stays as its old leader wrote it; the control state
/// records the new epoch's first entry as a recovery base, so a snapshot of
/// the new epoch carries the holds as claims of the epoch that wrote them.
/// A keyed protected renewal must name an execution of that epoch and be
/// held by the published inventory and ledger, as installation requires.
/// When one would not stay valid there, publication refuses with
/// [`SurrenderError::InheritedStateInvalid`] and leaves no store. Its identity
/// is the candidate's node ID in the new epoch. One membership entry in a
/// fresh term, led by the candidate, makes the candidate the sole voter. The
/// old snapshot belongs to the old epoch and is dropped; Raft rebuilds one
/// from the replayed state when the log needs it. The selected survivor's
/// local recovery journal stays in its frozen store. Old membership
/// receipts stay only where the new epoch's trust chain can carry them.
///
/// D34: in the same transaction, `effect` removes the control authority of
/// every old issuer the new roster drops, voter or learner, as the applied
/// membership change would. Any other node row that still carries the
/// control role or a CA is a stale issuer and loses it too, so the only
/// control authority left in the domain is the candidate's own, which is
/// kept unchanged. `effect` must be the version the old epoch provisioned:
/// the last control membership entry in the frozen log names it. When the
/// version differs, or a row other than the candidate's still grants control
/// authority afterwards, publication refuses and leaves no store.
///
/// The target is fixed: [`publication_target`] of the candidate path. When
/// it already holds this publication, the call opens it and returns the
/// same receipt without changing it, before or after the store has
/// started. This call is the confirmation Start needs: start the store
/// from that path with [`crate::SqliteStore::open_replicated`] and the
/// returned marker only after it returns, because only then is the witness
/// durable. A target that is missing or is not the file the witness
/// records refuses with [`SurrenderError::PublicationLost`] or
/// [`SurrenderError::PublicationReplaced`], and a witness of another
/// candidate file, publication or epoch with
/// [`SurrenderError::PublicationWitnessInvalid`].
///
/// The target is derived from the frozen store's physical directory, so a
/// symlink, a relative path or another mount of the same directory reaches
/// the same target. A frozen database file with another hard link is
/// refused, because its other name would derive another target, and so is
/// a target directory that is a link or not a directory.
pub async fn publish(
    entry: RecoveryEntry,
    candidate_path: impl AsRef<Path>,
    candidate: StoreMarker,
    effect: Arc<dyn MembershipDomainEffect>,
) -> Result<PublishReceipt, SurrenderError> {
    if entry == RecoveryEntry::Disabled {
        return Err(SurrenderError::RecoveryDisabled);
    }
    // Open the frozen store by the same canonical path the target is
    // derived from, so a link swapped between the two cannot split them.
    let candidate_path = canonical_candidate(candidate_path.as_ref())?;
    let target = target_of(&candidate_path)?;
    let destination = target.clone();
    let frozen = candidate_path.clone();
    let version = effect.version().to_owned();
    let (marker, expected, staged) = with_journal(candidate_path.clone(), candidate, move |db| {
        // A read transaction pins one view of the frozen store; the lock
        // with_journal holds keeps any other publication of it out.
        let tx = db.transaction().map_err(sql_error)?;
        let seed = match seeded(&tx, candidate)? {
            Ok(seed) => seed,
            Err(error) => return Ok(Err(error)),
        };
        #[cfg(unix)]
        if let Err(error) = single_name(&frozen) {
            return Ok(Err(error));
        }
        let marker = StoreMarker {
            epoch: seed.epoch,
            ..candidate
        };
        match prepare(
            &tx,
            &seed,
            candidate,
            marker,
            &frozen,
            &destination,
            &version,
            effect.as_ref(),
        )? {
            Ok((expected, staged)) => Ok(Ok((marker, expected, staged))),
            Err(error) => Ok(Err(error)),
        }
    })
    .await?;

    // Open the result the way Start will, which also checks its identity,
    // epoch, installation record and that no surrender remains. The
    // target's own lock keeps a running store out while it is identified.
    let opened = target.clone();
    let db = tokio::task::spawn_blocking(move || {
        Database::open(opened, OpenMode::Existing(marker.into()), true)
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(SurrenderError::Open)?;
    let identified = target.clone();
    let stored = db
        .run(move |handle| {
            let connection = &handle.connection;
            let stored = raft_state::<PublishReceipt>(connection, PUBLICATION)?;
            let tail = raft::durable_tail(connection)?
                .as_ref()
                .map(LogPosition::from_log_id);
            let applied = raft::last_applied(connection)?
                .as_ref()
                .map(LogPosition::from_log_id);
            Ok((stored, tail, applied, witness::file_id(&identified)))
        })
        .await;
    db.close().await.map_err(SurrenderError::Storage)?;
    let (stored, tail, applied, file) = stored.map_err(SurrenderError::Storage)?;
    let file = file?;
    let receipt = expected.receipt.clone();
    if stored.as_ref() != Some(&receipt) || staged.as_ref().is_some_and(|staged| *staged != receipt)
    {
        return Err(SurrenderError::ConflictingPublication);
    }
    // A target only a staged witness names has never been returned as
    // usable, so it must still be exactly the published image.
    let pristine = tail == Some(receipt.membership) && applied == Some(receipt.membership);

    // Confirm under the candidate's lock again: the witness must be the
    // one the first step left, and the target the file just identified.
    let frozen = candidate_path.clone();
    with_journal(candidate_path, candidate, move |_| {
        let directory = frozen.parent().ok_or(StoreError::Unavailable)?;
        match confirm(directory, &target, expected, file, pristine) {
            Ok(receipt) => Ok(Ok(receipt)),
            Err(error) => Ok(Err(error)),
        }
    })
    .await
}

/// Check the candidate's witness against its target and, when no store
/// has been published yet, stage one and rename it into place under a
/// staged witness. Returns the witness now on disk and the receipt this
/// attempt staged, if any.
#[allow(clippy::too_many_arguments)]
fn prepare(
    tx: &Connection,
    seed: &SeedReceipt,
    candidate: StoreMarker,
    marker: StoreMarker,
    frozen: &Path,
    target: &Path,
    version: &str,
    effect: &dyn MembershipDomainEffect,
) -> StorageResult<Result<(witness::Witness, Option<PublishReceipt>), SurrenderError>> {
    let refuse = |error| Ok(Err(error));
    let directory = frozen.parent().ok_or(StoreError::Unavailable)?;
    let candidate_file = match witness::file_id(frozen) {
        Ok(file) => file,
        Err(error) => return refuse(error),
    };
    let found = match witness::read(directory) {
        Ok(found) => found,
        Err(error) => return refuse(error),
    };
    if let Some(found) = &found {
        if !found.binds(candidate, candidate_file, seed, marker) {
            return refuse(SurrenderError::PublicationWitnessInvalid);
        }
        if found.receipt.domain_effect != version {
            return refuse(SurrenderError::ConflictingPublication);
        }
    }
    let present = match target_present(target) {
        Ok(present) => present,
        Err(error) => return refuse(error),
    };
    match (found, present) {
        (Some(found), true) => {
            if let witness::Stage::Published { target: recorded } = found.stage {
                match witness::file_id(target) {
                    Ok(file) if file == recorded => {}
                    Ok(_) => return refuse(SurrenderError::PublicationReplaced),
                    Err(error) => return refuse(error),
                }
            }
            Ok(Ok((found, None)))
        }
        // A target returned as usable may hold acknowledged writes of the
        // recovery epoch; a new one from the seed would silently drop them.
        (Some(found), false) if matches!(found.stage, witness::Stage::Published { .. }) => {
            refuse(SurrenderError::PublicationLost)
        }
        // Every target is renamed into place under a witness.
        (None, true) => refuse(SurrenderError::PublicationReplaced),
        (found, false) => {
            let created = match target_directory(target) {
                Ok(created) => created,
                Err(error) => return refuse(error),
            };
            let staged = match free_target(target) {
                Ok(()) => stage(tx, seed, marker, target, effect),
                Err(error) => Ok(Err(error)),
            };
            let staged = staged.map(|staged| {
                staged.and_then(|receipt| match &found {
                    // A staged witness was never returned as usable, so its
                    // store may be staged again, but only identically.
                    Some(found) if found.receipt != receipt => {
                        Err(SurrenderError::ConflictingPublication)
                    }
                    Some(found) => Ok((found.clone(), receipt)),
                    None => {
                        let fresh =
                            witness::Witness::new(candidate, candidate_file, receipt.clone());
                        witness::write(directory, &fresh).map(|()| (fresh, receipt))
                    }
                })
            });
            // A refused or failed attempt leaves no staging files, and the
            // candidate's directory as it found it.
            if !matches!(staged, Ok(Ok(_))) {
                for leftover in staging_files(target) {
                    let _ = fs::remove_file(leftover);
                }
                if created == Created::Now {
                    let _ = fs::remove_dir(target.parent().ok_or(StoreError::Unavailable)?);
                }
            }
            let (expected, receipt) = match staged? {
                Ok(staged) => staged,
                Err(error) => return refuse(error),
            };
            #[cfg(test)]
            crash_cut("witnessed");
            install(target)?;
            Ok(Ok((expected, Some(receipt))))
        }
    }
}

/// Turn the staged witness into a published one bound to the target file,
/// durably, or check the published one, before the target is returned as
/// usable.
fn confirm(
    directory: &Path,
    target: &Path,
    expected: witness::Witness,
    file: witness::FileId,
    pristine: bool,
) -> Result<PublishReceipt, SurrenderError> {
    if !target_present(target)? {
        return Err(SurrenderError::PublicationLost);
    }
    if witness::file_id(target)? != file {
        return Err(SurrenderError::PublicationReplaced);
    }
    let published = witness::Witness {
        stage: witness::Stage::Published { target: file },
        ..expected.clone()
    };
    // Another attempt may have confirmed the same target in between.
    let current = witness::read(directory)?;
    if current.as_ref() == Some(&published) {
        return Ok(published.receipt);
    }
    if current.as_ref() != Some(&expected) {
        return Err(SurrenderError::PublicationWitnessInvalid);
    }
    match expected.stage {
        witness::Stage::Published { target: recorded } if recorded == file => {}
        witness::Stage::Published { .. } => return Err(SurrenderError::PublicationReplaced),
        witness::Stage::Staged if !pristine => return Err(SurrenderError::PublicationReplaced),
        witness::Stage::Staged => {
            witness::write(directory, &published)?;
            #[cfg(test)]
            crash_cut("confirmed");
        }
    }
    Ok(expected.receipt)
}

/// Check the candidate's frozen journal and return its durable seed.
fn seeded(
    tx: &Connection,
    candidate: StoreMarker,
) -> StorageResult<Result<SeedReceipt, SurrenderError>> {
    let Some(journal) = read_journal(tx, candidate)? else {
        return Ok(Err(SurrenderError::IncompleteSurrenders));
    };
    if journal.receipt.intent.candidate != candidate.node_id {
        return Ok(Err(SurrenderError::ReceiptMismatch));
    }
    let intent = journal.receipt.intent.clone();
    let mut receipts = vec![journal.receipt];
    receipts.extend(journal.peer);
    let selected = match select_frozen_log(&intent, &receipts) {
        Ok(selected) => selected.clone(),
        Err(error) => return Ok(Err(error)),
    };
    if !journal.seeded {
        return Ok(Err(SurrenderError::NotSeeded));
    }
    let seed: SeedReceipt = raft_state(tx, SEED)?.ok_or(StoreError::Corrupt)?;
    if seed.selected != selected
        || candidate.epoch.checked_add(1) != Some(seed.epoch)
        || seed.boot_node_id != candidate.node_id
    {
        return Err(StoreError::Corrupt);
    }
    // D124: the candidate's pledge must come from a verified approval, not
    // only from a receipt someone wrote into the journal.
    let Some(key) = local_public_key(tx)? else {
        return Ok(Err(SurrenderError::RecoveryKeyUnregistered));
    };
    let approval: Option<Vec<u8>> = tx
        .query_row(
            "SELECT approval FROM recovery_approval WHERE nonce = ?1",
            [intent.approval_id.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let authenticated = approval
        .map(|bytes| decode::<canaveral_domain::SignedRecoveryApproval>(&bytes))
        .transpose()?
        .is_some_and(|signed| {
            canaveral_domain::verify_approval(&key.public_key, &signed)
                && approval_intent(&signed.approval) == intent
                && signed.approval.new_epoch == seed.epoch
        });
    if !authenticated {
        return Ok(Err(SurrenderError::PledgeUnauthenticated));
    }
    Ok(Ok(seed))
}

/// The one database a candidate store publishes to and the recovery epoch
/// starts from: [`TARGET_NAME`] in [`TARGET_DIRECTORY`] inside the frozen
/// store's own physical directory. Every path to the same frozen store
/// names the same target, so the runtime needs no binding of its own;
/// [`publish`] confirms that the file there is the one it published.
pub fn publication_target(candidate_path: impl AsRef<Path>) -> Result<PathBuf, SurrenderError> {
    target_of(&canonical_candidate(candidate_path.as_ref())?)
}

fn canonical_candidate(path: &Path) -> Result<PathBuf, SurrenderError> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(SurrenderError::Open(OpenError::MissingDatabase))
        }
        Err(_) => Err(unavailable()),
    }
}

fn target_of(candidate: &Path) -> Result<PathBuf, SurrenderError> {
    Ok(candidate
        .parent()
        .ok_or_else(unavailable)?
        .join(TARGET_DIRECTORY)
        .join(TARGET_NAME))
}

/// Refuse a frozen database file that another hard link also names: that
/// name would sit in another directory, or be another file name for the
/// same store, and could derive a second target.
#[cfg(unix)]
fn single_name(candidate: &Path) -> Result<(), SurrenderError> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(candidate).map_err(|_| unavailable())?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(SurrenderError::PublicationTargetAliased);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Created {
    Before,
    Now,
}

/// Create the target directory durably, or check the one an earlier
/// attempt created. It must be a real directory, not a link to another.
fn target_directory(target: &Path) -> Result<Created, SurrenderError> {
    let directory = target.parent().ok_or_else(unavailable)?;
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.file_type().is_dir() => return Ok(Created::Before),
        Ok(_) => return Err(SurrenderError::PublicationTargetAliased),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(unavailable()),
    }
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(directory)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(directory);
    created.map_err(|_| unavailable())?;
    fs::File::open(directory.parent().ok_or_else(unavailable)?)
        .and_then(|parent| parent.sync_all())
        .map_err(|_| unavailable())?;
    Ok(Created::Now)
}

pub(super) fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// The staging database and every file SQLite may keep beside it.
fn staging_files(target: &Path) -> [PathBuf; 4] {
    let staging = sibling(target, STAGING);
    [
        sibling(&staging, SIDECARS[0]),
        sibling(&staging, SIDECARS[1]),
        sibling(&staging, SIDECARS[2]),
        staging,
    ]
}

/// Whether the target database exists. Its directory must be a real
/// directory and the target a regular file, not a link to another.
fn target_present(target: &Path) -> Result<bool, SurrenderError> {
    for (path, directory) in [
        (target.parent().ok_or_else(unavailable)?, true),
        (target, false),
    ] {
        match fs::symlink_metadata(path) {
            Ok(metadata)
                if metadata.file_type().is_dir() == directory
                    && (directory || metadata.file_type().is_file()) => {}
            Ok(_) => return Err(SurrenderError::PublicationTargetAliased),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(unavailable()),
        }
    }
    Ok(true)
}

/// A target that does not exist yet may share its directory only with the
/// staging files of an interrupted publication.
fn free_target(target: &Path) -> Result<(), SurrenderError> {
    let mut allowed = staging_files(target).to_vec();
    allowed.push(sibling(target, "-lock"));
    let directory = target.parent().ok_or_else(unavailable)?;
    for entry in fs::read_dir(directory).map_err(|_| unavailable())? {
        let path = entry.map_err(|_| unavailable())?.path();
        if !allowed.contains(&path) {
            return Err(SurrenderError::Open(OpenError::NonEmptyDirectory));
        }
    }
    Ok(())
}

/// Write the seed image beside the target, rewrite it for the new epoch and
/// make it durable there. [`install`] renames it into place.
fn stage(
    tx: &Connection,
    seed: &SeedReceipt,
    marker: StoreMarker,
    target: &Path,
    effect: &dyn MembershipDomainEffect,
) -> StorageResult<Result<PublishReceipt, SurrenderError>> {
    let staging = sibling(target, STAGING);
    // Sidecars first: a stale log or journal must never meet a fresh copy.
    for leftover in staging_files(target) {
        match fs::remove_file(&leftover) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(StoreError::Unavailable),
        }
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&staging)
        .map_err(|_| StoreError::Unavailable)?;
    let mut statement = tx
        .prepare("SELECT position, data FROM recovery_seed_chunks ORDER BY position")
        .map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    let mut chunks = 0;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let position: i64 = row.get(0).map_err(sql_error)?;
        if position != sql_index(chunks)? {
            return Err(StoreError::Corrupt);
        }
        let data = row.get_ref(1).map_err(sql_error)?;
        file.write_all(data.as_blob().map_err(|_| StoreError::Corrupt)?)
            .map_err(|_| StoreError::Unavailable)?;
        chunks += 1;
    }
    if chunks != seed.chunks {
        return Err(StoreError::Corrupt);
    }
    file.sync_all().map_err(|_| StoreError::Unavailable)?;
    drop(file);

    let receipt = match rewrite(&staging, seed, marker, effect) {
        Ok(Ok(receipt)) => receipt,
        result => {
            for leftover in staging_files(target) {
                let _ = fs::remove_file(leftover);
            }
            return result;
        }
    };
    // The rewrite closed in rollback-journal mode, so the staged file holds
    // every committed page. Anything beside it would not follow the rename.
    for sidecar in &staging_files(target)[..SIDECARS.len()] {
        if sidecar.try_exists().map_err(|_| StoreError::Unavailable)? {
            return Err(StoreError::Unavailable);
        }
    }
    fs::File::open(&staging)
        .and_then(|file| file.sync_all())
        .map_err(|_| StoreError::Unavailable)?;
    #[cfg(test)]
    crash_cut("staged");
    Ok(Ok(receipt))
}

/// Rename the durable staged store into place and sync the rename.
fn install(target: &Path) -> StorageResult<()> {
    fs::rename(sibling(target, STAGING), target).map_err(|_| StoreError::Unavailable)?;
    fs::File::open(target.parent().ok_or(StoreError::Unavailable)?)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| StoreError::Unavailable)?;
    #[cfg(test)]
    crash_cut("renamed");
    Ok(())
}

/// Check the staged image against the seed and rewrite it, in one
/// transaction, into the candidate's sole-voter store for the new epoch.
fn rewrite(
    staging: &Path,
    seed: &SeedReceipt,
    marker: StoreMarker,
    effect: &dyn MembershipDomainEffect,
) -> StorageResult<Result<PublishReceipt, SurrenderError>> {
    let selected = &seed.selected;
    let intent = &selected.intent;
    let mut db = Connection::open(staging).map_err(sql_error)?;
    // The seed writes its image in rollback-journal mode. Convert any other
    // image, and refuse when that fails: committed pages must never stay in
    // a write-ahead log, which does not follow the rename. An interrupted
    // conversion leaves only sidecars, which the next attempt removes.
    let mode: String = db
        .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
        .map_err(sql_error)?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(StoreError::Unavailable);
    }
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")
        .map_err(sql_error)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .map_err(sql_error)?;

    // The image must be the selected survivor's, at the seeded epoch.
    let version: u32 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(sql_error)?;
    let (installation, node, epoch, raft_format, replicated, pending): (
        Vec<u8>,
        Vec<u8>,
        i64,
        u32,
        bool,
        bool,
    ) = tx
        .query_row(
            "SELECT installation_id, node_id, epoch, raft_format, replicated, bootstrap_pending
             FROM identity WHERE singleton = 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .map_err(sql_error)?;
    let rows = Rows::new(
        &tx,
        #[cfg(test)]
        None,
    );
    if version != crate::database::SCHEMA_VERSION
        || raft_format != crate::database::RAFT_FORMAT
        || installation != marker.installation_id.as_bytes()
        || node != selected.local.node_id.as_bytes()
        || u64::try_from(epoch).ok() != Some(seed.epoch)
        || !replicated
        || pending
        || installation_epoch(&rows)? != seed.epoch
    {
        return Ok(Err(SurrenderError::ReceiptMismatch));
    }
    if installation_row(&rows)?.is_none_or(|row| row.id != marker.installation_id) {
        return Ok(Err(SurrenderError::InstallationUnrecorded));
    }

    // Exactly the selected frozen log, replayed, and its own snapshot base.
    let last = raft::last_applied(&tx)?.ok_or(StoreError::Corrupt)?;
    let snapshot_base = raft_state::<snapshot::Meta>(&tx, snapshot::SNAPSHOT_META)?
        .and_then(|meta| meta.last_log_id)
        .as_ref()
        .map(LogPosition::from_log_id);
    if LogPosition::from_log_id(&last) != selected.last_log
        || raft::durable_tail(&tx)?
            .as_ref()
            .map(LogPosition::from_log_id)
            != Some(selected.last_log)
        || snapshot_base != selected.snapshot_base
    {
        return Ok(Err(SurrenderError::ReceiptMismatch));
    }

    // One stable roster that names the candidate.
    let Some(old) = raft_state::<Membership>(&tx, raft::MEMBERSHIP)? else {
        return Ok(Err(SurrenderError::InvalidCut));
    };
    if old.get_joint_config().as_slice() != std::slice::from_ref(&intent.voters)
        || old.log_id().as_ref().map(LogPosition::from_log_id) != Some(intent.activation)
        || !intent.voters.contains(&marker.node_id)
    {
        return Ok(Err(SurrenderError::InvalidCut));
    }
    let Some(member) = old.get_node(&marker.node_id).cloned() else {
        return Ok(Err(SurrenderError::InvalidCut));
    };
    if crate::replication::pending(&tx)?.is_some() {
        return Ok(Err(SurrenderError::ControlChangeInFlight));
    }
    // D34 runs the domain effect the old epoch provisioned, as Raft refuses
    // to apply a control entry recorded under another version.
    if last_domain_effect(&tx)?.is_some_and(|recorded| recorded != effect.version()) {
        return Ok(Err(SurrenderError::DomainEffectMismatch));
    }
    let prior = crate::replication::applied_trust(&tx, marker)?;

    // A fresh term above every vote and entry the image holds, led by the
    // candidate, opens the epoch with the candidate as sole voter.
    let vote: Option<Vote> = raft_state(&tx, raft::VOTE)?;
    let term = vote
        .map_or(0, |vote| vote.leader_id().term())
        .max(last.committed_leader_id().term)
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    let vote = Vote::new_committed(term, marker.node_id);
    let id = LogId::new(
        vote.leader_id().to_committed(),
        last.index.checked_add(1).ok_or(StoreError::Corrupt)?,
    );
    let voters = Voters::new(
        vec![BTreeSet::from([marker.node_id])],
        BTreeMap::<Uuid, Member>::from([(marker.node_id, member)]),
    )
    .map_err(|_| StoreError::Corrupt)?;
    let membership = Membership::new(Some(id), voters.clone());
    if !crate::replication::rebase_for_recovery(&tx, marker, &membership)? {
        return Ok(Err(SurrenderError::ControlChangeInFlight));
    }
    tx.execute(
        "INSERT INTO raft_log (position, entry) VALUES (?1, ?2)",
        rusqlite::params![
            sql_index(id.index)?,
            encode(&Entry {
                log_id: id,
                payload: Payload::Membership(voters),
            })?
        ],
    )
    .map_err(sql_error)?;
    // The replayed log is the old epoch's, like its snapshot below. A new
    // member takes the epoch only from a snapshot of it and stores no log
    // before one, so every replayed position counts as compacted and Raft
    // starts each new member from a snapshot. The replayed state, and every
    // hold that names an old position, stays.
    tx.execute(
        "DELETE FROM raft_log WHERE position <= ?1",
        [sql_index(last.index)?],
    )
    .map_err(sql_error)?;
    save_raft_state(&tx, raft::PURGED, &last)?;
    save_raft_state(&tx, raft::VOTE, &vote)?;
    save_raft_state(&tx, raft::APPLIED, &id)?;
    save_raft_state(&tx, raft::MEMBERSHIP, &membership)?;
    // New members receive this state as a snapshot of the recovery epoch.
    // Each replayed renewal, offer and activation must stay valid there,
    // owned by the epoch that wrote it, or no member could ever join. A
    // keyed protected grant must also restore against the inventory and
    // ledger the published records carry, as installation checks it.
    let control = crate::replication::control_state(&tx)?;
    let renewals = crate::replication::renewal::history(&tx)?;
    if !control.valid_snapshot(marker, id, &membership)
        || !renewals.valid(marker, control.epochs(), id)
        || !crate::replication::renewal::restorable(&tx, &renewals)?
    {
        return Ok(Err(SurrenderError::InheritedStateInvalid));
    }
    tx.execute(
        "UPDATE identity SET node_id = ?1 WHERE singleton = 1",
        [marker.node_id.as_bytes().as_slice()],
    )
    .map_err(sql_error)?;
    if let Err(error) =
        revoke_old_authority(&tx, marker, prior, LogPosition::from_log_id(&id), effect)?
    {
        return Ok(Err(error));
    }
    if let Err(error) = revoke_listed_mesh_keys(&tx, intent, id.index)? {
        return Ok(Err(error));
    }

    // The old snapshot is the old epoch's and names the old roster. The
    // selected survivor's local journal stays in its frozen store.
    for table in [
        "snapshot_chunks",
        "recovery_seed_chunks",
        "recovery_surrender",
        "recovery_approval",
        "recovery_approval_refusal",
    ] {
        tx.execute(&format!("DELETE FROM {table}"), [])
            .map_err(sql_error)?;
    }
    for key in [
        SEED,
        snapshot::SNAPSHOT_META,
        snapshot::SNAPSHOT_SIZE,
        snapshot::SNAPSHOT_BOUNDARY,
    ] {
        tx.execute("DELETE FROM raft_state WHERE key = ?1", [key])
            .map_err(sql_error)?;
    }
    let receipt = PublishReceipt {
        seed: seed.clone(),
        marker,
        membership: LogPosition::from_log_id(&id),
        domain_effect: effect.version().to_owned(),
    };
    save_raft_state(&tx, PUBLICATION, &receipt)?;
    tx.commit().map_err(sql_error)?;
    db.close().map_err(|(_, error)| sql_error(error))?;
    Ok(Ok(receipt))
}

/// The domain effect version named by the last control membership entry
/// the frozen log retains, if that entry names one.
fn last_domain_effect(tx: &Connection) -> StorageResult<Option<String>> {
    let mut statement = tx
        .prepare("SELECT entry FROM raft_log ORDER BY position DESC")
        .map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let entry: Entry = decode(
            row.get_ref(0)
                .map_err(sql_error)?
                .as_blob()
                .map_err(|_| StoreError::Corrupt)?,
        )?;
        if let Payload::Control(_, effect) = entry.payload {
            return Ok(effect.domain_effect);
        }
    }
    Ok(None)
}

/// D34: take control authority away from every node but the candidate, in
/// the transaction that installs the sole-voter roster at `position`.
///
/// As an applied membership change does, `effect` runs for each issuer of
/// `prior`, the old roster's trust, that the new roster no longer trusts:
/// voters and learners alike. A node row that still carries the control
/// role or a CA afterwards, such as one of another incarnation or a node
/// outside the old roster, is a stale issuer and the effect runs for it at
/// the row's own incarnation. Refuses with
/// [`SurrenderError::ControlAuthorityRetained`] when any row other than the
/// candidate's still grants control authority; the caller then refuses
/// the whole publication.
///
/// The candidate keeps its own authority. Its row must leave the effect
/// exactly as it entered, and when the new roster trusts the candidate's CA
/// its row must hold the control role and that CA at the roster's
/// incarnation, so the domain, mesh TLS and join material agree. Otherwise
/// publication refuses with [`SurrenderError::CandidateAuthorityInconsistent`].
fn revoke_old_authority(
    tx: &Connection,
    marker: StoreMarker,
    prior: AppliedTrust,
    position: LogPosition,
    effect: &dyn MembershipDomainEffect,
) -> StorageResult<Result<(), SurrenderError>> {
    let after = crate::replication::applied_trust(tx, marker)?;
    if after.issuers.keys().any(|id| *id != marker.node_id) {
        return Err(StoreError::Corrupt);
    }
    let mut rows = Rows::new(
        tx,
        #[cfg(test)]
        None,
    );
    let own_key = node_key(marker.node_id);
    let own = rows.get(&own_key)?;
    for (id, (identity, _)) in prior.issuers {
        if !after.issuers.contains_key(&id) {
            effect.remove_control_authority(&mut rows, identity, position)?;
        }
    }
    let local = PeerIdentity::from_marker(marker, 1);
    for node in control_nodes(&rows, marker.node_id)? {
        let identity = PeerIdentity {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
            ..local
        };
        effect.remove_control_authority(&mut rows, identity, position)?;
    }
    if !control_nodes(&rows, marker.node_id)?.is_empty() {
        return Ok(Err(SurrenderError::ControlAuthorityRetained));
    }
    let kept = rows.get(&own_key)?;
    let consistent = after
        .issuers
        .get(&marker.node_id)
        .is_none_or(|(identity, ca)| {
            matches!(
                &kept,
                Some(Record::Resource(Resource::Node(node)))
                    if node.cluster.roles.control
                        && node.cluster.control_ca.as_ref() == Some(ca)
                        && node.cluster.incarnation == identity.incarnation
            )
        });
    if kept != own || !consistent {
        return Ok(Err(SurrenderError::CandidateAuthorityInconsistent));
    }
    Ok(Ok(()))
}

/// D123: revoke the mesh key of every node `intent` lists, in the
/// transaction that installs the sole-voter roster at log index `revision`.
///
/// `intent` is the seed's, which [`seeded`] checked against the signed
/// approval under the candidate's durable recovery key before staging, and
/// its listed voters and host-only nodes are treated alike. Each listed node row gets the revocation an ordinary
/// lost host gets (D110): of its current incarnation, under the key the
/// row records, not yet cleaned and with no recovery successor, so the
/// existing cleanup, rejoin and replacement rules apply to it unchanged. A
/// listed incarnation the replayed state already revokes under that key
/// keeps its revocation as it is; a revocation of an earlier incarnation
/// or of another node does not stand in for it. Every revocation the
/// replayed state holds is kept.
///
/// The new revocations share one revision, `revision`, in node ID order:
/// the first mesh plan of the epoch carries them together, and a
/// read-back through it covers them all. Every replayed revocation and
/// read-back names an index of the frozen log, below `revision`, so none
/// can stand for the cut; a journal that says otherwise is corrupt.
///
/// A listed node without a node row has no mesh key in the replicated
/// state, and so no mesh authority to revoke. Publication refuses, rather
/// than skip a listed key, when the key is also an unlisted node's, when
/// the listed incarnation is revoked under another key, and when the
/// journal cannot hold every revocation. Every unlisted node keeps exactly
/// the mesh authority it had.
fn revoke_listed_mesh_keys(
    tx: &Connection,
    intent: &Intent,
    revision: u64,
) -> StorageResult<Result<(), SurrenderError>> {
    let mut rows = Rows::new(
        tx,
        #[cfg(test)]
        None,
    );
    let before = mesh_fences(&rows)?;
    if !before.valid()
        || before
            .latest_index()
            .is_some_and(|latest| latest >= revision)
        || before
            .read_back
            .values()
            .any(|read| read.through >= revision)
    {
        return Err(StoreError::Corrupt);
    }
    let listed: BTreeSet<Uuid> = intent.fenced.union(&intent.fenced_hosts).copied().collect();
    let (listed_rows, unlisted): (Vec<Node>, Vec<Node>) = all_nodes(&rows)?
        .into_values()
        .partition(|node| listed.contains(&node.id));
    let mut cut = Vec::new();
    for node in listed_rows {
        let target = actor(&node);
        let key = node.cluster.identity.mesh_public_key;
        match before
            .revocations
            .values()
            .find(|fence| fence.target == target)
        {
            Some(fence) if fence.public_key == key => {}
            Some(_) => return Ok(Err(SurrenderError::ListedMeshFenceConflict)),
            None => cut.push(MeshRevocation {
                target,
                public_key: key,
                cleaned: None,
                recovery_incarnation: None,
            }),
        }
    }
    if cut.is_empty() {
        return Ok(Ok(()));
    }
    if before.revocations.len() + cut.len() > MeshFences::MAX_REVOCATIONS {
        return Ok(Err(SurrenderError::MeshFenceCapacity));
    }
    let mut after = before.clone();
    for (slot, fence) in cut.into_iter().enumerate() {
        let slot = u32::try_from(slot).map_err(|_| StoreError::Corrupt)?;
        after.revocations.insert(
            MeshRevision {
                index: revision,
                slot,
            },
            fence,
        );
    }
    for node in &unlisted {
        let key = &node.cluster.identity.mesh_public_key;
        if before.allows(actor(node), key) != after.allows(actor(node), key) {
            return Ok(Err(SurrenderError::ListedMeshKeyShared));
        }
    }
    if !after.valid() {
        return Err(StoreError::Corrupt);
    }
    rows.put(RecordKey::MeshFences, Record::MeshFences(after))?;
    Ok(Ok(()))
}

fn actor(node: &Node) -> NodeActor {
    NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    }
}

/// Every node row, by node ID.
fn all_nodes(rows: &Rows<'_>) -> StorageResult<BTreeMap<Uuid, Node>> {
    let mut found = BTreeMap::new();
    let mut after = None;
    loop {
        let page = rows.objects(Collection::Nodes, after, 128)?;
        let Some((last, _)) = page.last() else {
            return Ok(found);
        };
        after = Some(last.id);
        for (_, record) in page {
            if let Record::Resource(Resource::Node(node)) = record {
                found.insert(node.id, node);
            }
        }
    }
}

fn node_key(id: Uuid) -> RecordKey {
    RecordKey::Subject(Subject::Object(Object {
        collection: Collection::Nodes,
        id,
    }))
}

/// Every node row other than `candidate` whose control role or recorded CA
/// could still grant control authority, whatever its state.
fn control_nodes(rows: &Rows<'_>, candidate: Uuid) -> StorageResult<Vec<Node>> {
    Ok(all_nodes(rows)?
        .into_values()
        .filter(|node| {
            node.id != candidate
                && (node.cluster.roles.control || node.cluster.control_ca.is_some())
        })
        .collect())
}

fn unavailable() -> SurrenderError {
    SurrenderError::Storage(StoreError::Unavailable)
}

#[cfg(test)]
fn crash_cut(point: &str) {
    if std::env::var("CANAVERAL_TEST_PUBLISH_CRASH").as_deref() == Ok(point) {
        std::process::exit(75);
    }
}
