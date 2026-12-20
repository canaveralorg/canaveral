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
//! A candidate store publishes to one place only: a directory named
//! [`TARGET_DIRECTORY`] inside the candidate store's own directory, derived
//! from the physical location of the frozen store and never chosen by the
//! caller. Every retry, restart or path alias of the same frozen store
//! therefore reaches the same target, finds the publication there and
//! confirms it, so one frozen candidate can never produce two stores of the
//! recovery epoch.

use super::{seed::SEED, *};
use crate::{
    database::save_raft_state,
    raft::{Member, Vote, Voters},
    records::Rows,
    replication::{AppliedTrust, MembershipDomainEffect, PeerIdentity},
};
use canaveral_domain::{
    persistence::{installation_epoch, installation_row, Reader, Record, RecordKey},
    Collection, Node, Object, Resource, Subject,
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
/// renewal and promise hold, maintenance offer and revocation. Its identity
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
/// started. Start it from that path with
/// [`crate::SqliteStore::open_replicated`] and the returned marker.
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
    let (seed, marker, staged) = with_journal(candidate_path, candidate, move |db| {
        // A read transaction pins one view of the frozen store; the lock
        // with_journal holds keeps any other publication of it out.
        let tx = db.transaction().map_err(sql_error)?;
        let seed = match seeded(&tx, candidate)? {
            Ok(seed) => seed,
            Err(error) => return Ok(Err(error)),
        };
        if let Err(error) = single_name(&frozen) {
            return Ok(Err(error));
        }
        let marker = StoreMarker {
            epoch: seed.epoch,
            ..candidate
        };
        let directory = match target_directory(&destination) {
            Ok(directory) => directory,
            Err(error) => return Ok(Err(error)),
        };
        let staged = match free_target(&destination) {
            Ok(Target::Published) => None,
            Ok(Target::Free) => {
                let staged = stage(&tx, &seed, marker, &destination, effect.as_ref());
                // A refused or failed attempt removed its staging files.
                // When it also created the target directory, leave the
                // candidate's directory as it found it.
                if !matches!(staged, Ok(Ok(_))) && directory == Created::Now {
                    let _ = fs::remove_dir(destination.parent().ok_or(StoreError::Unavailable)?);
                }
                match staged? {
                    Ok(receipt) => Some(receipt),
                    Err(error) => return Ok(Err(error)),
                }
            }
            Err(error) => return Ok(Err(error)),
        };
        Ok(Ok((seed, marker, staged)))
    })
    .await?;

    // Open the result the way Start will, which also checks its identity,
    // epoch, installation record and that no surrender remains.
    let db = tokio::task::spawn_blocking(move || {
        Database::open(target, OpenMode::Existing(marker.into()), true)
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(SurrenderError::Open)?;
    let stored = db
        .run(|handle| raft_state::<PublishReceipt>(&handle.connection, PUBLICATION))
        .await;
    db.close().await.map_err(SurrenderError::Storage)?;
    let stored = stored.map_err(SurrenderError::Storage)?;
    match (stored, staged) {
        (Some(stored), Some(staged)) if stored == staged => Ok(stored),
        (Some(stored), None)
            if stored.seed == seed
                && stored.marker == marker
                && stored.domain_effect == version =>
        {
            Ok(stored)
        }
        _ => Err(SurrenderError::ConflictingPublication),
    }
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

enum Target {
    Free,
    Published,
}

/// The one database a candidate store publishes to and the recovery epoch
/// starts from: [`TARGET_NAME`] in [`TARGET_DIRECTORY`] inside the frozen
/// store's own physical directory. Every path to the same frozen store
/// names the same target, so the runtime needs no binding of its own.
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
fn single_name(candidate: &Path) -> Result<(), SurrenderError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(candidate).map_err(|_| unavailable())?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(SurrenderError::PublicationTargetAliased);
        }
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
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory).map_err(|_| unavailable())?;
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

/// A target is published once its database exists. Otherwise its directory
/// may hold only the staging files of an interrupted publication.
fn free_target(target: &Path) -> Result<Target, SurrenderError> {
    if target.try_exists().map_err(|_| unavailable())? {
        return Ok(Target::Published);
    }
    let mut allowed = staging_files(target).to_vec();
    allowed.push(sibling(target, "-lock"));
    let directory = target.parent().ok_or_else(unavailable)?;
    for entry in fs::read_dir(directory).map_err(|_| unavailable())? {
        let path = entry.map_err(|_| unavailable())?.path();
        if !allowed.contains(&path) {
            return Err(SurrenderError::Open(OpenError::NonEmptyDirectory));
        }
    }
    Ok(Target::Free)
}

/// Write the seed image beside the target, rewrite it for the new epoch and
/// rename it into place once it is durable.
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
    fs::rename(&staging, target).map_err(|_| StoreError::Unavailable)?;
    fs::File::open(target.parent().ok_or(StoreError::Unavailable)?)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| StoreError::Unavailable)?;
    #[cfg(test)]
    crash_cut("renamed");
    Ok(Ok(receipt))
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
    save_raft_state(&tx, raft::VOTE, &vote)?;
    save_raft_state(&tx, raft::APPLIED, &id)?;
    save_raft_state(&tx, raft::MEMBERSHIP, &membership)?;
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

fn node_key(id: Uuid) -> RecordKey {
    RecordKey::Subject(Subject::Object(Object {
        collection: Collection::Nodes,
        id,
    }))
}

/// Every node row other than `candidate` whose control role or recorded CA
/// could still grant control authority, whatever its state.
fn control_nodes(rows: &Rows<'_>, candidate: Uuid) -> StorageResult<Vec<Node>> {
    let mut found = Vec::new();
    let mut after = None;
    loop {
        let page = rows.objects(Collection::Nodes, after, 128)?;
        let Some((last, _)) = page.last() else {
            return Ok(found);
        };
        after = Some(last.id);
        for (_, record) in page {
            if let Record::Resource(Resource::Node(node)) = record {
                if node.id != candidate
                    && (node.cluster.roles.control || node.cluster.control_ca.is_some())
                {
                    found.push(node);
                }
            }
        }
    }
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
