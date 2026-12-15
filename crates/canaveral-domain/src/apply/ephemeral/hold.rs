use super::*;

/// A preemption hold on one node. Its ID is the position of its deadline row,
/// unique for the life of the installation, so a later hold on the same node
/// or for the same trigger never shares it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    pub(super) trigger: EphemeralPreemption,
    pub(super) expires_at: Timestamp,
    pub(super) deadline_key: Object,
    pub(super) victims: Vec<Victim>,
}

impl Hold {
    pub(in crate::apply) fn id(&self) -> Uuid {
        self.deadline_key.id
    }
}

/// A lease a hold put under notice. A client ID can name a later request once
/// the first is forgotten, so the victim also records the generation and the
/// lease that received the notice.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Victim {
    pub(super) object: Object,
    pub(super) generation: u64,
    pub(super) lease_id: Uuid,
}

/// Every index that points at a hold (the deadline index and the trigger
/// index) stores this pair. [`resolve_hold`] is the only way a command follows
/// one (the sweep and the invariant check use [`resolve_stored_hold`]), so an
/// entry left over from an earlier hold never reaches a later one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HoldRef {
    pub(super) node: Uuid,
    pub(super) hold: Uuid,
}

impl HoldRef {
    pub(super) fn of(node: Uuid, hold: &Hold) -> Self {
        Self {
            node,
            hold: hold.id(),
        }
    }
}

/// The hold row stored for a node, whether or not its expiry has passed.
/// Only the expiry sweep, victim selection (which must not overwrite a row
/// the sweep has yet to clear) and the invariant check read holds this way.
/// Every command that acts through a hold uses [`active_hold`] or
/// [`resolve_hold`].
pub(super) fn stored_hold(reader: &impl Reader, node: Uuid) -> StorageResult<Option<Hold>> {
    match reader.get(&RecordKey::EphemeralHold(node))? {
        None => Ok(None),
        Some(Record::EphemeralHold(hold)) => Ok(Some(hold)),
        _ => Err(StoreError::Corrupt),
    }
}

/// The stored hold a reference names, expired or not. For the sweep and the
/// invariant check only.
pub(super) fn resolve_stored_hold(
    reader: &impl Reader,
    reference: HoldRef,
) -> StorageResult<Option<Hold>> {
    Ok(stored_hold(reader, reference.node)?.filter(|hold| hold.id() == reference.hold))
}

/// The hold in force on a node at commit time `at`. A hold is gone once its
/// expiry is reached, even while the bounded sweep has yet to remove its row,
/// so no command can cancel it, finish one of its notices, consume it, be
/// excluded by it or recover it after that second.
pub(super) fn active_hold(
    reader: &impl Reader,
    node: Uuid,
    at: Timestamp,
) -> StorageResult<Option<Hold>> {
    Ok(stored_hold(reader, node)?.filter(|hold| at < hold.expires_at))
}

/// The hold a reference names, if that hold is still the one recorded on its
/// node and still in force at commit time `at`.
pub(super) fn resolve_hold(
    reader: &impl Reader,
    reference: HoldRef,
    at: Timestamp,
) -> StorageResult<Option<Hold>> {
    Ok(active_hold(reader, reference.node, at)?.filter(|hold| hold.id() == reference.hold))
}

/// Whether a hold was taken for this trigger. A priority trigger is its
/// project, request ID and generation. A failover trigger is its node actor
/// (node and incarnation), workload ID and whole placement shape, but not the
/// ledger revision: destroying a victim moves the revision, so a retry
/// necessarily carries a newer one than the hold recorded. The shape and
/// workload are compared in full, so a retry can never recover a hold taken
/// for another workload or another shape.
pub(super) fn same_trigger(held: &EphemeralPreemption, trigger: &EphemeralPreemption) -> bool {
    match (held, trigger) {
        (
            EphemeralPreemption::Failover {
                node,
                workload_id,
                request,
                expected_revision: _,
            },
            EphemeralPreemption::Failover {
                node: retry_node,
                workload_id: retry_workload,
                request: retry_request,
                expected_revision: _,
            },
        ) => node == retry_node && workload_id == retry_workload && request == retry_request,
        (
            EphemeralPreemption::HigherPriority {
                project,
                request_id,
                generation,
            },
            EphemeralPreemption::HigherPriority {
                project: retry_project,
                request_id: retry_request,
                generation: retry_generation,
            },
        ) => {
            project == retry_project
                && request_id == retry_request
                && generation == retry_generation
        }
        _ => false,
    }
}

/// The victim's request while it is still under this hold's notice: the same
/// generation, the same lease, in notice from this hold. Anything else is a
/// later request, a lease that has moved on or a notice from a later hold,
/// and this hold must not touch it.
pub(super) fn noticed(
    reader: &impl Reader,
    hold: Uuid,
    victim: &Victim,
) -> StorageResult<Option<EphemeralRequest>> {
    Ok(match object_resource(reader, victim.object)? {
        Some(Resource::Ephemeral(value))
            if value.generation == victim.generation
                && value.state == EphemeralState::PreemptionNotice
                && value.lease.is_some_and(|lease| {
                    lease.id == victim.lease_id && lease.notice_hold == Some(hold)
                }) =>
        {
            Some(*value)
        }
        _ => None,
    })
}

/// The notices a hold has issued that are still current.
pub(super) fn current_notices(
    reader: &impl Reader,
    hold: &Hold,
) -> StorageResult<Vec<EphemeralNotice>> {
    let mut notices = Vec::new();
    for victim in &hold.victims {
        let Some(value) = noticed(reader, hold.id(), victim)? else {
            continue;
        };
        let lease = value.lease.ok_or(StoreError::Corrupt)?;
        notices.push(EphemeralNotice {
            project: value.project,
            request_id: value.id,
            generation: value.generation,
            lease_id: lease.id,
            node: lease.node,
            hold_id: hold.id(),
            deadline: lease.notice_deadline.ok_or(StoreError::Corrupt)?,
        });
    }
    Ok(notices)
}

pub(super) fn grant(node: Uuid, hold: &Hold, notices: Vec<EphemeralNotice>) -> Applied {
    Applied::EphemeralHold(Some(EphemeralHoldGrant {
        node_id: node,
        hold_id: hold.id(),
        expires_at: hold.expires_at,
        notices,
    }))
}

pub(super) fn withdraw_hold(
    plan: &mut Plan,
    reader: &impl Reader,
    node: Uuid,
    hold: Hold,
) -> Decision<()> {
    for victim in &hold.victims {
        let Some(mut value) = noticed(reader, hold.id(), victim)? else {
            continue;
        };
        let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
        value.state = lease.notice_from.take().ok_or(StoreError::Corrupt)?;
        lease.notice_deadline = None;
        lease.notice_hold = None;
        put_request(plan, value)?;
    }
    clear_hold(plan, reader, node, &hold)?;
    Ok(())
}

/// Removes a hold and the index entries that name it. The trigger index is
/// keyed by client ID and may already name a replacement hold for the same
/// request, which stays.
fn clear_hold(plan: &mut Plan, reader: &impl Reader, node: Uuid, hold: &Hold) -> StorageResult<()> {
    plan.put(
        RecordKey::Subject(Subject::Object(hold.deadline_key)),
        Record::Pruned,
    );
    plan.put(RecordKey::EphemeralHold(node), Record::Pruned);
    if let EphemeralPreemption::HigherPriority {
        project,
        request_id,
        ..
    } = hold.trigger
    {
        let key = RecordKey::EphemeralTrigger(request_object(project, request_id));
        if reader.get(&key)? == Some(Record::EphemeralHoldRef(HoldRef::of(node, hold))) {
            plan.put(key, Record::Pruned);
        }
    }
    Ok(())
}

fn placement_allowed(
    reader: &impl Reader,
    node: Uuid,
    at: Timestamp,
    workload: Uuid,
    request: &PlacementRequest,
) -> StorageResult<bool> {
    Ok(active_hold(reader, node, at)?.is_none_or(|hold| {
        matches!(hold.trigger, EphemeralPreemption::Failover { workload_id, request: placement, .. } if workload_id == workload && placement == *request)
    }))
}

fn assignment_hold(
    reader: &impl Reader,
    node: Uuid,
    at: Timestamp,
    command: &Mutation,
) -> Decision<Option<Hold>> {
    let Some(hold) = active_hold(reader, node, at)? else {
        return Ok(None);
    };
    let allowed = match (&hold.trigger, command) {
        (
            EphemeralPreemption::HigherPriority {
                project,
                request_id,
                generation,
            },
            Mutation::AdmitEphemeral { expected, .. },
        ) => {
            expected.project == *project
                && expected.request_id == *request_id
                && expected.generation == *generation
        }
        (
            EphemeralPreemption::Failover {
                workload_id,
                request,
                ..
            },
            Mutation::Assign {
                workload_id: assigned,
                request: shape,
                ..
            },
        ) => workload_id == assigned && request == shape,
        _ => false,
    };
    if allowed {
        Ok(Some(hold))
    } else {
        Err(ErrorCode::Unavailable.into())
    }
}

fn consume_hold(plan: &mut Plan, reader: &impl Reader, node: Uuid, hold: Hold) -> Decision<()> {
    let outcome = plan.outcome.clone();
    withdraw_hold(plan, reader, node, hold)?;
    plan.outcome = outcome;
    Ok(())
}

/// Environment's side of the `PlacementHolds` port Cluster defines.
pub(in crate::apply) struct Holds;

impl mutation::PlacementHolds for Holds {
    type Hold = Hold;
    type Fenced = HeldReturn;

    fn allows(
        &self,
        reader: &impl Reader,
        node: Uuid,
        at: Timestamp,
        workload: Uuid,
        request: &PlacementRequest,
    ) -> StorageResult<bool> {
        placement_allowed(reader, node, at, workload, request)
    }

    fn for_assignment(
        &self,
        reader: &impl Reader,
        node: Uuid,
        at: Timestamp,
        command: &Mutation,
    ) -> Decision<Option<Hold>> {
        assignment_hold(reader, node, at, command)
    }

    fn consume(
        &self,
        plan: &mut Plan,
        reader: &impl Reader,
        node: Uuid,
        hold: Hold,
    ) -> Decision<()> {
        consume_hold(plan, reader, node, hold)
    }

    fn fence(
        &self,
        plan: &mut Plan,
        fenced: &mut HeldReturn,
        reader: &impl Reader,
        workload: Uuid,
        node: NodeActor,
    ) -> Decision<()> {
        fence_lease(plan, fenced, reader, workload, node)
    }

    fn finish_fence(&self, plan: &mut Plan, fenced: HeldReturn) {
        fenced.write(plan);
    }

    fn is_lease(&self, reader: &impl Reader, workload: Uuid) -> StorageResult<bool> {
        Ok(reader
            .get(&RecordKey::EphemeralAssignment(workload))?
            .is_some())
    }
}
