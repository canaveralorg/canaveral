//! Compute-owned pieces of a local run: the virtual machine restart after a
//! committed exit.

use super::{Reconciler, Result};
use crate::workload_host::{DriverStep, WorkloadDriver};
use canaveral_domain::{PermanentRun, QueryKind, Store, StoreError, Timestamp, View};

/// Whether the restart back-off after `exits` counted exits has passed.
pub(super) fn restart_due(now: Timestamp, observed_at: Timestamp, exits: u32) -> bool {
    now.saturating_sub(observed_at) >= 1u64 << exits.min(6)
}

impl<D: WorkloadDriver> Reconciler<D> {
    /// The restart of an exited run, once control committed the exit with a
    /// restart and its back-off has passed. `container` restarts one
    /// component; `None` restarts the whole machine.
    pub(super) async fn restart_effect(
        &self,
        store: &impl Store,
        run: Option<PermanentRun>,
        exits: u32,
        container: Option<u16>,
    ) -> Result<Option<(DriverStep, Option<u16>)>> {
        let Some(exit) = run
            .and_then(|run| run.exit)
            .filter(|exit| exit.count == exits && exit.restart)
        else {
            return Ok(None);
        };
        let View::Clock(now) = self.read(store, QueryKind::Clock).await? else {
            return Err(StoreError::Corrupt.into());
        };
        Ok(restart_due(now, exit.observed_at, exits).then_some((DriverStep::Start, container)))
    }
}

#[cfg(test)]
mod tests {
    use super::restart_due;

    #[test]
    fn restart_back_off_doubles_per_exit_up_to_sixty_four_ticks() {
        assert!(!restart_due(10, 10, 0));
        assert!(restart_due(11, 10, 0));
        assert!(!restart_due(13, 10, 2));
        assert!(restart_due(14, 10, 2));
        assert!(!restart_due(73, 10, 9));
        assert!(restart_due(74, 10, 9));
        // A clock behind the exit never restarts early.
        assert!(!restart_due(5, 10, 0));
    }
}
