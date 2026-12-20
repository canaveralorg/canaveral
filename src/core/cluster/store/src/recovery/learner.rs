//! Store-only provisioning of an empty learner for a recovery epoch.
//!
//! A survivor that acknowledged a recovery, or any other node, joins the
//! recovery epoch as a new member (D32): it discards its old copy and starts
//! from nothing. Such a learner holds no installation or epoch record, so it
//! cannot take the state of its epoch from a log alone. It stores no log
//! entry, and refuses to apply one, until it has installed a snapshot of
//! exactly its provisioned installation and epoch from a seed peer of that
//! epoch; the first install writes the epoch record. Until then it is never
//! a voter, never campaigns and serves nothing from its incomplete state.

use super::RecoveryEntry;
use crate::{
    database::OpenMode, replication::ReplicationOptions, OpenError, SqliteStore, StartupOptions,
    StoreMarker,
};
use canaveral_domain::INITIAL_EPOCH;
use std::path::Path;

/// Create an empty replicated learner of the recovery epoch `marker` names,
/// in an empty directory, trusting only `replication.seed_peers` until its
/// first configuration is known.
///
/// Refused, before anything is written, while `entry` is
/// [`RecoveryEntry::Disabled`], for the initial epoch (use
/// [`SqliteStore::create_replicated_learner`]), without a seed peer, when
/// the transport's identity is not exactly `marker`, and when any seed peer
/// belongs to another installation or epoch. Reopen it with
/// [`SqliteStore::open_replicated`] and the same marker and at least one seed
/// peer; it creates no authority of its own.
pub async fn create_learner(
    entry: RecoveryEntry,
    path: impl AsRef<Path>,
    options: impl Into<StartupOptions<StoreMarker>>,
    replication: ReplicationOptions,
) -> Result<SqliteStore, OpenError> {
    if entry == RecoveryEntry::Disabled {
        return Err(OpenError::RaftStartup);
    }
    let StartupOptions {
        identity: marker,
        compaction,
    } = options.into();
    let local = replication.transport.identity();
    if marker.epoch <= INITIAL_EPOCH
        || replication.seed_peers.is_empty()
        || local.installation_id != marker.installation_id
        || local.node_id != marker.node_id
        || local.epoch != marker.epoch
        || replication.seed_peers.iter().any(|seed| {
            seed.identity.installation_id != marker.installation_id
                || seed.identity.epoch != marker.epoch
                || seed.identity.node_id == marker.node_id
        })
    {
        return Err(OpenError::RaftStartup);
    }
    SqliteStore::start(
        path.as_ref(),
        OpenMode::RecoveryLearner(marker),
        compaction,
        Some(replication),
    )
    .await
}
