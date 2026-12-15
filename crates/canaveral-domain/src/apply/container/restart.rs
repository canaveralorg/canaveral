//! Container restart bookkeeping for services.

use crate::apply::*;

/// Whether a service replica waits for a restart reserved at its current
/// generation.
pub(in crate::apply) fn restart_reserved(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    value: &PermanentResource,
) -> StorageResult<bool> {
    Ok(value.spec.kind() == PermanentKind::Service
        && matches!(reader.get(&RecordKey::PermanentRestart(object, replica))?,
            Some(Record::PermanentRestart(restart)) if restart.generation == value.generation && restart.retry_at.is_some()))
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
    let key = RecordKey::ServiceRestartStreak(work.object, work.replica);
    let count = match reader.get(&key)? {
        Some(Record::ServiceRestartStreak { generation, count })
            if generation == work.generation() =>
        {
            count.saturating_add(1)
        }
        Some(Record::ServiceRestartStreak { .. }) | None => 1,
        _ => return Err(StoreError::Corrupt),
    };
    plan.put(
        key,
        Record::ServiceRestartStreak {
            generation: work.generation(),
            count,
        },
    );
    Ok(count)
}
