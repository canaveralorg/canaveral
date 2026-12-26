use super::*;
use mutation::Access;
use ports::{CapacityReservations, ClusterReservations};
use std::collections::BTreeSet;

pub(super) mod database;
mod images;
pub(in crate::apply) mod keys;
pub(super) use images::{forget_images, pin_images, pinned_images};
use keys::{
    ConsumerStoppedKey, CopyIdentityKey, CopyOwner, ExecutionVolumesKey, FloorKey,
    FloorRevisionKey, LiveKey, OperationSequenceKey, RecoveryAuditKey, ReferenceKey, VolumeCopyKey,
    VolumeKey, VolumeUsageKey,
};
use scope::{OwnedKey, OwnerView, Staged};

fn scope(object: Object) -> Decision<ProjectScope> {
    match object.collection {
        Collection::Volumes { project } => Ok(project),
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

pub(super) fn access(object: Object, route: HttpRoute, create: bool) -> Decision<Access> {
    let project = scope(object)?;
    Ok(Access {
        action: route.action(),
        target: if create {
            Target::Project(project)
        } else {
            Target::Object(object)
        },
        method: Some(route.method),
        path: route.path(&[project.organisation_id, project.project_id, object.id]),
    })
}

pub(super) fn internal_access(object: Object, step: &str) -> Decision<Access> {
    let mut access = access(object, route(OperationId::GetVolume), false)?;
    access.action = Action::Internal;
    access.method = Some("INTERNAL");
    access.path.push('/');
    access.path.push_str(step);
    Ok(access)
}

pub(super) fn guard(reader: &impl Reader, identity: Identity, mutation: &Mutation) -> Decision<()> {
    match mutation {
        Mutation::AllocateVolume { .. } => scheduler_control(reader, identity),
        Mutation::GrantVolumeAttachments { .. } | Mutation::RefreshPermanentVolumes { .. } => {
            host(reader, identity).map(|_| ())
        }
        Mutation::ClearVolumeHold { .. } | Mutation::DiscardVolumeCopy { .. } => {
            check(reader, identity, Action::EditNode, Target::Installation)
        }
        Mutation::ReportVolume { .. } | Mutation::BeginVolumeOperation { .. } => {
            host(reader, identity).map(|_| ())
        }
        _ => Ok(()),
    }
}

fn host(reader: &impl Reader, identity: Identity) -> Decision<NodeActor> {
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::VolumeReportAuthority.into());
    };
    let node = mutation::cluster_view::node_at(reader, actor).map_err(|error| match error {
        Failure::Rejected(_) => Failure::Rejected(ErrorCode::VolumeReportAuthority),
        other => other,
    })?;
    if node.cluster.state != NodeState::Active {
        return Err(ErrorCode::VolumeReportAuthority.into());
    }
    Ok(actor)
}

pub(super) fn recovery(reader: &impl Reader, identity: Identity, object: Object) -> Decision<View> {
    check(reader, identity, Action::EditNode, Target::Installation)?;
    scope(object)?;
    let copy = copy(reader, object)?.ok_or(ErrorCode::NotFound)?;
    Ok(View::VolumeRecovery(VolumeRecovery {
        copy_id: copy.id,
        epoch: copy.epoch,
        stale: copy.stale,
        held: copy.attachment.is_some_and(|attachment| attachment.held),
    }))
}

fn audit_recovery(
    plan: &mut Plan,
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    object: Object,
    copy: VolumeCopy,
    action: VolumeRecoveryAction,
) -> Decision<()> {
    let Some(account) = identity.account() else {
        return Err(ErrorCode::Forbidden.into());
    };
    let operation = command
        .operation
        .as_ref()
        .ok_or(ErrorCode::InvalidRequest)?;
    let at = maintenance::clock(reader)?.at;
    stage(
        plan,
        RecoveryAuditKey::new(account, operation.id, object, action, at),
        VolumeRecoveryAudit {
            actor: account,
            object,
            node: copy.node,
            copy_id: copy.id,
            epoch: copy.epoch,
            at,
            action,
        },
    );
    Ok(())
}

pub(in crate::apply) fn mark_node_copies_stale(
    plan: &mut Plan,
    reader: &impl Reader,
    node: NodeActor,
    copies: &[Uuid],
) -> Decision<()> {
    for &copy_id in copies {
        let Some(CopyOwner::Live(object)) = view(reader).get(&CopyIdentityKey::new(copy_id))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        let mut copy = copy(reader, object)?.ok_or(StoreError::Corrupt)?;
        if copy.id != copy_id || copy.node != node {
            return Err(StoreError::Corrupt.into());
        }
        copy.stale = true;
        copy.observed_bytes = None;
        write_floor(plan, object, copy, false);
        publish(plan, object, row(reader, object)?, Some(copy))?;
    }
    if !copies.is_empty() {
        bump_floor_revision(plan, reader, node.node_id)?;
    }
    Ok(())
}

/// The copies among `copies` that `node` still holds as current copies. A
/// copy already marked stale, such as one an earlier incarnation kept, stays
/// as it is.
pub(in crate::apply) fn live_node_copies(
    reader: &impl Reader,
    node: NodeActor,
    copies: &[Uuid],
) -> Decision<Vec<Uuid>> {
    let mut live = Vec::new();
    for &copy_id in copies {
        let Some(CopyOwner::Live(object)) = view(reader).get(&CopyIdentityKey::new(copy_id))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        let copy = copy(reader, object)?.ok_or(StoreError::Corrupt)?;
        if copy.id != copy_id || (!copy.stale && copy.node != node) {
            return Err(StoreError::Corrupt.into());
        }
        if !copy.stale {
            live.push(copy_id);
        }
    }
    Ok(live)
}

fn row(reader: &impl Reader, object: Object) -> Decision<Volume> {
    scope(object)?;
    match required(reader, object)? {
        Resource::Volume(value) => Ok(*value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn copy(reader: &impl Reader, object: Object) -> StorageResult<Option<VolumeCopy>> {
    Ok(view(reader).get(&VolumeCopyKey::new(object))?.flatten())
}

pub(super) fn copy_view(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
) -> Decision<View> {
    let actor = host(reader, identity)?;
    let copy = copy(reader, object)?;
    if !copy.is_some_and(|copy| copy.node == actor) {
        scheduler_control(reader, identity)?;
    }
    Ok(View::VolumeCopy {
        volume: Box::new(row(reader, object)?),
        copy: copy.map(Box::new),
    })
}

fn floor_collection(node_id: Uuid) -> Collection {
    Collection::VolumeEngineFloors { node_id }
}

/// Walk one floor at a time, even across a long run of retired copies. A
/// floor survives deletion and changes of node incarnation. Only the current
/// owner's live copy can disclose its project and public volume ID.
pub(super) fn volume_scan(
    reader: &impl Reader,
    identity: Identity,
    after: Option<Uuid>,
) -> Decision<View> {
    let node = host(reader, identity)?;
    let Some((index, record)) = reader
        .objects(floor_collection(node.node_id), after, 1)?
        .pop()
    else {
        return Ok(View::VolumeScan {
            object: None,
            next_after: None,
        });
    };
    let Record::VolumeEngineFloor(floor) = record else {
        return Err(StoreError::Corrupt.into());
    };
    if floor.volume_id != index.id {
        return Err(StoreError::Corrupt.into());
    }
    let object = if floor.deleted {
        None
    } else {
        let Some(CopyOwner::Live(object)) =
            view(reader).get(&CopyIdentityKey::new(floor.copy_id))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        let copy = copy(reader, object)?.ok_or(StoreError::Corrupt)?;
        if volume_engine_id(object) != floor.volume_id
            || copy.id != floor.copy_id
            || copy.node.node_id != node.node_id
        {
            return Err(StoreError::Corrupt.into());
        }
        (!copy.stale && copy.node == node).then_some(object)
    };
    Ok(View::VolumeScan {
        object,
        next_after: Some(index.id),
    })
}

pub(super) fn engine_floor(
    reader: &impl Reader,
    identity: Identity,
    volume_id: Uuid,
) -> Decision<View> {
    let node = host(reader, identity)?;
    let key = FloorKey {
        node_id: node.node_id,
        volume_id,
    };
    match view(reader).get(&key)? {
        None => Ok(View::VolumeEngineFloor(None)),
        Some(floor) if floor.volume_id == volume_id => Ok(View::VolumeEngineFloor(Some(floor))),
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(super) fn engine_floors(
    reader: &impl Reader,
    identity: Identity,
    after: Option<Uuid>,
    limit: u16,
) -> Decision<View> {
    let node = host(reader, identity)?;
    let limit = page_size(limit)?;
    let rows = reader.objects(floor_collection(node.node_id), after, limit + 1)?;
    let more = rows.len() > limit;
    let items = rows
        .into_iter()
        .take(limit)
        .map(|(index, record)| match record {
            Record::VolumeEngineFloor(floor) if floor.volume_id == index.id => Ok(floor),
            _ => Err(StoreError::Corrupt),
        })
        .collect::<StorageResult<Vec<_>>>()?;
    let next_after = if more {
        items.last().map(|floor| floor.volume_id)
    } else {
        None
    };
    Ok(View::VolumeEngineFloors(VolumeEngineFloorPage {
        revision: floor_revision(reader, node.node_id)?,
        items,
        next_after,
    }))
}

fn floor_revision(reader: &impl Reader, node_id: Uuid) -> StorageResult<Version> {
    Ok(view(reader)
        .get(&FloorRevisionKey::new(node_id))?
        .unwrap_or(0))
}

fn bump_floor_revision(plan: &mut Plan, reader: &impl Reader, node_id: Uuid) -> StorageResult<()> {
    let revision = floor_revision(reader, node_id)?
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    stage(plan, FloorRevisionKey::new(node_id), revision);
    Ok(())
}

fn write_floor(plan: &mut Plan, object: Object, copy: VolumeCopy, deleted: bool) {
    let volume_id = volume_engine_id(object);
    stage(
        plan,
        FloorKey {
            node_id: copy.node.node_id,
            volume_id,
        },
        VolumeEngineFloor {
            volume_id,
            copy_id: copy.id,
            generation: copy.engine_generation,
            epoch: copy.epoch,
            deleted,
            attach_authorized: !deleted
                && !copy.stale
                && copy.attachment.is_some_and(|attachment| !attachment.held)
                && !copy.dispatch.is_some_and(|dispatch| {
                    matches!(
                        dispatch.operation,
                        VolumeOperation::Detach | VolumeOperation::ResolveDetach { .. }
                    )
                }),
            answered_epoch: copy.answered_epoch,
        },
    );
}

fn live_key(object: Object, project: ProjectScope) -> LiveKey {
    LiveKey {
        project,
        volume_id: object.id,
    }
}

/// Storage's view of the committed records of one transaction.
fn view(reader: &impl Reader) -> OwnerView<'_> {
    OwnerView::reader(reader)
}

/// Stages one of Storage's own records.
fn stage<K: OwnedKey>(plan: &mut Plan, key: K, value: K::Value) {
    plan.stage(Staged::new(key, value));
}

fn publish(
    plan: &mut Plan,
    object: Object,
    mut value: Volume,
    copy: Option<VolumeCopy>,
) -> Decision<()> {
    value.version = value.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    value.observed =
        copy.filter(|copy| copy.observed_sequence != 0)
            .map(|copy| VolumeObservation {
                copy_id: copy.id,
                size_bytes: copy.observed_bytes,
                attached: !copy.stale
                    && copy
                        .attachment
                        .is_some_and(|attachment| attachment.attached && !attachment.held),
            });
    let mut conditions = Vec::new();
    if value.state == VolumeState::Deleting {
        conditions.push(VolumeCondition::DeletionPending);
    }
    if let Some(copy) = copy {
        if copy.stale {
            conditions.push(VolumeCondition::StaleCopy);
        }
        if copy.refusal.is_some() {
            conditions.push(VolumeCondition::EngineRefused);
        }
        match copy.observed_bytes {
            None if !copy.provisioned && !copy.ownership_uncertain => {
                conditions.push(VolumeCondition::ProvisionPending)
            }
            None => conditions.push(VolumeCondition::Unavailable),
            Some(bytes) if bytes != value.spec.size_bytes => {
                conditions.push(VolumeCondition::GrowthPending)
            }
            _ => {}
        }
        if let Some(attachment) = copy.attachment {
            if attachment.held {
                conditions.push(VolumeCondition::DetachUnconfirmed);
            } else if !attachment.attached {
                conditions.push(VolumeCondition::AttachmentPending);
            }
        }
        stage(plan, VolumeCopyKey::new(object), Some(copy));
    } else if value.state == VolumeState::Desired {
        conditions.push(VolumeCondition::AllocationPending);
    }
    value.conditions = conditions;
    let key = live_key(object, value.project);
    let value = Resource::Volume(Box::new(value));
    stage(plan, key, Some(value.clone()));
    // An upsert of the volume's row, staged under Storage's key.
    stage(plan, VolumeKey(object), value.clone());
    plan.events.push((
        Subject::Object(object),
        Change::Upsert {
            resource: value.clone(),
        },
    ));
    plan.outcome = Applied::Resource(value);
    Ok(())
}

/// The volume bytes `scope` holds: Storage's usage fact, read at the
/// revision of `view`. Project deletion composes it to decide whether a
/// project is empty.
pub(super) fn project_volume_usage(
    view: &OwnerView<'_>,
    scope: EphemeralScope,
) -> StorageResult<u64> {
    Ok(view
        .get(&VolumeUsageKey::new(scope))?
        .flatten()
        .unwrap_or(0))
}

fn usage(reader: &impl Reader, scope: EphemeralScope) -> StorageResult<u64> {
    project_volume_usage(&view(reader), scope)
}

fn quota(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    old: u64,
    new: u64,
) -> Decision<()> {
    for (scope, limit) in [
        (EphemeralScope::Project { project }, PROJECT_VOLUME_BYTES),
        (
            EphemeralScope::Organisation {
                organisation_id: project.organisation_id,
            },
            ORGANISATION_VOLUME_BYTES,
        ),
    ] {
        let bytes = usage(reader, scope)?
            .checked_sub(old)
            .ok_or(StoreError::Corrupt)?
            .checked_add(new)
            .filter(|bytes| *bytes <= limit)
            .ok_or(ErrorCode::VolumeQuota)?;
        stage(
            plan,
            VolumeUsageKey::new(scope),
            (bytes != 0).then_some(bytes),
        );
    }
    Ok(())
}

fn validate_size(bytes: u64) -> Decision<()> {
    if bytes == 0 || !bytes.is_multiple_of(4096) || bytes > MAX_VOLUME_BYTES {
        return Err(ErrorCode::VolumeSizeInvalid.into());
    }
    Ok(())
}

/// Whether `node` may hold `volume`'s copy. Storage decides the placement
/// pin; Cluster decides whether the node hosts volumes for the organisation.
fn candidate(cluster: &impl CapacityReservations, node: &Node, volume: &Volume) -> Decision<()> {
    if matches!(volume.spec.placement, VolumePlacement::Local { node_id } if node_id != node.id) {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    cluster.volume_host(node, volume.project.organisation_id)
}

/// Read at most one index key. Descend into each project in turn without
/// scanning a whole tenant in one transaction. This is a discovery hint:
/// PlanVolume and AllocateVolume still decide admission at the current revision.
pub(super) fn local_candidate(
    reader: &impl Reader,
    identity: Identity,
    cursor: Option<LocalVolumeCursor>,
) -> Decision<View> {
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    scheduler_control(reader, identity)?;
    pinned_candidate(
        reader,
        actor,
        cursor.unwrap_or(LocalVolumeCursor::Organisations { after: None }),
    )
}

pub(in crate::apply) fn pinned_candidate(
    reader: &impl Reader,
    actor: NodeActor,
    cursor: LocalVolumeCursor,
) -> Decision<View> {
    use LocalVolumeCursor::{Organisations, Projects, Volumes};
    let mut object = None;
    let next = match cursor {
        Organisations { after } => reader
            .next_object_id(Collection::Organisations, after)?
            .map(|organisation_id| Projects {
                organisation_id,
                after: None,
            }),
        Projects {
            organisation_id,
            after,
        } => Some(
            match reader.next_object_id(Collection::Projects { organisation_id }, after)? {
                Some(project_id) => Volumes {
                    project: ProjectScope {
                        organisation_id,
                        project_id,
                    },
                    after: None,
                },
                None => Organisations {
                    after: Some(organisation_id),
                },
            },
        ),
        Volumes { project, after } => Some(
            match reader.next_object_id(Collection::LiveVolumes { project }, after)? {
                Some(id) => {
                    let key = volume_object(project, id);
                    let volume = row(reader, key)?;
                    if volume.project != project || volume.id != id {
                        return Err(StoreError::Corrupt.into());
                    }
                    if volume.state == VolumeState::Desired
                        && matches!(volume.spec.placement, VolumePlacement::Local { node_id } if node_id == actor.node_id)
                        && copy(reader, key)?.is_none()
                    {
                        object = Some(key);
                    }
                    Volumes {
                        project,
                        after: Some(id),
                    }
                }
                None => Projects {
                    organisation_id: project.organisation_id,
                    after: Some(project.project_id),
                },
            },
        ),
    };
    Ok(View::LocalVolumeCandidate { object, next })
}

pub(super) fn plan_volume(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
) -> Decision<View> {
    scheduler_control(reader, identity)?;
    let value = row(reader, object)?;
    if value.state != VolumeState::Desired || copy(reader, object)?.is_some() {
        return Ok(View::VolumeAllocation(None));
    }
    let cluster = ClusterReservations::reading(reader);
    let mut after = None;
    loop {
        let page = reader.objects(Collection::Nodes, after, 128)?;
        if page.is_empty() {
            return Ok(View::VolumeAllocation(None));
        }
        for (index, record) in page {
            after = Some(index.id);
            let Record::Resource(Resource::Node(node)) = record else {
                continue;
            };
            if candidate(&cluster, &node, &value).is_err() {
                continue;
            }
            if let Some(ledger_revision) = cluster.probe_volume(&node, value.spec.size_bytes)? {
                return Ok(View::VolumeAllocation(Some(VolumeAllocation {
                    node: NodeActor {
                        node_id: node.id,
                        incarnation: node.cluster.incarnation,
                    },
                    ledger_revision,
                    volume_version: value.version,
                })));
            }
        }
    }
}

fn references(project: ProjectScope, volume_id: Uuid) -> Collection {
    Collection::VolumeReferences { project, volume_id }
}

/// Records which volumes `object` refers to. Callers pass the volume IDs of
/// the consumer before and after the change (empty when it did not or no
/// longer exists); Storage never reads the consumer itself.
pub(super) fn update_references(
    plan: &mut Plan,
    object: Object,
    project: ProjectScope,
    before: &BTreeSet<Uuid>,
    after: &BTreeSet<Uuid>,
) {
    for (&id, record) in before
        .difference(after)
        .map(|id| (id, None))
        .chain(after.difference(before).map(|id| (id, Some(object))))
    {
        stage(
            plan,
            ReferenceKey {
                project,
                volume_id: id,
                consumer: permanent_assignment(object, 0),
            },
            record,
        );
    }
}

pub(super) fn execution_volumes(
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<Vec<Object>> {
    Ok(view(reader)
        .get(&ExecutionVolumesKey::new(work.permit.id))?
        .flatten()
        .unwrap_or_default())
}

/// Resolve the committed grant set as a unit. Never hand a host a partial
/// list if a copy is stale or no longer belongs to this execution.
pub(super) fn service_copies(
    reader: &impl Reader,
    work: PermanentWork,
    grants: &[Object],
) -> Decision<Option<Vec<ServiceVolumeCopy>>> {
    let project = work
        .object
        .collection
        .project()
        .ok_or(StoreError::Corrupt)?;
    let mut copies = Vec::with_capacity(grants.len());
    for &object in grants {
        if object != volume_object(project, object.id) {
            return Err(StoreError::Corrupt.into());
        }
        let Some(copy) = copy(reader, object)? else {
            return Ok(None);
        };
        if copy.stale
            || copy.node != work.node()
            || !copy.attachment.is_some_and(|grant| grant.work == work)
        {
            return Ok(None);
        }
        copies.push(ServiceVolumeCopy {
            object,
            copy_id: copy.id,
            generation: row(reader, object)?.generation,
            epoch: copy.epoch,
        });
    }
    Ok(Some(copies))
}

pub(super) fn mark_stopped(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<()> {
    if !execution_volumes(reader, work)?.is_empty() {
        stage(
            plan,
            ConsumerStoppedKey::new(work.permit.id),
            Some(work.permit.id),
        );
    }
    Ok(())
}

pub(super) fn has_grants(reader: &impl Reader, permit: ReportPermit) -> StorageResult<bool> {
    view(reader).contains(&ExecutionVolumesKey::new(permit.id))
}

pub(super) fn ensure_detached(reader: &impl Reader, permit: ReportPermit) -> Decision<()> {
    if has_grants(reader, permit)? {
        return Err(ErrorCode::VolumeWriterBusy.into());
    }
    Ok(())
}

/// Whether the volumes `volume_ids` of project `project` let replica
/// `replica` of `consumer` run under `permit`, and on which node.
pub(super) fn requirements(
    reader: &impl Reader,
    consumer: Object,
    project: ProjectScope,
    volume_ids: &BTreeSet<Uuid>,
    replica: u16,
    permit: Option<ReportPermit>,
) -> Decision<VolumeRequirements> {
    let mut result = VolumeRequirements {
        node: None,
        access: VolumeAccess::Ready,
    };
    let blocked = |reason| {
        Ok(VolumeRequirements {
            node: None,
            access: VolumeAccess::Blocked(reason),
        })
    };
    for &id in volume_ids {
        let volume = volume_object(project, id);
        let Some(copy) = copy(reader, volume)? else {
            return blocked(ErrorCode::VolumeNotReady);
        };
        let row = row(reader, volume)?;
        if let Some(attachment) = copy.attachment {
            let mine = permit.is_some_and(|permit| {
                attachment.work
                    == (PermanentWork {
                        object: consumer,
                        replica,
                        permit,
                    })
            });
            if attachment.held {
                return blocked(ErrorCode::VolumeDetachHeld);
            }
            if !mine {
                return blocked(ErrorCode::VolumeWriterBusy);
            }
            if !attachment.attached {
                result.access = VolumeAccess::RequiresAttachment;
            }
        } else {
            result.access = VolumeAccess::RequiresAttachment;
        }
        if row.state != VolumeState::Desired
            || copy.stale
            || copy.observed_bytes != Some(row.spec.size_bytes)
            || result.node.is_some_and(|node| node != copy.node)
            || permit.is_some_and(|permit| permit.node != copy.node)
        {
            return blocked(ErrorCode::VolumeNotReady);
        }
        match mutation::cluster_view::node_at(reader, copy.node) {
            Ok(node) if candidate(&ClusterReservations::reading(reader), &node, &row).is_ok() => {}
            Ok(_) | Err(Failure::Rejected(_)) => return blocked(ErrorCode::VolumeNotReady),
            Err(error) => return Err(error),
        }
        result.node = Some(copy.node);
    }
    Ok(result)
}

/// [`requirements`] for the execution that `authority` describes.
fn authority_requirements(
    reader: &impl Reader,
    authority: &permanent::ExecutionAuthority,
    replica: u16,
) -> Decision<VolumeRequirements> {
    requirements(
        reader,
        authority.consumer,
        authority.resource_project,
        &authority.volume_ids,
        replica,
        authority.permit,
    )
}

fn grant_attachments(
    reader: &impl Reader,
    identity: Identity,
    work: PermanentWork,
) -> Decision<Plan> {
    let authority = permanent::execution_authority(reader, identity, work.object, work.replica)?;
    let volumes = authority_requirements(reader, &authority, work.replica)?;
    if authority.permit != Some(work.permit) || !authority.runnable {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    if let VolumeAccess::Blocked(reason) = volumes.access {
        return Err(reason.into());
    }
    let mut plan = Plan::new(Applied::Empty);
    let mut objects = execution_volumes(reader, work)?;
    let mut advanced_floor = false;
    for &id in &authority.volume_ids {
        let volume = volume_object(authority.resource_project, id);
        let mut copy = copy(reader, volume)?.ok_or(StoreError::Corrupt)?;
        if copy
            .attachment
            .is_some_and(|attachment| attachment.work == work)
        {
            continue;
        }
        if copy.attachment.is_some() || copy.dispatch.is_some() {
            return Err(ErrorCode::VolumeWriterBusy.into());
        }
        copy.epoch = copy
            .epoch
            .checked_add(1)
            .filter(|epoch| *epoch <= MAX_API_INTEGER)
            .ok_or(StoreError::Corrupt)?;
        copy.attachment = Some(VolumeAttachment {
            work,
            attached: false,
            first_dispatch: None,
            refused_without_holder: false,
            exposure: None,
            held: false,
        });
        objects.push(volume);
        write_floor(&mut plan, volume, copy, false);
        advanced_floor = true;
        publish(&mut plan, volume, row(reader, volume)?, Some(copy))?;
    }
    if advanced_floor {
        bump_floor_revision(&mut plan, reader, work.node().node_id)?;
    }
    if !objects.is_empty() {
        stage(
            &mut plan,
            ExecutionVolumesKey::new(work.permit.id),
            Some(objects),
        );
    }
    plan.outcome = Applied::Empty;
    Ok(plan)
}

fn finish_delete(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &Volume,
) -> Decision<()> {
    quota(plan, reader, value.project, value.spec.size_bytes, 0)?;
    stage(plan, live_key(object, value.project), None);
    if let Some(copy) = copy(reader, object)? {
        stage(plan, CopyIdentityKey::new(copy.id), CopyOwner::Retired);
        write_floor(plan, object, copy, true);
        bump_floor_revision(plan, reader, copy.node.node_id)?;
    }
    stage(plan, VolumeCopyKey::new(object), None);
    plan.delete(object, value.version)?;
    plan.outcome = Applied::Empty;
    Ok(())
}

fn publish_write(
    plan: &mut Plan,
    identity: Identity,
    object: Object,
    value: Volume,
    copy: Option<VolumeCopy>,
) -> Decision<()> {
    publish(plan, object, value, copy)?;
    if let (true, Applied::Resource(resource)) = (identity.write_only(), &plan.outcome) {
        plan.outcome = Applied::PermanentReceipt {
            version: resource.version(),
        };
    }
    Ok(())
}

pub(super) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    use Mutation::*;
    let object = match command.mutation {
        GrantVolumeAttachments { work } => return grant_attachments(reader, identity, work),
        RefreshPermanentVolumes { object, replica } => {
            return permanent::refresh_volumes(reader, identity, object, replica)
        }
        CreateVolume { object, .. }
        | GrowVolume { object, .. }
        | DeleteVolume { object }
        | AllocateVolume { object, .. }
        | BeginVolumeOperation { object, .. }
        | ReportVolume { object, .. }
        | ClearVolumeHold { object, .. }
        | DiscardVolumeCopy { object, .. } => object,
        _ => return Err(StoreError::Corrupt.into()),
    };
    let project = scope(object)?;
    let mut plan = Plan::new(Applied::Empty);
    if let CreateVolume { spec, .. } = command.mutation {
        required(reader, project_object(project))?;
        validate_size(spec.size_bytes)?;
        if object.id.is_nil()
            || matches!(spec.placement, VolumePlacement::Local { node_id } if node_id.is_nil())
        {
            return Err(ErrorCode::InvalidRequest.into());
        }
        if matches!(spec.placement, VolumePlacement::Replicated { .. }) {
            return Err(ErrorCode::VolumeTopologyUnsupported.into());
        }
        if view(reader).contains(&VolumeKey(object))? {
            return Err(ErrorCode::AlreadyExists.into());
        }
        quota(&mut plan, reader, project, 0, spec.size_bytes)?;
        publish_write(
            &mut plan,
            identity,
            object,
            Volume {
                id: object.id,
                project,
                spec,
                generation: 1,
                version: 0,
                state: VolumeState::Desired,
                observed: None,
                conditions: Vec::new(),
            },
            None,
        )?;
        return Ok(plan);
    }
    let stored_copy = copy(reader, object)?;
    if matches!(
        command.mutation,
        ReportVolume { .. } | BeginVolumeOperation { .. }
    ) && !stored_copy.is_some_and(|copy| {
        !copy.stale && matches!(identity, Identity::Node(node) if copy.node == node)
    }) {
        return Err(ErrorCode::VolumeReportAuthority.into());
    }
    let mut value = row(reader, object)?;
    if matches!(
        command.mutation,
        GrowVolume { .. } | DeleteVolume { .. } | AllocateVolume { .. }
    ) {
        let expected = command.if_match.ok_or(ErrorCode::PreconditionRequired)?;
        if expected != value.version {
            return Ok(Plan::new(Applied::PermanentVersionConflict {
                version: value.version,
            }));
        }
    }
    match command.mutation {
        AllocateVolume {
            copy_id,
            node,
            expected_ledger,
            ..
        } => {
            if stored_copy.is_some() || value.state != VolumeState::Desired {
                return Err(ErrorCode::VolumeNotReady.into());
            }
            if copy_id.is_nil() || view(reader).contains(&CopyIdentityKey::new(copy_id))? {
                return Err(ErrorCode::AlreadyExists.into());
            }
            let cluster = ClusterReservations::new(reader, command.at);
            let node = mutation::cluster_view::node_at(reader, node)?;
            candidate(&cluster, &node, &value)?;
            let ledger_revision = cluster.ledger(node.id)?.ledger.revision;
            mutation::expect_version(ledger_revision, Some(expected_ledger))?;
            quota(
                &mut plan,
                reader,
                project,
                value.spec.size_bytes,
                value.spec.size_bytes,
            )?;
            cluster.charge_volume(&mut plan, &node, copy_id, value.spec.size_bytes)?;
            stage(
                &mut plan,
                CopyIdentityKey::new(copy_id),
                CopyOwner::Live(object),
            );
            let bytes = value.spec.size_bytes;
            let engine_generation = value.generation;
            let copy = VolumeCopy {
                id: copy_id,
                node: NodeActor {
                    node_id: node.id,
                    incarnation: node.cluster.incarnation,
                },
                reserved_bytes: bytes,
                engine_generation,
                engine_consumer: copy_id,
                provision_started: false,
                provisioned: false,
                ownership_uncertain: false,
                refusal: None,
                stale: false,
                answered_epoch: None,
                observed_bytes: None,
                observed_sequence: 0,
                epoch: 1,
                attachment: None,
                dispatch: None,
            };
            write_floor(&mut plan, object, copy, false);
            bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
            publish(&mut plan, object, value, Some(copy))?;
        }
        GrowVolume { size_bytes, .. } => {
            validate_size(size_bytes)?;
            if size_bytes < value.spec.size_bytes {
                return Err(ErrorCode::VolumeShrink.into());
            }
            if value.state != VolumeState::Desired {
                return Err(ErrorCode::VolumeNotReady.into());
            }
            if stored_copy.is_some_and(|copy| copy.stale) {
                return Err(ErrorCode::VolumeNotReady.into());
            }
            if stored_copy.is_some_and(|copy| copy.attachment.is_some() || copy.dispatch.is_some())
            {
                return Err(ErrorCode::VolumeWriterBusy.into());
            }
            if size_bytes != value.spec.size_bytes {
                quota(
                    &mut plan,
                    reader,
                    project,
                    value.spec.size_bytes,
                    size_bytes,
                )?;
                value.spec.size_bytes = size_bytes;
                value.generation = value.generation.checked_add(1).ok_or(StoreError::Corrupt)?;
            }
            let copy = if let Some(mut copy) = stored_copy {
                if copy.reserved_bytes != size_bytes {
                    let node = live_copy_node(reader, copy)?;
                    ClusterReservations::new(reader, command.at)
                        .charge_volume(&mut plan, &node, copy.id, size_bytes)
                        .map_err(volume_grow_error)?;
                    copy.reserved_bytes = size_bytes;
                }
                Some(copy)
            } else {
                None
            };
            publish_write(&mut plan, identity, object, value, copy)?;
        }
        DeleteVolume { .. } => {
            if !reader
                .objects(references(project, object.id), None, 1)?
                .is_empty()
            {
                return Err(ErrorCode::VolumeReferenced.into());
            }
            if let Some(copy) = stored_copy {
                if copy.stale {
                    value.state = VolumeState::Deleting;
                    publish_write(&mut plan, identity, object, value, Some(copy))?;
                    return Ok(plan);
                }
                if copy.attachment.is_some() {
                    return Err(ErrorCode::VolumeWriterBusy.into());
                }
                if !copy.provision_started && !copy.ownership_uncertain && copy.dispatch.is_none() {
                    plan = release_copy(reader, copy, command.at)?;
                    finish_delete(&mut plan, reader, object, &value)?;
                } else {
                    value.state = VolumeState::Deleting;
                    publish_write(&mut plan, identity, object, value, Some(copy))?;
                }
            } else {
                finish_delete(&mut plan, reader, object, &value)?;
            }
        }
        ClearVolumeHold { copy_id, epoch, .. } => {
            let mut copy = stored_copy.ok_or(ErrorCode::VolumeReportStale)?;
            if copy.id != copy_id || copy.epoch != epoch || copy.stale {
                return Err(ErrorCode::VolumeReportStale.into());
            }
            audit_recovery(
                &mut plan,
                reader,
                identity,
                command,
                object,
                copy,
                VolumeRecoveryAction::ClearHold,
            )?;
            if let Some(attachment) = copy.attachment.as_mut().filter(|a| a.held) {
                attachment.held = false;
                write_floor(&mut plan, object, copy, false);
                bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
                publish(&mut plan, object, value, Some(copy))?;
            }
            plan.outcome = Applied::Empty;
        }
        DiscardVolumeCopy { copy_id, epoch, .. } => {
            let mut copy = stored_copy.ok_or(ErrorCode::NotFound)?;
            if copy.id != copy_id || copy.epoch != epoch {
                return Err(ErrorCode::VolumeReportStale.into());
            }
            if !copy.stale {
                return Err(ErrorCode::VolumeNotReady.into());
            }
            plan = release_copy(reader, copy, command.at)?;
            if copy.attachment.is_some() {
                detach(&mut plan, reader, object, &mut copy)?;
            }
            audit_recovery(
                &mut plan,
                reader,
                identity,
                command,
                object,
                copy,
                VolumeRecoveryAction::Discard,
            )?;
            stage(&mut plan, CopyIdentityKey::new(copy.id), CopyOwner::Retired);
            stage(&mut plan, VolumeCopyKey::new(object), None);
            write_floor(&mut plan, object, copy, true);
            bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
            value.state = VolumeState::Deleting;
            publish(&mut plan, object, value, None)?;
            plan.outcome = Applied::Empty;
        }
        BeginVolumeOperation {
            copy_id,
            generation,
            epoch,
            operation,
            ..
        } => {
            let mut copy = stored_copy.ok_or(ErrorCode::VolumeReportAuthority)?;
            if copy.id != copy_id || value.generation != generation || copy.epoch != epoch {
                return Err(ErrorCode::VolumeReportStale.into());
            }
            if operation == VolumeOperation::Detach && copy.dispatch.is_none() {
                if let Some(attachment) = copy
                    .attachment
                    .filter(|a| a.first_dispatch.is_none() && !a.held)
                {
                    let work = attachment.work;
                    let authority = permanent::execution_authority(
                        reader,
                        identity,
                        work.object,
                        work.replica,
                    )?;
                    if authority.permit == Some(work.permit) && authority.runnable {
                        return Err(ErrorCode::VolumeWriterBusy.into());
                    }
                    detach(&mut plan, reader, object, &mut copy)?;
                    write_floor(&mut plan, object, copy, false);
                    bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
                    publish(&mut plan, object, value, Some(copy))?;
                    return Ok(plan);
                }
            }
            if let Some(dispatch) = copy.dispatch {
                if dispatch.operation == operation {
                    if matches!(operation, VolumeOperation::Attach { .. }) {
                        attach_authority(reader, &copy)?;
                    }
                    return Ok(Plan::new(Applied::VolumeDispatch(dispatch)));
                }
                return Err(ErrorCode::VolumeNotReady.into());
            }
            let dispatch = begin(&mut plan, reader, &value, &mut copy, operation)?;
            if matches!(
                operation,
                VolumeOperation::Detach | VolumeOperation::ResolveDetach { .. }
            ) {
                write_floor(&mut plan, object, copy, false);
                bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
            }
            stage(&mut plan, VolumeCopyKey::new(object), Some(copy));
            plan.outcome = Applied::VolumeDispatch(dispatch);
        }
        ReportVolume { report, .. } => {
            let mut copy = stored_copy.ok_or(ErrorCode::VolumeReportAuthority)?;
            let before = copy;
            if apply_report(&mut plan, reader, object, &value, &mut copy, report)? {
                plan = release_copy(reader, copy, command.at)?;
                finish_delete(&mut plan, reader, object, &value)?;
            } else {
                if copy.attachment != before.attachment
                    || copy.answered_epoch != before.answered_epoch
                {
                    write_floor(&mut plan, object, copy, false);
                    bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
                }
                publish(&mut plan, object, value, Some(copy))?;
            }
        }
        _ => return Err(StoreError::Corrupt.into()),
    }
    Ok(plan)
}

fn live_copy_node(reader: &impl Reader, copy: VolumeCopy) -> Decision<Node> {
    mutation::cluster_view::node_at(reader, copy.node).map_err(|error| match error {
        Failure::Rejected(_) => ErrorCode::VolumeNotReady.into(),
        other => other,
    })
}

fn volume_grow_error(error: Failure) -> Failure {
    match error {
        Failure::Rejected(ErrorCode::InsufficientCpu) => ErrorCode::BudgetCpuExceeded.into(),
        Failure::Rejected(ErrorCode::InsufficientMemory) => ErrorCode::BudgetMemoryExceeded.into(),
        Failure::Rejected(ErrorCode::InsufficientDisk) => ErrorCode::BudgetDiskExceeded.into(),
        Failure::Rejected(ErrorCode::InsufficientGpuMemory) => {
            ErrorCode::BudgetGpuMemoryExceeded.into()
        }
        Failure::Rejected(ErrorCode::InsufficientFailoverReserve) => {
            ErrorCode::InvalidFailoverReserve.into()
        }
        other => other,
    }
}

fn release_copy(reader: &impl Reader, copy: VolumeCopy, at: Timestamp) -> Decision<Plan> {
    let node = if copy.stale {
        match required(reader, obj(Collection::Nodes, copy.node.node_id))? {
            Resource::Node(node) => node,
            _ => return Err(StoreError::Corrupt.into()),
        }
    } else {
        live_copy_node(reader, copy)?
    };
    // Each caller replaces its plan with this one and sets the outcome.
    let mut plan = Plan::new(Applied::Empty);
    ClusterReservations::new(reader, at).release_volume(
        &mut plan,
        &node,
        copy.id,
        copy.reserved_bytes,
    )?;
    Ok(plan)
}

fn begin(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &Volume,
    copy: &mut VolumeCopy,
    operation: VolumeOperation,
) -> Decision<VolumeDispatch> {
    use VolumeOperation::*;
    let attachment = copy.attachment;
    let path_proof = volume_detach_proof_id(volume_object(value.project, value.id), copy);
    let allowed = match operation {
        Provision => {
            value.state == VolumeState::Desired
                && (!copy.provision_started
                    || (!copy.provisioned && copy.refusal == Some(VolumeRefusal::Missing)))
                && !copy.ownership_uncertain
                && attachment.is_none()
        }
        Grow => {
            value.state == VolumeState::Desired
                && attachment.is_none()
                && copy
                    .observed_bytes
                    .is_some_and(|bytes| bytes < value.spec.size_bytes)
        }
        Attach { .. } => {
            value.state == VolumeState::Desired
                && copy.observed_bytes == Some(value.spec.size_bytes)
                && attachment.is_some_and(|a| a.first_dispatch.is_none() && !a.held)
        }
        Detach | ResolveDetach { .. } => {
            if let Some(attachment) = attachment {
                !matches!(operation, ResolveDetach { proof_id } if proof_id.is_nil() || path_proof.is_some_and(|expected| proof_id != expected))
                    && attachment.first_dispatch.is_some()
                    && consumer_stopped(reader, attachment.work)?
            } else {
                false
            }
        }
        Delete => value.state == VolumeState::Deleting && attachment.is_none(),
        Observe => true,
    };
    if !allowed {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    let key = OperationSequenceKey::new(copy.node.node_id);
    let previous = view(reader).get(&key)?.unwrap_or(0);
    let operation_id = previous
        .checked_add(1)
        .filter(|id| *id <= MAX_API_INTEGER)
        .ok_or(StoreError::Corrupt)?;
    if operation == Provision {
        copy.provision_started = true;
    }
    if let Attach { exposure } = operation {
        copy.engine_consumer = volume_consumer_id(attach_authority(reader, copy)?);
        let attachment = copy.attachment.as_mut().ok_or(StoreError::Corrupt)?;
        attachment.exposure = Some(exposure);
        attachment.first_dispatch = Some(operation_id);
    }
    let dispatch = VolumeDispatch {
        engine_generation: copy.engine_generation,
        engine_consumer: copy.engine_consumer,
        operation_id,
        generation: value.generation,
        epoch: copy.epoch,
        consumer: attachment.map(|a| a.work),
        operation,
        proof_id: match operation {
            Detach => path_proof,
            ResolveDetach { proof_id } => Some(proof_id),
            _ => None,
        },
        size_bytes: matches!(operation, Provision | Grow).then_some(copy.reserved_bytes),
    };
    copy.dispatch = Some(dispatch);
    if matches!(operation, Detach | ResolveDetach { .. }) {
        copy.attachment
            .as_mut()
            .ok_or(StoreError::Corrupt)?
            .attached = false;
    }
    stage(plan, key, operation_id);
    Ok(dispatch)
}

fn attach_authority(reader: &impl Reader, copy: &VolumeCopy) -> Decision<PermanentWork> {
    let work = copy.attachment.ok_or(StoreError::Corrupt)?.work;
    let authority = permanent::execution_authority(
        reader,
        Identity::Node(copy.node),
        work.object,
        work.replica,
    )?;
    let volumes = authority_requirements(reader, &authority, work.replica)?;
    if authority.permit != Some(work.permit)
        || !authority.runnable
        || matches!(volumes.access, VolumeAccess::Blocked(_))
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    Ok(work)
}

pub(super) fn consumer_stopped(reader: &impl Reader, work: PermanentWork) -> StorageResult<bool> {
    // Compared as stored, so a row of another shape reads as not stopped.
    let key = ConsumerStoppedKey::new(work.permit.id).record_key();
    Ok(view(reader).committed().get(&key)? == Some(Record::ExecutionRevision(work.permit.id)))
}

fn detach(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    copy: &mut VolumeCopy,
) -> Decision<()> {
    let work = copy.attachment.take().ok_or(StoreError::Corrupt)?.work;
    let mut objects = execution_volumes(reader, work)?;
    objects.retain(|entry| *entry != object);
    if objects.is_empty() {
        stage(plan, ConsumerStoppedKey::new(work.permit.id), None);
    }
    stage(
        plan,
        ExecutionVolumesKey::new(work.permit.id),
        (!objects.is_empty()).then_some(objects),
    );
    Ok(())
}

fn apply_report(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &Volume,
    copy: &mut VolumeCopy,
    report: VolumeReport,
) -> Decision<bool> {
    let Some(dispatch) = copy.dispatch else {
        return Err(ErrorCode::VolumeReportStale.into());
    };
    if copy.id != report.copy_id
        || value.generation != report.generation
        || copy.epoch != report.epoch
        || dispatch.operation_id != report.operation_id
        || dispatch.consumer != report.consumer
        || report.sequence <= copy.observed_sequence
        || report.sequence > MAX_API_INTEGER
    {
        return Err(ErrorCode::VolumeReportStale.into());
    }
    let result = match (dispatch.operation, report.event) {
        (VolumeOperation::Provision, VolumeEvent::Provisioned { size_bytes })
        | (VolumeOperation::Grow, VolumeEvent::Grown { size_bytes })
            if Some(size_bytes) == dispatch.size_bytes =>
        {
            copy.observed_bytes = Some(size_bytes);
            copy.provisioned = true;
            copy.ownership_uncertain = false;
            copy.refusal = None;
            if dispatch.operation == VolumeOperation::Provision {
                copy.answered_epoch = Some(copy.epoch);
            }
            false
        }
        (VolumeOperation::Attach { .. }, VolumeEvent::Attached) => {
            copy.attachment
                .as_mut()
                .ok_or(StoreError::Corrupt)?
                .attached = true;
            copy.refusal = None;
            copy.answered_epoch = Some(copy.epoch);
            false
        }
        (
            VolumeOperation::Detach | VolumeOperation::ResolveDetach { .. },
            VolumeEvent::Detached { proof_id },
        ) if proof_id == dispatch.proof_id => {
            detach(plan, reader, object, copy)?;
            copy.refusal = None;
            copy.ownership_uncertain = false;
            false
        }
        (
            VolumeOperation::Attach { .. }
            | VolumeOperation::Detach
            | VolumeOperation::ResolveDetach { .. },
            VolumeEvent::DetachUnknown,
        ) => {
            copy.attachment.as_mut().ok_or(StoreError::Corrupt)?.held = true;
            false
        }
        (_, VolumeEvent::Refused { reason }) => {
            if reason == VolumeRefusal::NeverAttached {
                let Some(attachment) = copy.attachment.as_mut().filter(|attachment| {
                    !attachment.attached
                        && matches!(dispatch.operation, VolumeOperation::Attach { .. })
                }) else {
                    return Err(ErrorCode::VolumeReportStale.into());
                };
                attachment.refused_without_holder = true;
            }
            copy.refusal = Some(reason);
            if !matches!(
                reason,
                VolumeRefusal::Rejected | VolumeRefusal::NeverAttached
            ) {
                copy.observed_bytes = None;
                copy.ownership_uncertain = reason != VolumeRefusal::Missing || copy.provisioned;
            }
            if let Some(attachment) = &mut copy.attachment {
                attachment.held = true;
            }
            false
        }
        (VolumeOperation::Observe, VolumeEvent::Observed { state, size_bytes }) => {
            let detached = match copy.attachment {
                None => true,
                // A grant alone has not given the engine a holder.
                Some(attachment)
                    if attachment.first_dispatch.is_none()
                        && !attachment.attached
                        && state == VolumeEngineState::Ready
                        && size_bytes == Some(copy.reserved_bytes) =>
                {
                    true
                }
                Some(attachment)
                    if attachment.refused_without_holder
                        && state == VolumeEngineState::Ready
                        && size_bytes == Some(copy.reserved_bytes)
                        && consumer_stopped(reader, attachment.work)? =>
                {
                    // There was no engine holder. The owned observation and
                    // committed stop allow the claim to close.
                    detach(plan, reader, object, copy)?;
                    true
                }
                Some(_) => false,
            };
            if state == VolumeEngineState::Ready
                && copy.provision_started
                && detached
                && size_bytes.is_some_and(|bytes| {
                    validate_size(bytes).is_ok() && bytes <= copy.reserved_bytes
                })
            {
                if let Some(attachment) = &mut copy.attachment {
                    attachment.held = false;
                }
                copy.observed_bytes = size_bytes;
                copy.provisioned = true;
                copy.ownership_uncertain = false;
                copy.refusal = None;
            } else if state == VolumeEngineState::Missing
                && !copy.provisioned
                && copy.attachment.is_none()
            {
                copy.ownership_uncertain = false;
                if copy.provision_started {
                    copy.refusal = Some(VolumeRefusal::Missing);
                }
            } else if state == VolumeEngineState::AttachedLive
                && size_bytes == Some(copy.reserved_bytes)
                && copy
                    .attachment
                    .is_some_and(|attachment| attachment.attached)
            {
                copy.attachment.as_mut().ok_or(StoreError::Corrupt)?.held = false;
                copy.observed_bytes = size_bytes;
                copy.ownership_uncertain = false;
                copy.refusal = None;
            } else {
                copy.observed_bytes = None;
                if let Some(attachment) = &mut copy.attachment {
                    attachment.held = true;
                } else {
                    copy.ownership_uncertain = true;
                }
            }
            false
        }
        (VolumeOperation::Delete, VolumeEvent::Deleted) if copy.attachment.is_none() => true,
        _ => return Err(ErrorCode::VolumeReportStale.into()),
    };
    copy.observed_sequence = report.sequence;
    copy.dispatch = None;
    Ok(result)
}
