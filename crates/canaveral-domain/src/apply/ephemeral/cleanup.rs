use super::*;

const HISTORY_COUNT: usize = 1_024;
const HISTORY_SECONDS: u64 = 86_400;
const SWEEP_BATCH: usize = 32;

pub(super) fn history(
    tx: &impl Reader,
    project: ProjectScope,
) -> StorageResult<std::collections::VecDeque<(Uuid, Object)>> {
    match tx.get(&RecordKey::EphemeralHistory(project))? {
        None => Ok(Default::default()),
        Some(Record::EphemeralHistory(history)) => Ok(history),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn terminal_key(position: Uuid) -> RecordKey {
    RecordKey::Subject(Subject::Object(obj(
        Collection::EphemeralTerminal,
        position,
    )))
}

/// The sequence a history position records. Sequences are never reused, so
/// it names one generation of a request.
pub(super) fn position_sequence(position: Uuid) -> u64 {
    position.as_u128() as u64
}

/// Forgets the terminal request a history entry names. The entry names the
/// request by client ID, so the record is removed only while it is still the
/// generation the entry recorded.
fn forget(tx: &mut impl Transaction, position: Uuid, object: Object) -> StorageResult<()> {
    if matches!(object_resource(tx, object)?,
        Some(Resource::Ephemeral(value)) if value.sequence == position_sequence(position))
    {
        tx.put(RecordKey::Subject(Subject::Object(object)), Record::Pruned)?;
    }
    tx.put(terminal_key(position), Record::Pruned)
}

pub(in crate::apply) fn record_terminal(
    tx: &mut impl Transaction,
    subject: Subject,
    change: &Change,
    at: Timestamp,
) -> StorageResult<()> {
    let (
        Subject::Object(object),
        Change::Upsert {
            resource: Resource::Ephemeral(value),
        },
    ) = (subject, change)
    else {
        return Ok(());
    };
    if !matches!(
        value.state,
        EphemeralState::Refused
            | EphemeralState::Cancelled
            | EphemeralState::DeadlinePassed
            | EphemeralState::Destroyed
    ) {
        return Ok(());
    }
    // Use the same UUID as the ordered index. Its string encoding survives
    // snapshot decoding through Serde's internally tagged row envelope.
    let position = Uuid::from_u128((u128::from(at) << 64) | u128::from(value.sequence));
    let mut history = history(tx, value.project)?;
    let index = history.partition_point(|(old, _)| *old < position);
    history.insert(index, (position, object));
    if history.len() > HISTORY_COUNT {
        let (old, object) = history.pop_front().ok_or(StoreError::Corrupt)?;
        forget(tx, old, object)?;
    }
    if !history.iter().any(|(entry, _)| *entry == position) {
        return Ok(());
    }
    tx.put(
        RecordKey::EphemeralHistory(value.project),
        Record::EphemeralHistory(history),
    )?;
    tx.put(terminal_key(position), Record::EphemeralObject(object))
}

/// Runs the maintenance sweep and returns the lease generations it ended,
/// in emission order, for composition to hand to Identity in the same
/// transaction.
pub(in crate::apply) fn maintain(
    tx: &mut impl Transaction,
    at: Timestamp,
) -> StorageResult<Vec<LeaseGeneration>> {
    let mut ended = Vec::new();
    sweep(tx, at, &mut ended)?;
    Ok(ended)
}

fn sweep(
    tx: &mut impl Transaction,
    at: Timestamp,
    ended: &mut Vec<LeaseGeneration>,
) -> StorageResult<()> {
    for (entry, row) in tx.objects(Collection::EphemeralHoldDeadline, None, SWEEP_BATCH)? {
        if at < (entry.id.as_u128() >> 64) as u64 {
            break;
        }
        let Record::EphemeralHoldRef(reference) = row else {
            return Err(StoreError::Corrupt);
        };
        // The deadline row and its hold are written and cleared together.
        let Some(hold) =
            resolve_stored_hold(tx, reference)?.filter(|hold| hold.deadline_key == entry)
        else {
            return Err(StoreError::Corrupt);
        };
        let mut plan = Plan::new(Applied::Empty);
        withdraw_hold(&mut plan, tx, reference.node, hold).map_err(projection_failure)?;
        commit_maintenance(tx, plan, at, ended)?;
    }
    for (entry, row) in tx.objects(Collection::EphemeralTerminal, None, SWEEP_BATCH)? {
        let position = entry.id;
        if issuer_deadline((position.as_u128() >> 64) as u64, HISTORY_SECONDS)
            .is_none_or(|deadline| at < deadline)
        {
            break;
        }
        let Record::EphemeralObject(object) = row else {
            return Err(StoreError::Corrupt);
        };
        let Collection::Ephemeral { project } = object.collection else {
            return Err(StoreError::Corrupt);
        };
        let mut history = history(tx, project)?;
        if history.pop_front() != Some((position, object)) {
            return Err(StoreError::Corrupt);
        }
        forget(tx, position, object)?;
        let key = RecordKey::EphemeralHistory(project);
        tx.put(
            key,
            if history.is_empty() {
                Record::Pruned
            } else {
                Record::EphemeralHistory(history)
            },
        )?;
    }

    let mut state = queue(tx)?;
    if state.waiting == 0 {
        return Ok(());
    }
    let batch = tx.objects(Collection::EphemeralWaiting, state.sweep_after, SWEEP_BATCH)?;
    let mut after = None;
    for (object, row) in batch {
        after = Some(object.id);
        let Record::Resource(Resource::Ephemeral(row)) = row else {
            return Err(StoreError::Corrupt);
        };
        // The sweep acts on the stored request, and only while it is the
        // waiting generation this row was written for.
        let mut value = match object_resource(tx, request_object(row.project, row.id))? {
            Some(Resource::Ephemeral(value))
                if value.generation == row.generation
                    && value.sequence == row.sequence
                    && value.state == EphemeralState::Waiting =>
            {
                value
            }
            _ => return Err(StoreError::Corrupt),
        };
        let declined = if at >= value.spec.queue_deadline {
            Some((EphemeralState::DeadlinePassed, None))
        } else {
            let scopes = load_scopes(tx, value.project, state).map_err(projection_failure)?;
            if scopes.iter().any(|scope| {
                !scope.usage.waiting.fits(scope.policy.waiting)
                    || !scope.policy.permits(&value.spec)
                    || exceeds_queue_limit(
                        value.spec.queue_deadline,
                        value.created_at,
                        &scope.policy,
                    )
                    || !EphemeralCapacity::default()
                        .add(value.spec.resources)
                        .fits(scope.policy.held)
            }) {
                Some((
                    EphemeralState::Refused,
                    Some(ErrorCode::EphemeralPolicyDenied),
                ))
            } else if !ever_fits(tx, &value.spec.placement(value.project))
                .map_err(projection_failure)?
            {
                Some((
                    EphemeralState::Refused,
                    Some(ErrorCode::EphemeralUnsatisfiable),
                ))
            } else {
                None
            }
        };
        if let Some((new_state, refusal)) = declined {
            let mut plan = Plan::new(Applied::Empty);
            remove_waiting(&mut plan, tx, &value, queue(tx)?, false).map_err(projection_failure)?;
            withdraw_request_hold(&mut plan, tx, &value, at).map_err(projection_failure)?;
            value.state = new_state;
            value.refusal = refusal;
            put_request(&mut plan, *value).map_err(projection_failure)?;
            commit_maintenance(tx, plan, at, ended)?;
        } else {
            // Backfill waiting rows from before the fit index existed, using
            // the same bounded sweep and primary FIFO order as expiry.
            let indexed = if let Some(shape) = shape_id(tx, &fit_key(&value)?)? {
                let group = Collection::EphemeralShapeQueue {
                    project: value.project,
                    shape,
                };
                tx.get(&shape_key(group, Uuid::from_u128(value.sequence.into())))?
                    .is_some()
            } else {
                false
            };
            if !indexed {
                let mut plan = Plan::new(Applied::Empty);
                index_shape(&mut plan, tx, &value, true).map_err(projection_failure)?;
                commit_maintenance(tx, plan, at, ended)?;
            }
        }
    }
    state = queue(tx)?;
    state.sweep_after = after;
    tx.put(RecordKey::EphemeralQueue, Record::EphemeralQueue(state))
}

fn commit_maintenance(
    tx: &mut impl Transaction,
    plan: Plan,
    at: Timestamp,
    ended: &mut Vec<LeaseGeneration>,
) -> StorageResult<()> {
    ended.extend(plan.lease_generations);
    for (key, value) in plan.writes {
        tx.put(key, value)?;
    }
    for (subject, change) in plan.events {
        record_terminal(tx, subject, &change, at)?;
        tx.append_change(subject, change)?;
    }
    Ok(())
}

pub(in crate::apply) fn drop_project(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<()> {
    for (position, object) in history(reader, project)? {
        // As in `forget`, the entry names the request by client ID, so it
        // removes the record only while it is the generation the entry
        // recorded.
        if matches!(object_resource(reader, object)?,
            Some(Resource::Ephemeral(value)) if value.sequence == position_sequence(position))
        {
            plan.put(RecordKey::Subject(Subject::Object(object)), Record::Pruned);
        }
        plan.put(terminal_key(position), Record::Pruned);
    }
    let scope = EphemeralScope::Project { project };
    for key in [
        RecordKey::EphemeralHistory(project),
        RecordKey::EphemeralRefusals(project),
        RecordKey::EphemeralUsage(scope),
        RecordKey::EphemeralPolicy(scope),
        RecordKey::EphemeralService(scope),
    ] {
        plan.put(key, Record::Pruned);
    }
    Ok(())
}
