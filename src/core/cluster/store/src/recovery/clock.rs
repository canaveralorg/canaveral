//! Gate 3: holds bound to the old epoch's clocks.
//!
//! A clock origin names one suspend-counting clock, one boot of one
//! machine. The published store keeps the selected survivor's renewal
//! cutoff and promise journal, whose samples were read from that survivor's
//! clock. No sample of the clock that starts the published store may be
//! compared with them: when another survivor supplied the image the clocks
//! differ even if a cloned or restored machine reused the origin, and even
//! the candidate's own frozen samples prove nothing about the clock it has
//! after a move or a restart.
//!
//! The first start of a publication therefore forgets every copied sample,
//! in the transaction that starts the renewal state. The holds themselves
//! stay: the renewal floor, each promise reservation with its full original
//! hold and every maintenance offer and activation. The ordinary restart
//! rules then replace each hold with a fresh full wait from the candidate's
//! first qualified sample, which ends no earlier than the original one.
//! The copied loss anchor names an old-epoch leader and every startup
//! discards it, so the recovery epoch installs its own before any loss.

use super::{publish::PUBLICATION, PublishReceipt};
use crate::{
    database::{raft_state, save_raft_state},
    replication::LogPosition,
};
use canaveral_domain::StorageResult;
use rusqlite::Connection;

/// The publication's membership entry, recorded once its copied samples
/// are forgotten. Later starts keep the candidate's own samples.
const FORGOTTEN: &str = "recovery_copied_clocks_forgotten";

/// Whether this start must forget the copied samples of a publication.
/// Records the decision in `tx`, so it holds once the caller commits and a
/// crash before that commit repeats it at the next start.
pub(crate) fn forget_copied_clocks(tx: &Connection) -> StorageResult<bool> {
    let Some(publication) = raft_state::<PublishReceipt>(tx, PUBLICATION)? else {
        return Ok(false);
    };
    if raft_state::<LogPosition>(tx, FORGOTTEN)?.is_some() {
        return Ok(false);
    }
    save_raft_state(tx, FORGOTTEN, &publication.membership)?;
    Ok(true)
}
