use super::*;
use std::collections::BTreeMap;

const HOLD_SECONDS: u64 = 60;
const REFUSALS_PER_MINUTE: u16 = 128;

pub(super) fn request(
    reader: &impl Reader,
    project: ProjectScope,
    request_id: Uuid,
) -> Decision<EphemeralRequest> {
    match required(reader, request_object(project, request_id))? {
        Resource::Ephemeral(value) => Ok(*value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// The request in the named generation. Another generation under the same
/// client ID is a different request, which this command must leave alone.
pub(super) fn live(
    reader: &impl Reader,
    project: ProjectScope,
    request_id: Uuid,
    generation: u64,
) -> Decision<EphemeralRequest> {
    let value = request(reader, project, request_id)?;
    if value.generation != generation {
        return Err(ErrorCode::EphemeralTransition.into());
    }
    Ok(value)
}

fn next_generation(plan: &mut Plan, reader: &impl Reader, project: ProjectScope) -> Decision<u64> {
    let key = RecordKey::EphemeralGeneration(project);
    let last = match reader.get(&key)? {
        None => 0,
        Some(Record::EphemeralGeneration(last)) => last,
        _ => return Err(StoreError::Corrupt.into()),
    };
    let next = last.checked_add(1).ok_or(StoreError::Corrupt)?;
    plan.put(key, Record::EphemeralGeneration(next));
    Ok(next)
}

pub(super) fn put_request(plan: &mut Plan, request: EphemeralRequest) -> Decision<()> {
    let mut request = request;
    request.version = request.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    let object = request_object(request.project, request.id);
    if request.state != EphemeralState::Waiting && !request.state.running() {
        plan.lease_generation(LeaseGeneration::Ended { object });
    }
    let subject = Subject::Object(object);
    let resource = Resource::Ephemeral(Box::new(request));
    plan.outcome = Applied::Resource(resource.clone());
    if let Resource::Ephemeral(value) = &resource {
        if value.state == EphemeralState::Waiting {
            plan.put(
                waiting_key(value.sequence),
                Record::Resource(resource.clone()),
            );
            plan.put(
                priority_key(value.project, value.spec.priority, value.sequence),
                Record::Resource(resource.clone()),
            );
        }
    }
    plan.upsert(subject, resource);
    Ok(())
}

pub(in crate::apply) fn internal_command(mutation: &Mutation) -> bool {
    matches!(
        mutation,
        Mutation::AdmitEphemeral { .. }
            | Mutation::ReadyEphemeral { .. }
            | Mutation::FailEphemeral { .. }
            | Mutation::ExpireEphemeral { .. }
            | Mutation::NoticeEphemeralPreemption { .. }
            | Mutation::CancelEphemeralPreemption { .. }
            | Mutation::FinishEphemeralPreemption { .. }
            | Mutation::DestroyEphemeral { .. }
    )
}

/// Checks who may send a lifecycle command, before its receipt is read.
/// Nothing here reads the request, so a retried command whose request has
/// since been forgotten still reaches its receipt.
pub(in crate::apply) fn guard(
    reader: &impl Reader,
    identity: Identity,
    mutation: &Mutation,
) -> Decision<()> {
    match *mutation {
        Mutation::ReadyEphemeral { .. }
        | Mutation::DestroyEphemeral { .. }
        | Mutation::FailEphemeral { .. } => {
            let Identity::Node(actor) = identity else {
                return Err(ErrorCode::Unauthenticated.into());
            };
            let node = mutation::current_node(reader, actor)?;
            if node.cluster.state != NodeState::Active {
                return Err(ErrorCode::Forbidden.into());
            }
            Ok(())
        }
        _ if internal_command(mutation) => scheduler_control(reader, identity),
        _ => Ok(()),
    }
}

/// Runs after the receipt lookup and before the command is prepared: a host
/// acts only on the lease assigned to it, in the generation it names.
pub(in crate::apply) fn bind(
    reader: &impl Reader,
    identity: Identity,
    mutation: &Mutation,
) -> Decision<()> {
    match *mutation {
        Mutation::ReadyEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        }
        | Mutation::DestroyEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        }
        | Mutation::FailEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        } => {
            let Identity::Node(actor) = identity else {
                return Err(ErrorCode::Unauthenticated.into());
            };
            let value = request(reader, project, request_id)?;
            if value.generation != generation
                || !value
                    .lease
                    .is_some_and(|lease| lease.node == actor && lease.id == lease_id)
            {
                return Err(ErrorCode::NotFound.into());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Held quota returned by one command. Each scope's usage row is read once
/// and written once by [`Self::write`], however many leases the command ends,
/// so fencing a node is linear in its leases: a command that ends L leases
/// across S scopes reads and writes S usage rows, not 2L.
#[derive(Default)]
pub(in crate::apply) struct HeldReturn(BTreeMap<EphemeralScope, EphemeralUsage>);

impl HeldReturn {
    fn free(
        &mut self,
        plan: &mut Plan,
        reader: &impl Reader,
        value: &EphemeralRequest,
        lease_id: Uuid,
    ) -> Decision<()> {
        for scope in EphemeralScope::for_project(value.project) {
            let current = match self.0.entry(scope) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(usage(reader, scope)?)
                }
            };
            current.held = current
                .held
                .remove(value.spec.resources)
                .ok_or(StoreError::Corrupt)?;
        }
        plan.put(RecordKey::EphemeralAssignment(lease_id), Record::Pruned);
        Ok(())
    }

    pub(in crate::apply) fn write(self, plan: &mut Plan) {
        for (scope, usage) in self.0 {
            plan.put(
                RecordKey::EphemeralUsage(scope),
                Record::EphemeralUsage(usage),
            );
        }
    }
}

/// The live request that holds `lease_id`. The assignment index names the
/// request by client ID, so the request found there must still carry this
/// lease: a later generation under the same ID never answers for it. The
/// entry is removed when the lease's capacity returns, so a mismatch is
/// corruption.
pub(super) fn assigned(reader: &impl Reader, lease_id: Uuid) -> Decision<Option<EphemeralRequest>> {
    let object = match reader.get(&RecordKey::EphemeralAssignment(lease_id))? {
        None => return Ok(None),
        Some(Record::EphemeralObject(object)) => object,
        _ => return Err(StoreError::Corrupt.into()),
    };
    match object_resource(reader, object)? {
        Some(Resource::Ephemeral(value))
            if value.state != EphemeralState::Destroyed
                && value.lease.is_some_and(|lease| lease.id == lease_id) =>
        {
            Ok(Some(*value))
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(in crate::apply) fn fence_lease(
    plan: &mut Plan,
    returned: &mut HeldReturn,
    reader: &impl Reader,
    workload_id: Uuid,
    node: NodeActor,
) -> Decision<()> {
    let Some(mut value) = assigned(reader, workload_id)? else {
        return Ok(());
    };
    let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
    if lease.node != node {
        return Err(StoreError::Corrupt.into());
    }
    lease.fenced = true;
    lease.ended_as = Some(lease.ended_as.unwrap_or(EphemeralState::Expired));
    value.state = EphemeralState::Destroyed;
    returned.free(plan, reader, &value, workload_id)?;
    let outcome = plan.outcome.clone();
    put_request(plan, value)?;
    plan.outcome = outcome;
    Ok(())
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let at = command.at;
    let mut plan = Plan::new(Applied::Empty);
    match &command.mutation {
        Mutation::SetEphemeralCeiling {
            organisation_id,
            policy,
        } => {
            ceiling(reader, *organisation_id)?;
            if !policy.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let scope = EphemeralScope::Organisation {
                organisation_id: *organisation_id,
            };
            plan.outcome = policy_impact(reader, scope, policy)?;
            plan.put(
                RecordKey::EphemeralCeiling(*organisation_id),
                Record::EphemeralPolicy(policy.clone()),
            );
        }
        Mutation::SetEphemeralPolicy {
            scope,
            policy: replacement,
        } => {
            let policy = replacement;
            existing_scope(reader, *scope)?;
            if !policy.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let parent = match *scope {
                EphemeralScope::Organisation { organisation_id } => {
                    ceiling(reader, organisation_id)?
                }
                EphemeralScope::Project { project } => self::policy(
                    reader,
                    EphemeralScope::Organisation {
                        organisation_id: project.organisation_id,
                    },
                )?,
            };
            if policy.narrowed(&parent) != *policy {
                return Err(ErrorCode::EphemeralPolicyDenied.into());
            }
            plan.outcome = policy_impact(reader, *scope, policy)?;
            plan.put(
                RecordKey::EphemeralPolicy(*scope),
                Record::EphemeralPolicy(policy.clone()),
            );
        }
        Mutation::SubmitEphemeral {
            project,
            request_id,
            spec,
        } => {
            existing_scope(reader, EphemeralScope::Project { project: *project })?;
            let object = request_object(*project, *request_id);
            if let Some(Resource::Ephemeral(value)) = object_resource(reader, object)? {
                if value.spec != *spec {
                    return Err(ErrorCode::EphemeralIntentConflict.into());
                }
                return Ok(Plan::new(Applied::Resource(Resource::Ephemeral(value))));
            }
            spec.validate(*project)?;
            let mut queue = queue(reader)?;
            let scopes = load_scopes(reader, *project, queue)?;
            let refusal = if scopes.iter().any(|scope| {
                !scope.policy.permits(spec)
                    || exceeds_queue_limit(spec.queue_deadline, at, &scope.policy)
            }) {
                Some(ErrorCode::EphemeralPolicyDenied)
            } else if scopes.iter().any(|scope| {
                !scope
                    .usage
                    .waiting
                    .add(spec.resources)
                    .fits(scope.policy.waiting)
                    || !EphemeralCapacity::default()
                        .add(spec.resources)
                        .fits(scope.policy.held)
            }) {
                Some(ErrorCode::EphemeralQuota)
            } else if at < spec.queue_deadline && !ever_fits(reader, &spec.placement(*project))? {
                Some(ErrorCode::EphemeralUnsatisfiable)
            } else {
                None
            };
            let state = if refusal.is_some() {
                charge_refusal(&mut plan, reader, *project, at)?;
                EphemeralState::Refused
            } else if at >= spec.queue_deadline {
                EphemeralState::DeadlinePassed
            } else {
                EphemeralState::Waiting
            };
            let value = EphemeralRequest {
                project: *project,
                id: *request_id,
                generation: next_generation(&mut plan, reader, *project)?,
                spec: spec.clone(),
                created_at: at,
                version: 0,
                state,
                refusal,
                lease: None,
                sequence: queue.sequence,
                submitted_turn: scopes[1].service.turns,
            };
            queue.sequence = queue.sequence.checked_add(1).ok_or(StoreError::Corrupt)?;
            if state == EphemeralState::Waiting {
                plan.lease_generation(LeaseGeneration::Started {
                    object,
                    generation: value.generation,
                });
                index_shape(&mut plan, reader, &value, true)?;
                queue.waiting = queue.waiting.checked_add(1).ok_or(StoreError::Corrupt)?;
                for (key, scope) in EphemeralScope::for_project(*project)
                    .into_iter()
                    .zip(scopes)
                {
                    let mut usage = scope.usage;
                    usage.waiting = usage.waiting.add(spec.resources);
                    plan.put(
                        RecordKey::EphemeralUsage(key),
                        Record::EphemeralUsage(usage),
                    );
                    if usage.waiting.count == 1 {
                        let mut service = scope.service;
                        service.active = Some(value.sequence);
                        if let Some(rank) = rank_key(key, service) {
                            plan.put(rank, Record::EphemeralRank(key));
                        }
                        plan.put(
                            RecordKey::EphemeralService(key),
                            Record::EphemeralService(service),
                        );
                    }
                }
            }
            plan.put(RecordKey::EphemeralQueue, Record::EphemeralQueue(queue));
            put_request(&mut plan, value)?;
        }
        Mutation::AdmitEphemeral { expected, lease_id } => {
            if choose(reader, at)? != Some(*expected) {
                return Err(ErrorCode::EphemeralAdmissionChanged.into());
            }
            let mut value = live(
                reader,
                expected.project,
                expected.request_id,
                expected.generation,
            )?;
            let queue = queue(reader)?;
            let max_lifetime = load_scopes(reader, expected.project, queue)?
                .into_iter()
                .map(|scope| scope.policy.max_lifetime_seconds)
                .min()
                .expect("two scopes");
            let lease = EphemeralLease {
                id: *lease_id,
                node: expected.node,
                admitted_at: at,
                deadline: issuer_deadline(at, value.spec.duration_seconds.into())
                    .ok_or(ErrorCode::InvalidRequest)?,
                max_deadline: issuer_deadline(at, max_lifetime.into())
                    .ok_or(ErrorCode::InvalidRequest)?,
                notice_deadline: None,
                notice_from: None,
                notice_hold: None,
                ended_as: None,
                fenced: false,
            };
            plan = mutation::ephemeral_assign(
                reader,
                &Holds,
                identity,
                command,
                expected,
                *lease_id,
                value.spec.placement(value.project),
            )?;
            remove_waiting(&mut plan, reader, &value, queue, true)?;
            value.state = EphemeralState::Admitted;
            value.lease = Some(lease);
            plan.put(
                RecordKey::EphemeralAssignment(*lease_id),
                Record::EphemeralObject(request_object(value.project, value.id)),
            );
            put_request(&mut plan, value)?;
        }
        Mutation::CancelEphemeral {
            project,
            request_id,
            generation,
        }
        | Mutation::ExpireEphemeral {
            project,
            request_id,
            generation,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            let cancel = matches!(command.mutation, Mutation::CancelEphemeral { .. });
            let lapsed = at >= value.spec.queue_deadline;
            if value.state == EphemeralState::Waiting && (cancel || lapsed) {
                remove_waiting(&mut plan, reader, &value, queue(reader)?, false)?;
                withdraw_request_hold(&mut plan, reader, &value, at)?;
                // The deadline wins: a cancellation applied at or after the
                // queue deadline records the deadline, as the sweep would.
                value.state = if lapsed {
                    EphemeralState::DeadlinePassed
                } else {
                    EphemeralState::Cancelled
                };
            } else if !cancel && value.state.running() && lease_lapsed(&value, at)? {
                end(&mut value, EphemeralState::Expired)?;
            } else {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            put_request(&mut plan, value)?;
        }
        Mutation::ReadyEphemeral {
            project,
            request_id,
            generation,
            ..
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            if value.state != EphemeralState::Admitted
                || value.lease.is_none_or(|lease| at >= lease.deadline)
            {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            value.state = EphemeralState::Ready;
            put_request(&mut plan, value)?;
        }
        Mutation::RenewEphemeral {
            project,
            request_id,
            generation,
            deadline,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            if !matches!(
                value.state,
                EphemeralState::Admitted | EphemeralState::Ready
            ) {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
            if at >= lease.deadline || *deadline <= lease.deadline {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let scopes = load_scopes(reader, *project, queue(reader)?)?;
            if scopes.iter().any(|scope| {
                !scope.held_total.fits(scope.policy.held) || !scope.policy.permits(&value.spec)
            }) {
                return Err(ErrorCode::EphemeralPolicyDenied.into());
            }
            let max_lifetime = scopes
                .into_iter()
                .map(|scope| scope.policy.max_lifetime_seconds)
                .min()
                .expect("two scopes");
            if *deadline
                > lease.max_deadline.min(
                    issuer_deadline(lease.admitted_at, max_lifetime.into())
                        .unwrap_or(Timestamp::MAX),
                )
            {
                return Err(ErrorCode::EphemeralPolicyDenied.into());
            }
            lease.deadline = *deadline;
            put_request(&mut plan, value)?;
        }
        Mutation::ReleaseEphemeral {
            project,
            request_id,
            generation,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            if !value.state.running() {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let ended = ending(&value, at, EphemeralState::Released)?;
            end(&mut value, ended)?;
            put_request(&mut plan, value)?;
        }
        Mutation::CancelEphemeralPreemption {
            node,
            workload_id,
            hold_id,
        } => {
            mutation::current_node(reader, *node)?;
            let reference = HoldRef {
                node: node.node_id,
                hold: *hold_id,
            };
            // A hold that has gone, whether withdrawn, consumed, swept or
            // past its expiry awaiting the sweep, leaves nothing to cancel;
            // the sweep restores an expired hold's notices. A later hold on
            // the node, even for the same workload, has another ID and is
            // left alone.
            if let Some(hold) = resolve_hold(reader, reference, at)? {
                if !matches!(hold.trigger, EphemeralPreemption::Failover { workload_id: pending, .. } if pending == *workload_id)
                {
                    return Err(ErrorCode::NotFound.into());
                }
                withdraw_hold(&mut plan, reader, node.node_id, hold)?;
            }
            plan.outcome = Applied::Empty;
        }
        Mutation::FinishEphemeralPreemption {
            project,
            request_id,
            generation,
            lease_id,
            hold_id,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            // The notice must be the one this hold issued: a lease that was
            // restored and noticed again by a later hold keeps its ID and
            // generation, so only the hold ID tells the notices apart.
            let Some(lease) = value.lease.filter(|lease| {
                value.state == EphemeralState::PreemptionNotice
                    && lease.id == *lease_id
                    && lease.notice_hold == Some(*hold_id)
                    && lease.notice_deadline.is_some_and(|deadline| at >= deadline)
            }) else {
                return Err(ErrorCode::EphemeralTransition.into());
            };
            // The hold must still be in force. Once its expiry passes, the
            // sweep restores the notice even if it has not reached the hold
            // yet, so a delayed finish must not end the lease first.
            let reference = HoldRef {
                node: lease.node.node_id,
                hold: *hold_id,
            };
            if resolve_hold(reader, reference, at)?.is_none() {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let ended = ending(&value, at, EphemeralState::Preempted)?;
            end(&mut value, ended)?;
            put_request(&mut plan, value)?;
        }
        Mutation::DestroyEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        }
        | Mutation::FailEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            if matches!(command.mutation, Mutation::FailEphemeral { .. }) && value.state.running() {
                let ended = ending(&value, at, EphemeralState::Failed)?;
                end(&mut value, ended)?;
            } else if !matches!(
                value.state,
                EphemeralState::Released | EphemeralState::Expired | EphemeralState::Preempted
            ) {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let lease = value.lease.ok_or(StoreError::Corrupt)?;
            plan = mutation::ephemeral_unassign(reader, lease.node, *lease_id, at)?;
            let mut returned = HeldReturn::default();
            returned.free(&mut plan, reader, &value, *lease_id)?;
            returned.write(&mut plan);
            value.state = EphemeralState::Destroyed;
            put_request(&mut plan, value)?;
        }
        Mutation::NoticeEphemeralPreemption { trigger } => {
            let (node, selected) = match victims(reader, at, trigger)? {
                Selection::None => return Ok(Plan::new(Applied::EphemeralHold(None))),
                // A retry under a new operation ID finds the hold the first
                // attempt took and returns it, so control learns its ID.
                Selection::Held(node, hold) => {
                    let notices = current_notices(reader, &hold)?;
                    return Ok(Plan::new(grant(node, &hold, notices)));
                }
                Selection::Take(node, selected) => (node, selected),
            };
            let mut leases = Vec::new();
            let taken = {
                let mut expires_at =
                    issuer_deadline(at, HOLD_SECONDS).ok_or(ErrorCode::InvalidRequest)?;
                if let EphemeralPreemption::HigherPriority {
                    project,
                    request_id,
                    generation,
                } = trigger
                {
                    expires_at = expires_at.min(
                        live(reader, *project, *request_id, *generation)?
                            .spec
                            .queue_deadline,
                    );
                }
                let mut queue = queue(reader)?;
                let position = (u128::from(expires_at) << 64) | u128::from(queue.sequence);
                queue.sequence = queue.sequence.checked_add(1).ok_or(StoreError::Corrupt)?;
                plan.put(RecordKey::EphemeralQueue, Record::EphemeralQueue(queue));
                let hold = Hold {
                    trigger: trigger.clone(),
                    expires_at,
                    deadline_key: obj(Collection::EphemeralHoldDeadline, Uuid::from_u128(position)),
                    victims: selected
                        .iter()
                        .map(|value| {
                            Ok(Victim {
                                object: request_object(value.project, value.id),
                                generation: value.generation,
                                lease_id: value.lease.ok_or(StoreError::Corrupt)?.id,
                            })
                        })
                        .collect::<StorageResult<_>>()?,
                };
                let reference = Record::EphemeralHoldRef(HoldRef::of(node, &hold));
                // An expired hold for the same trigger can still be recorded
                // on another node, awaiting the sweep. The trigger index now
                // names this hold, and clearing the old one leaves it alone.
                if let EphemeralPreemption::HigherPriority {
                    project,
                    request_id,
                    ..
                } = trigger
                {
                    plan.put(
                        RecordKey::EphemeralTrigger(request_object(*project, *request_id)),
                        reference.clone(),
                    );
                }
                plan.put(
                    RecordKey::Subject(Subject::Object(hold.deadline_key)),
                    reference,
                );
                plan.put(
                    RecordKey::EphemeralHold(node),
                    Record::EphemeralHold(hold.clone()),
                );
                hold
            };
            for mut value in selected {
                let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
                lease.notice_from = Some(value.state);
                value.state = EphemeralState::PreemptionNotice;
                let deadline = issuer_deadline(at, PREEMPTION_NOTICE_SECONDS)
                    .unwrap_or(Timestamp::MAX)
                    .min(lease.deadline);
                lease.notice_deadline = Some(deadline);
                lease.notice_hold = Some(taken.id());
                leases.push(EphemeralNotice {
                    project: value.project,
                    request_id: value.id,
                    generation: value.generation,
                    lease_id: lease.id,
                    node: lease.node,
                    hold_id: taken.id(),
                    deadline,
                });
                put_request(&mut plan, value)?;
            }
            plan.outcome = grant(node, &taken, leases);
        }
        _ => return Err(StoreError::Corrupt.into()),
    }
    Ok(plan)
}

fn charge_refusal(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    at: Timestamp,
) -> Decision<()> {
    let key = RecordKey::EphemeralRefusals(project);
    let minute = at / 60;
    let count = match reader.get(&key)? {
        None => 0,
        Some(Record::EphemeralRefusals {
            minute: previous,
            count,
        }) if previous == minute => count,
        Some(Record::EphemeralRefusals { .. }) => 0,
        _ => return Err(StoreError::Corrupt.into()),
    };
    if count >= REFUSALS_PER_MINUTE {
        return Err(ErrorCode::RateLimited.into());
    }
    plan.put(
        key,
        Record::EphemeralRefusals {
            minute,
            count: count + 1,
        },
    );
    Ok(())
}

/// Whether the lease deadline has passed at `at`, the committed clock at
/// apply. Every deadline is inclusive: at the deadline itself it has passed.
fn lease_lapsed(value: &EphemeralRequest, at: Timestamp) -> Decision<bool> {
    Ok(at >= value.lease.ok_or(StoreError::Corrupt)?.deadline)
}

/// The one rule for a running lease that ends at its deadline boundary: the
/// deadline wins. Release, preemption and a host's failure report applied at
/// or after the lease deadline record `expired`, as expiry itself would, so
/// the terminal reason does not depend on which command commits first.
fn ending(
    value: &EphemeralRequest,
    at: Timestamp,
    requested: EphemeralState,
) -> Decision<EphemeralState> {
    Ok(if lease_lapsed(value, at)? {
        EphemeralState::Expired
    } else {
        requested
    })
}

fn end(value: &mut EphemeralRequest, state: EphemeralState) -> Decision<()> {
    value.lease.as_mut().ok_or(StoreError::Corrupt)?.ended_as = Some(state);
    value.state = state;
    Ok(())
}
