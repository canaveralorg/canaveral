use super::*;

/// Whether a hold was taken for this request, in this generation.
pub(super) fn triggered_by(trigger: &EphemeralPreemption, value: &EphemeralRequest) -> bool {
    matches!(trigger, EphemeralPreemption::HigherPriority { project, request_id, generation }
        if *project == value.project && *request_id == value.id && *generation == value.generation)
}

fn permits_priority_preemption(priority: Option<(Uuid, u8)>, victim: &EphemeralRequest) -> bool {
    priority.is_none_or(|(organisation, base)| {
        victim.project.organisation_id == organisation && victim.spec.priority < base
    })
}

/// What a preemption command finds for its trigger.
pub(super) enum Selection {
    /// The trigger fits without a hold, or no node can be freed for it.
    None,
    /// The trigger already holds this node.
    Held(Uuid, Box<Hold>),
    /// Hold this node and notify these leases.
    Take(Uuid, Vec<EphemeralRequest>),
}

pub(super) fn victims(
    reader: &impl Reader,
    at: Timestamp,
    trigger: &EphemeralPreemption,
) -> Decision<Selection> {
    let (placement, priority, target) = match trigger {
        EphemeralPreemption::HigherPriority {
            project,
            request_id,
            generation,
        } => {
            let value = live(reader, *project, *request_id, *generation)?;
            if value.state != EphemeralState::Waiting
                || at >= value.spec.queue_deadline
                || !organisation(reader, project.organisation_id)?
                    .is_some_and(|org| org.state == OrganisationState::Active)
                || load_scopes(reader, *project, queue(reader)?)?
                    .iter()
                    .any(|scope| !admission_fits(scope, &value))
            {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            (
                value.spec.placement(*project),
                Some((project.organisation_id, value.spec.priority)),
                None,
            )
        }
        EphemeralPreemption::Failover {
            node,
            request,
            workload_id,
            expected_revision,
        } => {
            mutation::current_node(reader, *node)?;
            if reader
                .get(&RecordKey::AssignmentNode(*workload_id))?
                .is_some()
            {
                return Err(ErrorCode::AssignmentAlreadyReserved.into());
            }
            request.validate()?;
            if !request.failover || request.bucket != Bucket::Permanent {
                return Err(ErrorCode::InvalidRequest.into());
            }
            // Recover the hold this trigger already took before checking the
            // revision a new hold needs. Destroying one of its victims moves
            // the revision, and a caller that lost the first response must
            // still learn the hold ID it needs to withdraw it.
            if let Some(hold) = active_hold(reader, node.node_id, at)?
                .filter(|hold| same_trigger(&hold.trigger, trigger))
            {
                return Ok(Selection::Held(node.node_id, Box::new(hold)));
            }
            mutation::expect_version(
                mutation::node_ledger(reader, node.node_id)?.revision,
                Some(*expected_revision),
            )?;
            (request.clone(), None, Some(node.node_id))
        }
    };
    let fits = |node: &Node, ledger: &CapacityLedger| {
        matches!(
            place(PlacementSnapshot {
                request: &placement,
                nodes: &[PlacementNode { node, ledger }],
                assignment_reserved: false
            }),
            PlacementDecision::Place { .. }
        )
    };
    // Nodes without a hold in force, and whether a new hold may be written
    // there. A hold past its expiry no longer reserves its node, so the
    // trigger may fit there without a hold, but its row stays until the
    // sweep restores its notices, so no new hold may overwrite it.
    let mut available = Vec::new();
    for (node, ledger) in nodes(reader)? {
        let holdable = match stored_hold(reader, node.id)? {
            None => true,
            Some(hold) if at < hold.expires_at => {
                if same_trigger(&hold.trigger, trigger) {
                    return Ok(Selection::Held(node.id, Box::new(hold)));
                }
                continue;
            }
            Some(_) => false,
        };
        available.push((node, ledger, holdable));
    }
    let nodes = available;
    if nodes
        .iter()
        .filter(|(node, _, _)| target.is_none_or(|id| id == node.id))
        .any(|(node, ledger, _)| fits(node, ledger))
    {
        return Ok(Selection::None);
    }
    let mut best: Option<(Uuid, Vec<EphemeralRequest>)> = None;
    let mut trials = 0;
    for (node, mut ledger, _) in nodes
        .into_iter()
        .filter(|(node, _, holdable)| *holdable && target.is_none_or(|id| id == node.id))
    {
        let mut candidates = Vec::new();
        let assignments = ledger.reservations.keys().copied().collect::<Vec<_>>();
        for id in assignments {
            let Some(value) = assigned(reader, id)? else {
                continue;
            };
            let lease = value.lease.ok_or(StoreError::Corrupt)?;
            if lease.deadline <= at
                || matches!(
                    value.state,
                    EphemeralState::PreemptionNotice
                        | EphemeralState::Preempted
                        | EphemeralState::Released
                        | EphemeralState::Expired
                )
            {
                ledger.reservations.remove(&id);
            } else if value.state.running()
                && lease.deadline > at
                && value.spec.preemptible
                && permits_priority_preemption(priority, &value)
            {
                candidates.push((value.spec.priority, id, value));
            }
        }
        if fits(&node, &ledger) {
            return Ok(Selection::Take(node.id, Vec::new()));
        }
        // Placement is monotone as reservations are removed. Check whether
        // any subset can fit before enumerating subsets of this node.
        let mut empty = ledger.clone();
        for (_, id, _) in &candidates {
            empty.reservations.remove(id);
        }
        if !fits(&node, &empty) {
            continue;
        }
        let max_count = best
            .as_ref()
            .map_or(candidates.len(), |(_, set)| set.len().min(candidates.len()));
        for count in 1..=max_count {
            let mut indices = (0..count).collect::<Vec<_>>();
            let mut found = false;
            loop {
                trials += 1;
                // Exact subset selection is combinatorial. Refuse the whole
                // command if we cannot establish the minimum within budget.
                if trials > 16_384 {
                    return Err(ErrorCode::Unavailable.into());
                }
                let mut trial = ledger.clone();
                for &index in &indices {
                    trial.reservations.remove(&candidates[index].1);
                }
                if fits(&node, &trial) {
                    let mut set = indices
                        .iter()
                        .map(|&index| candidates[index].2.clone())
                        .collect::<Vec<_>>();
                    set.sort_unstable_by_key(|value| {
                        (
                            value.spec.priority,
                            value.lease.expect("candidate lease").id,
                        )
                    });
                    if best.as_ref().is_none_or(|(old_node, old)| {
                        victim_rank(node.id, &set) < victim_rank(*old_node, old)
                    }) {
                        best = Some((node.id, set));
                    }
                    found = true;
                }
                let Some(i) = (0..count)
                    .rev()
                    .find(|&i| indices[i] < candidates.len() - count + i)
                else {
                    break;
                };
                indices[i] += 1;
                for j in i + 1..count {
                    indices[j] = indices[j - 1] + 1;
                }
            }
            if found {
                break;
            }
        }
    }
    Ok(best.map_or(Selection::None, |(node, set)| Selection::Take(node, set)))
}

type VictimRank = (usize, [u64; 4], Vec<(u8, Uuid)>, Uuid);

fn victim_rank(node: Uuid, set: &[EphemeralRequest]) -> VictimRank {
    let resources = set.iter().fold(Resources::default(), |total, value| {
        total.add(value.spec.resources)
    });
    (
        set.len(),
        [
            resources.cpu_millicores,
            resources.memory_bytes,
            resources.disk_bytes,
            resources.gpu_memory_bytes,
        ],
        set.iter()
            .map(|value| {
                (
                    value.spec.priority,
                    value.lease.expect("candidate lease").id,
                )
            })
            .collect(),
        node,
    )
}

pub(super) fn withdraw_request_hold(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &EphemeralRequest,
    at: Timestamp,
) -> Decision<()> {
    let key = RecordKey::EphemeralTrigger(request_object(value.project, value.id));
    let reference = match reader.get(&key)? {
        None => return Ok(()),
        Some(Record::EphemeralHoldRef(reference)) => reference,
        _ => return Err(StoreError::Corrupt.into()),
    };
    match resolve_hold(reader, reference, at)? {
        // Clearing the hold also removes this index entry.
        Some(hold) if triggered_by(&hold.trigger, value) => {
            withdraw_hold(plan, reader, reference.node, hold)
        }
        // The entry names a hold that has gone, one past its expiry that the
        // sweep will clear and whose notices it will restore, or one an
        // earlier generation took. It must not act on this request; drop the
        // entry alone.
        _ => {
            plan.put(key, Record::Pruned);
            Ok(())
        }
    }
}
