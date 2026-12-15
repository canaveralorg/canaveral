//! Container restart bookkeeping for services.

use super::{RestartStreak, ServiceView};
use crate::apply::*;

/// Whether a service replica waits for a restart reserved at its current
/// generation.
pub(in crate::apply) fn restart_reserved(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    value: &PermanentResource,
) -> StorageResult<bool> {
    let Some(service) =
        ServiceView::of(object).filter(|_| value.spec.kind() == PermanentKind::Service)
    else {
        return Ok(false);
    };
    Ok(
        matches!(service.restart(&OwnerView::reader(reader), replica)?,
        Some(restart) if restart.generation == value.generation && restart.retry_at.is_some()),
    )
}

/// Records one more confirmed exit of a service slot and returns the restart
/// attempts it counts for.
///
/// A service restart backs off across the confirmed exits of this slot and
/// generation, whichever permit observed them.
pub(in crate::apply) fn service_attempts(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<u32> {
    let service = ServiceView::of(work.object).ok_or(StoreError::Corrupt)?;
    let count = match service.restart_streak(&OwnerView::reader(reader), work.replica)? {
        Some(streak) if streak.generation == work.generation() => streak.count.saturating_add(1),
        Some(_) | None => 1,
    };
    plan.stage(service.stage_restart_streak(
        work.replica,
        Some(RestartStreak {
            generation: work.generation(),
            count,
        }),
    ));
    Ok(count)
}
