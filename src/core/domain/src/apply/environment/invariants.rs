use super::cleanup::{position_sequence, terminal_key};
use super::*;
use std::collections::BTreeMap;

/// Checks every index and back-reference in the ephemeral state against the
/// records it names, in both directions. Domain tests, and the in-memory
/// store in test and fixture builds, run it after every applied command and
/// fixture clock step. Each reference
/// that names a request, hold or lease by an identifier that can be reused
/// must resolve to the same generation, lease or hold it was written for.
#[cfg(any(test, feature = "testing"))]
pub(in crate::apply) fn check_invariants(
    tx: &crate::store::MemoryTransaction,
) -> Result<(), String> {
    use std::collections::BTreeSet;
    let fail = |what: String| Err::<(), String>(what);
    let at = maintenance::clock(tx).map_err(|e| format!("{e:?}"))?.at;
    lease_key::check_invariants(tx)?;
    let get = |key: &RecordKey| tx.get(key).map_err(|e| format!("{e:?}"));
    let stored = |object: Object| -> Result<Option<EphemeralRequest>, String> {
        match object_resource(tx, object).map_err(|e| format!("{e:?}"))? {
            Some(Resource::Ephemeral(value)) => Ok(Some(*value)),
            Some(other) => Err(format!("{object:?} holds {other:?}")),
            None => Ok(None),
        }
    };
    let mut requests = Vec::new();
    let mut holds = Vec::new();
    let mut triggers = Vec::new();
    let mut deadlines = Vec::new();
    let mut assignments = Vec::new();
    let mut waiting_rows = BTreeSet::new();
    let mut members = Vec::new();
    let mut histories = Vec::new();
    let mut terminals = Vec::new();
    let mut priorities = Vec::new();
    let mut ranks = Vec::new();
    let mut usages = BTreeMap::new();
    for (key, row) in tx.rows() {
        match (key, row) {
            (RecordKey::Subject(Subject::Object(object)), row) => match object.collection {
                Collection::Ephemeral { .. } => {
                    if let Record::Resource(Resource::Ephemeral(value)) = row {
                        requests.push((*object, (**value).clone()));
                    }
                }
                Collection::EphemeralHoldDeadline => deadlines.push((*object, row.clone())),
                Collection::EphemeralWaiting => {
                    let Record::Resource(Resource::Ephemeral(copy)) = row else {
                        return fail(format!("waiting row {object:?} holds {row:?}"));
                    };
                    let current = stored(request_object(copy.project, copy.id))?;
                    if current.as_ref() != Some(&**copy)
                        || copy.sequence != object.id.as_u128() as u64
                    {
                        return fail(format!("waiting row {object:?} is not its request"));
                    }
                    let priority = priority_key(copy.project, copy.spec.priority, copy.sequence);
                    if get(&priority)? != Some(row.clone()) {
                        return fail(format!(
                            "waiting row {object:?} has no matching priority row"
                        ));
                    }
                    waiting_rows.insert(copy.sequence);
                }
                Collection::EphemeralShapeQueue { .. } => members.push((*object, row.clone())),
                Collection::EphemeralTerminal => terminals.push((*object, row.clone())),
                Collection::EphemeralPriority { .. } => priorities.push((*object, row.clone())),
                Collection::EphemeralRank { .. } => ranks.push((key.clone(), *object, row.clone())),
                _ => {}
            },
            (RecordKey::EphemeralHold(node), Record::EphemeralHold(hold)) => {
                holds.push((*node, hold.clone()));
            }
            (RecordKey::EphemeralHold(_), row) => return fail(format!("hold row {row:?}")),
            (RecordKey::EphemeralTrigger(object), row) => triggers.push((*object, row.clone())),
            (RecordKey::EphemeralAssignment(lease_id), row) => {
                assignments.push((*lease_id, row.clone()));
            }
            (RecordKey::EphemeralHistory(project), Record::EphemeralHistory(entries)) => {
                histories.push((*project, entries.clone()));
            }
            (RecordKey::EphemeralUsage(scope), Record::EphemeralUsage(usage)) => {
                usages.insert(*scope, u64::from(usage.waiting.count));
            }
            _ => {}
        }
    }

    // Holds and the two indexes that name them.
    let mut noticed_by = BTreeMap::<(Object, u64, Uuid, Uuid), usize>::new();
    for (node, hold) in &holds {
        let reference = Record::EphemeralHoldRef(HoldRef::of(*node, hold));
        if hold.deadline_key.collection != Collection::EphemeralHoldDeadline
            || get(&RecordKey::Subject(Subject::Object(hold.deadline_key)))? != Some(reference)
            || (hold.id().as_u128() >> 64) as u64 != hold.expires_at
        {
            return fail(format!("hold on {node} has no matching deadline row"));
        }
        let mut seen = BTreeSet::new();
        for victim in &hold.victims {
            if !seen.insert(victim.object) {
                return fail(format!("hold on {node} names {:?} twice", victim.object));
            }
            if noticed(tx, hold.id(), victim)
                .map_err(|e| format!("{e:?}"))?
                .is_some()
            {
                *noticed_by
                    .entry((victim.object, victim.generation, victim.lease_id, hold.id()))
                    .or_default() += 1;
            }
            // Only withdrawing the hold returns a victim to work, and that
            // removes the hold in the same command.
            if stored(victim.object)?.is_some_and(|value| {
                value.generation == victim.generation
                    && value.lease.is_some_and(|lease| lease.id == victim.lease_id)
                    && matches!(
                        value.state,
                        EphemeralState::Admitted | EphemeralState::Ready
                    )
            }) {
                return fail(format!(
                    "hold on {node} still names restored {:?}",
                    victim.object
                ));
            }
        }
        if let EphemeralPreemption::HigherPriority {
            project,
            request_id,
            generation,
        } = hold.trigger
        {
            // A hold still in force reserves its node for one waiting
            // generation, and the trigger index names it.
            if at < hold.expires_at {
                let object = request_object(project, request_id);
                if !stored(object)?.is_some_and(|value| {
                    value.generation == generation && value.state == EphemeralState::Waiting
                }) {
                    return fail(format!("live hold on {node} outlived its waiting trigger"));
                }
                if get(&RecordKey::EphemeralTrigger(object))?
                    != Some(Record::EphemeralHoldRef(HoldRef::of(*node, hold)))
                {
                    return fail(format!(
                        "live hold on {node} is missing from the trigger index"
                    ));
                }
            }
        }
    }
    for (row, record) in &deadlines {
        let Record::EphemeralHoldRef(reference) = record else {
            return fail(format!("deadline row {row:?} holds {record:?}"));
        };
        let hold = resolve_stored_hold(tx, *reference).map_err(|e| format!("{e:?}"))?;
        if reference.hold != row.id || hold.is_none() {
            return fail(format!("deadline row {row:?} names no recorded hold"));
        }
    }
    for (object, record) in &triggers {
        let Record::EphemeralHoldRef(reference) = record else {
            return fail(format!("trigger row {object:?} holds {record:?}"));
        };
        let hold = resolve_stored_hold(tx, *reference).map_err(|e| format!("{e:?}"))?;
        if !hold.is_some_and(|hold| {
            matches!(hold.trigger,
            EphemeralPreemption::HigherPriority { project, request_id, .. }
                if request_object(project, request_id) == *object)
        }) {
            return fail(format!("trigger row {object:?} names another or no hold"));
        }
    }

    // Requests against the notice, assignment and waiting indexes.
    let mut waiting = 0;
    let mut waiting_in = BTreeMap::<EphemeralScope, u64>::new();
    for (object, value) in &requests {
        let lease = value.lease;
        if value.state == EphemeralState::PreemptionNotice {
            let lease = lease.ok_or("notice without a lease")?;
            // The notice names the hold that issued it, that hold is the one
            // recorded on the lease's node, and it lists this lease.
            let Some(hold) = lease.notice_hold else {
                return fail(format!("{object:?} is under notice from no hold"));
            };
            let reference = HoldRef {
                node: lease.node.node_id,
                hold,
            };
            if resolve_stored_hold(tx, reference)
                .map_err(|e| format!("{e:?}"))?
                .is_none()
                || noticed_by.get(&(*object, value.generation, lease.id, hold)) != Some(&1)
                || lease.notice_from.is_none()
                || lease.notice_deadline.is_none()
            {
                return fail(format!(
                    "{object:?} is under notice without exactly one current hold"
                ));
            }
        }
        if matches!(
            value.state,
            EphemeralState::Admitted | EphemeralState::Ready
        ) && lease.is_some_and(|lease| {
            lease.notice_hold.is_some()
                || lease.notice_deadline.is_some()
                || lease.notice_from.is_some()
        }) {
            return fail(format!("{object:?} is running with a leftover notice"));
        }
        if let Some(lease) = lease.filter(|_| value.state != EphemeralState::Destroyed) {
            if get(&RecordKey::EphemeralAssignment(lease.id))?
                != Some(Record::EphemeralObject(*object))
            {
                return fail(format!(
                    "{object:?} holds lease {} without its index",
                    lease.id
                ));
            }
        }
        if value.state == EphemeralState::Waiting {
            waiting += 1;
            for scope in EphemeralScope::for_project(value.project) {
                *waiting_in.entry(scope).or_default() += 1;
            }
            if !waiting_rows.contains(&value.sequence) {
                return fail(format!("{object:?} waits without its waiting row"));
            }
        }
    }
    if waiting != waiting_rows.len()
        || queue(tx).map_err(|e| format!("{e:?}"))?.waiting != waiting as u64
    {
        return fail(format!(
            "{waiting} waiting requests, {} rows",
            waiting_rows.len()
        ));
    }
    for (lease_id, record) in &assignments {
        let Record::EphemeralObject(object) = record else {
            return fail(format!("assignment {lease_id} holds {record:?}"));
        };
        if !stored(*object)?.is_some_and(|value| {
            value.state != EphemeralState::Destroyed
                && value.lease.is_some_and(|lease| lease.id == *lease_id)
        }) {
            return fail(format!("assignment {lease_id} names another lease"));
        }
    }
    for (row, record) in &members {
        let Record::Resource(Resource::Ephemeral(copy)) = record else {
            return fail(format!("fit member {row:?} holds {record:?}"));
        };
        if !stored(request_object(copy.project, copy.id))?.is_some_and(|value| {
            value.generation == copy.generation
                && value.sequence == copy.sequence
                && value.state == EphemeralState::Waiting
        }) {
            return fail(format!("fit member {row:?} is not a waiting request"));
        }
    }
    // Each priority row is the copy of a live waiting request, in the
    // generation and sequence it was written for, filed under its own
    // project and priority. With the waiting-row check above this makes the
    // two indexes the same set.
    for (row, record) in &priorities {
        let Collection::EphemeralPriority { project, priority } = row.collection else {
            return fail(format!("priority row {row:?} in another collection"));
        };
        let Record::Resource(Resource::Ephemeral(copy)) = record else {
            return fail(format!("priority row {row:?} holds {record:?}"));
        };
        if copy.project != project
            || copy.spec.priority != priority
            || copy.sequence != row.id.as_u128() as u64
            || !waiting_rows.contains(&copy.sequence)
            || stored(request_object(copy.project, copy.id))?.as_ref() != Some(&**copy)
            || copy.state != EphemeralState::Waiting
        {
            return fail(format!(
                "priority row {row:?} is not a live waiting request"
            ));
        }
    }
    if priorities.len() != waiting_rows.len() {
        return fail(format!(
            "{} priority rows, {} waiting rows",
            priorities.len(),
            waiting_rows.len()
        ));
    }
    // A scope is ranked exactly while it has waiting requests, under the key
    // its service record gives, and its waiting usage counts those requests.
    let mut ranked = BTreeSet::new();
    for (key, row, record) in &ranks {
        let Record::EphemeralRank(scope) = record else {
            return fail(format!("rank row {row:?} holds {record:?}"));
        };
        let service = service(tx, *scope).map_err(|e| format!("{e:?}"))?;
        if service
            .and_then(|service| rank_key(*scope, service))
            .as_ref()
            != Some(key)
            || waiting_in.get(scope).copied().unwrap_or(0) == 0
            || !ranked.insert(*scope)
        {
            return fail(format!("rank row {row:?} names {scope:?} out of turn"));
        }
    }
    for (scope, count) in &waiting_in {
        if !ranked.contains(scope) || usages.get(scope) != Some(count) {
            return fail(format!(
                "{scope:?} has {count} waiting requests without its rank or usage"
            ));
        }
    }
    for (scope, count) in &usages {
        if *count != waiting_in.get(scope).copied().unwrap_or(0) {
            return fail(format!(
                "{scope:?} charges {count} waiting requests that do not wait"
            ));
        }
    }

    // Terminal history and its ordered index.
    let mut recorded = BTreeSet::new();
    for (project, entries) in &histories {
        for (position, object) in entries {
            if object.collection != (Collection::Ephemeral { project: *project })
                || get(&terminal_key(*position))? != Some(Record::EphemeralObject(*object))
                || !stored(*object)?
                    .is_some_and(|value| value.sequence == position_sequence(*position))
            {
                return fail(format!(
                    "history entry {position} does not name its request"
                ));
            }
            recorded.insert(*position);
        }
    }
    for (row, _) in &terminals {
        if !recorded.contains(&row.id) {
            return fail(format!("terminal row {row:?} is missing from its history"));
        }
    }
    Ok(())
}
