use crate::apply::mutation::PlacementHolds;
use crate::apply::network::Gate;
use crate::apply::permanent::TenantQuota;
use crate::apply::*;
use canaveral_domain_container::eligible;
use std::collections::BTreeMap;

pub(in crate::apply) const IMAGE_RESOLUTION_UNCONFIRMED: &str = "registry_resolution_unconfirmed";

fn value_reservation(
    reader: &impl Reader,
    workload_id: Uuid,
) -> StorageResult<Option<PermanentReservation>> {
    match reader.get(&RecordKey::PermanentReservation(workload_id))? {
        Some(Record::PermanentReservation(reservation)) => Ok(Some(reservation)),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

fn service(reader: &impl Reader, object: Object) -> Decision<(PermanentResource, ServiceSpec)> {
    let value = permanent::row(reader, object)?;
    let PermanentConfig::Service(spec) = value.spec.workload.clone() else {
        return Err(ErrorCode::InvalidRequest.into());
    };
    Ok((value, spec))
}

fn admitted(
    reader: &impl Reader,
    node: &Node,
    clock: u64,
    controller: NodeActor,
    time: PlacementTime,
) -> StorageResult<bool> {
    network::mesh_admitted(reader, node, clock, Gate::Controller { controller, time })
}

fn registry_allowed(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    project: ProjectScope,
) -> Decision<bool> {
    Ok(quota
        .limits(reader, EphemeralScope::Project { project })?
        .image_sources
        .contains(&ImageSource::Registry))
}

fn choose(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    controller: NodeActor,
    object: Object,
    replica: u16,
    value: &PermanentResource,
    time: PlacementTime,
) -> Decision<PlacementDecision> {
    let blocked = |reason| PlacementDecision::Blocked {
        reason,
        preemption: None,
    };
    if value.state != PermanentState::Desired
        || replica >= value.spec.replica_count()
        || permanent::protection(reader, object)? != PermanentProtection::Local
        || permanent::restart_blocked(reader, object, replica, value.generation)?
    {
        return Ok(blocked(ErrorCode::PermanentBusy));
    }
    let clock = maintenance::clock(reader)?.at;
    let assignment = permanent_assignment(object, replica);
    let VolumesPlacement {
        required,
        blocked: volume_block,
    } = volume_target(reader, value, replica)?;
    if let Some(reason) = volume_block {
        return Ok(blocked(reason));
    }
    let held = replicas_by_node(reader, object, value, replica)?;
    let mut candidates = Vec::new();
    for node in nodes(reader)? {
        let gate = Gate::Controller { controller, time };
        if let HostVerdict::Candidate(explanation) = host_verdict(
            reader, holds, &node, value, assignment, required, clock, gate,
        )? {
            candidates.push((explanation, held.get(&node.id).copied().unwrap_or(0)));
        }
    }
    Ok(crate::cluster::summarize_spread(candidates.into_iter()))
}

fn nodes(reader: &impl Reader) -> StorageResult<Vec<Node>> {
    let mut nodes = Vec::new();
    let mut after = None;
    loop {
        let page = reader.objects(Collection::Nodes, after, 128)?;
        if page.is_empty() {
            return Ok(nodes);
        }
        for (index, record) in page {
            after = Some(index.id);
            if let Record::Resource(Resource::Node(node)) = record {
                nodes.push(node);
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(in crate::apply) enum HostVerdict {
    /// A host the service's organisation must not learn about.
    Hidden,
    Refused(PlacementBlockReason),
    /// Passed every host check; the scheduler explanation says whether its
    /// budget fits.
    Candidate(NodePlacementExplanation),
}

/// Judge one host for one replica slot. Placement takes only candidates;
/// the public status also reads the refusals.
#[allow(clippy::too_many_arguments)]
pub(in crate::apply) fn host_verdict(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    node: &Node,
    value: &PermanentResource,
    assignment: Uuid,
    required: Option<NodeActor>,
    clock: u64,
    gate: Gate,
) -> Decision<HostVerdict> {
    use PlacementBlockReason::*;
    let cluster = &node.cluster;
    let container_role = cluster.roles.host.contains(&HostRole::Container);
    if cluster.tenancy
        != (NodeTenancy::Dedicated {
            organisation_id: value.project.organisation_id,
        })
    {
        // Another organisation's host stays invisible. A shared host that
        // offers containers only says that it is not dedicated.
        return Ok(
            if cluster.tenancy == NodeTenancy::Shared && container_role {
                HostVerdict::Refused(TenancyNotDedicated)
            } else {
                HostVerdict::Hidden
            },
        );
    }
    let actor = NodeActor {
        node_id: node.id,
        incarnation: cluster.incarnation,
    };
    let refusal = if node.inventory.platform != HostPlatform::Linux {
        Some(PlatformUnsupported)
    } else if !container_role {
        Some(RoleMissing)
    } else if cluster.state == NodeState::Joining {
        Some(HostJoining)
    } else if cluster.state == NodeState::Removed {
        Some(HostRemoved)
    } else if cluster.placement.fenced {
        Some(HostFenced)
    } else if cluster.placement.draining {
        Some(HostDraining)
    } else if cluster.identity.enrolment_public_key.is_none() {
        Some(HostNotEnrolled)
    } else if required.is_some_and(|required| required != actor) {
        Some(VolumeHostMismatch)
    } else if !network::mesh_admitted(reader, node, clock, gate)? {
        Some(MeshAdmissionMissing)
    } else {
        None
    };
    debug_assert!(refusal.is_some() || eligible(node, value.project));
    if let Some(reason) = refusal {
        return Ok(HostVerdict::Refused(reason));
    }
    if let Some(reason) = project_network::refusal(reader, value.project, actor, assignment)? {
        return Ok(HostVerdict::Refused(reason));
    }
    let request = value
        .spec
        .placement_for(value.project, node)
        .ok_or(StoreError::Corrupt)?;
    if !holds.allows(reader, node.id, clock, assignment, &request)? {
        return Ok(HostVerdict::Refused(CapacityHeld));
    }
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
    Ok(HostVerdict::Candidate(crate::cluster::explain_node(
        &request,
        PlacementNode {
            node,
            ledger: &ledger,
        },
    )))
}

/// Scheduler refusals left once every host check has passed.
fn allocation_refusal(code: ErrorCode) -> PlacementBlockReason {
    match code {
        ErrorCode::ArchitectureMismatch => PlacementBlockReason::ArchitectureMismatch,
        _ => PlacementBlockReason::InsufficientBudget,
    }
}

/// The public placement step of each desired replica slot, a pure function
/// of committed state. A slot is placed while it holds a reservation for
/// the current generation. Otherwise it is blocked when committed state
/// leaves no host for it, and pending when a host qualifies or the slot is
/// not control's to place now (older reservation, restart policy, failover
/// protection). Among hosts that refuse, the greatest reason in progress
/// order is shown.
pub(in crate::apply) fn replica_steps(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    object: Object,
    value: &PermanentResource,
) -> Decision<Vec<ReplicaSteps>> {
    if value.state != PermanentState::Desired
        || !matches!(value.spec.workload, PermanentConfig::Service(_))
    {
        return Ok(Vec::new());
    }
    let images_pinned = storage::pinned_images(reader, object, value.generation)?.is_some();
    let service_block = if !registry_allowed(reader, quota, value.project)? {
        Some(PlacementBlockReason::ImageSourceNotAllowed)
    } else if !images_pinned
        && value
            .conditions
            .iter()
            .any(|condition| condition.reason == IMAGE_RESOLUTION_UNCONFIRMED)
    {
        Some(PlacementBlockReason::ImagesUnresolved)
    } else {
        None
    };
    let local = permanent::protection(reader, object)? == PermanentProtection::Local;
    let clock = maintenance::clock(reader)?.at;
    let nodes = nodes(reader)?;
    let mut steps = Vec::new();
    for replica in 0..value.spec.replica_count() {
        let reservation = value_reservation(reader, permanent_assignment(object, replica))?;
        let remote_placement = match reservation {
            Some(held) if held.generation == value.generation => RemotePlacementStep::Placed {
                node_id: held.node.node_id,
            },
            Some(_) => RemotePlacementStep::Pending,
            None if !local
                || permanent::restart_blocked(reader, object, replica, value.generation)? =>
            {
                RemotePlacementStep::Pending
            }
            None => match service_block {
                Some(reason) => RemotePlacementStep::Blocked { reason },
                None if !images_pinned => RemotePlacementStep::Pending,
                None => host_step(reader, holds, object, replica, value, &nodes, clock)?,
            },
        };
        steps.push(ReplicaSteps {
            replica,
            remote_placement,
        });
    }
    Ok(steps)
}

fn host_step(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    object: Object,
    replica: u16,
    value: &PermanentResource,
    nodes: &[Node],
    clock: u64,
) -> Decision<RemotePlacementStep> {
    let VolumesPlacement { required, blocked } = volume_target(reader, value, replica)?;
    if blocked.is_some() {
        return Ok(RemotePlacementStep::Blocked {
            reason: PlacementBlockReason::VolumeUnavailable,
        });
    }
    let assignment = permanent_assignment(object, replica);
    // Ranked by whether the host could ever take the replica, then by
    // progress, so a host waiting on admission, a network slot, a hold or
    // budget in use is shown over one that never could.
    let mut shown = None;
    for node in nodes {
        let reason = match host_verdict(
            reader,
            holds,
            node,
            value,
            assignment,
            required,
            clock,
            Gate::Committed,
        )? {
            HostVerdict::Hidden => continue,
            HostVerdict::Refused(reason) => {
                use PlacementBlockReason::*;
                let possible = match reason {
                    ProjectNetworkPoolExhausted
                    | ProjectHostSlicesExhausted
                    | ProjectHostAddressesExhausted
                    | HostProjectNetworkLimit
                    | ProjectNetworkCleanupPending
                    | CapacityHeld => fits_when_empty(value, node)?,
                    _ => !never_eligible(reason),
                };
                (possible, reason)
            }
            HostVerdict::Candidate(NodePlacementExplanation {
                decision: PlacementDecision::Place { .. },
                ..
            }) => return Ok(RemotePlacementStep::Pending),
            HostVerdict::Candidate(NodePlacementExplanation {
                decision: PlacementDecision::Blocked { reason, .. },
                ..
            }) => (fits_when_empty(value, node)?, allocation_refusal(reason)),
        };
        shown = shown.max(Some(reason));
    }
    Ok(RemotePlacementStep::Blocked {
        reason: shown.map_or(PlacementBlockReason::NoEligibleHost, |(_, reason)| reason),
    })
}

/// Host refusals that no change of state, admission or use can lift.
fn never_eligible(reason: PlacementBlockReason) -> bool {
    use PlacementBlockReason::*;
    matches!(
        reason,
        TenancyNotDedicated | PlatformUnsupported | RoleMissing | HostRemoved
    )
}

/// Whether the host could take the replica with nothing reserved on it:
/// false for an architecture mismatch or a budget below the replica.
fn fits_when_empty(value: &PermanentResource, node: &Node) -> Decision<bool> {
    let request = value
        .spec
        .placement_for(value.project, node)
        .ok_or(StoreError::Corrupt)?;
    let empty = CapacityLedger::default();
    Ok(crate::cluster::allocation(
        &request,
        PlacementNode {
            node,
            ledger: &empty,
        },
    )
    .is_ok())
}

/// Add the derived placement status to a service read. A blocked slot also
/// raises one `placement_blocked` condition naming the lowest blocked slot.
pub(in crate::apply) fn project_status(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    permanent::strip_retired_conditions(value);
    value.replica_steps = replica_steps(reader, quota, holds, object, value)?;
    project_attachment_wait(reader, object, value)?;
    if let Some((replica, reason)) =
        value
            .replica_steps
            .iter()
            .find_map(|step| match step.remote_placement {
                RemotePlacementStep::Blocked { reason } => Some((step.replica, reason)),
                _ => None,
            })
    {
        value.conditions.push(PermanentCondition {
            reason: reason.reason().into(),
            message: Some(format!("Replica {replica}")),
            ..PermanentConditionType::PlacementBlocked.condition()
        });
    }
    Ok(())
}

/// A reservation explains where a replica belongs, but a pending volume
/// grant still prevents launch. Report that wait on reads without changing
/// the reservation or inferring host failure from the log stream.
fn project_attachment_wait(
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    // A service with writable volumes has exactly one desired replica.
    let [ReplicaSteps {
        replica,
        remote_placement: RemotePlacementStep::Placed { node_id },
    }] = value.replica_steps.as_slice()
    else {
        return Ok(());
    };
    let volumes = value.spec.volume_ids();
    if volumes.is_empty() {
        return Ok(());
    }
    let Some(permit) = permanent::report_permit(reader, object, *replica)? else {
        return Ok(());
    };
    let work = PermanentWork {
        object,
        replica: *replica,
        permit,
    };
    if permit.generation != value.generation
        || permit.node.node_id != *node_id
        || !storage::has_grants(reader, permit)?
        || storage::consumer_stopped(reader, work)?
    {
        return Ok(());
    }
    let requirements = storage::requirements(
        reader,
        object,
        value.project,
        &volumes,
        *replica,
        Some(permit),
    )?;
    if matches!(requirements.access, VolumeAccess::Blocked(_)) {
        return Ok(());
    }
    // The local reconciler maintains its own conditions. Only a dedicated
    // enrolled worker waits for the remote volume exchange.
    let host = mutation::cluster_view::node_at(reader, permit.node)?;
    if host.cluster.roles.control || !eligible(&host, value.project) {
        return Ok(());
    }
    // A previous refresh can already have recorded a generic wait. Replace
    // it in this view and clear it here as soon as the host confirms.
    let label = format!("Replica {replica}");
    value.conditions.retain(|c| {
        c.kind != PermanentConditionType::VolumeNotReady || c.message.as_ref() != Some(&label)
    });
    if requirements.access == VolumeAccess::Ready || progress(reader, work)?.is_some() {
        return Ok(());
    }
    let clock = maintenance::clock(reader)?.at;
    let wait = if network::mesh_admitted(reader, &host, clock, Gate::Committed)? {
        "is waiting for its assigned node to confirm volume attachment."
    } else {
        "is waiting for contact with the node that holds its volume."
    };
    let mut condition = PermanentConditionType::VolumeNotReady.condition();
    condition.message = Some(format!("{label} {wait}"));
    value.conditions.push(condition);
    Ok(())
}

/// Count the service's other replica slots that hold a committed assignment
/// on each node. A slot counts from the commit of its reservation (admitted)
/// through running, retiring and cleanup until its release prunes the
/// assignment, whatever generation reserved it. Slots of a scale-down that
/// have not been released yet count too. The slot being placed never counts.
/// Everything read here is committed state, so every control node and every
/// replay of `Reserve` derives the same counts.
fn replicas_by_node(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> StorageResult<BTreeMap<Uuid, u16>> {
    let span = permanent::retiring_replica(reader, object, value)?
        .map_or(value.spec.replica_count(), |last| last + 1);
    let mut held = BTreeMap::new();
    for other in (0..span).filter(|other| *other != replica) {
        match reader.get(&RecordKey::AssignmentNode(permanent_assignment(
            object, other,
        )))? {
            Some(Record::AssignmentNode(node)) => *held.entry(node).or_default() += 1,
            None => {}
            _ => return Err(StoreError::Corrupt),
        }
    }
    Ok(held)
}

struct VolumesPlacement {
    required: Option<NodeActor>,
    blocked: Option<ErrorCode>,
}

fn volume_target(
    reader: &impl Reader,
    value: &PermanentResource,
    replica: u16,
) -> Decision<VolumesPlacement> {
    let requirements = storage::requirements(
        reader,
        permanent::resource_object(value),
        value.project,
        &value.spec.volume_ids(),
        replica,
        None,
    )?;
    Ok(VolumesPlacement {
        required: requirements.node,
        blocked: match requirements.access {
            VolumeAccess::Blocked(code) => Some(code),
            _ => None,
        },
    })
}

pub(in crate::apply) fn placement(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    identity: Identity,
    object: Object,
    replica: u16,
    time: PlacementTime,
) -> Decision<View> {
    scheduler_control(reader, identity)?;
    let Identity::Node(controller) = identity else {
        return Err(StoreError::Corrupt.into());
    };
    let (value, _) = service(reader, object)?;
    Ok(View::ServicePlacement {
        images_pinned: storage::pinned_images(reader, object, value.generation)?.is_some(),
        registry_allowed: registry_allowed(reader, quota, value.project)?,
        decision: choose(reader, holds, controller, object, replica, &value, time)?,
    })
}

fn standing(reader: &impl Reader, node: NodeActor) -> Decision<Node> {
    let node = mutation::cluster_view::node_at(reader, node)?;
    if node.cluster.state != NodeState::Active || node.cluster.placement.fenced {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    Ok(node)
}

fn progress(reader: &impl Reader, work: PermanentWork) -> StorageResult<Option<RemoteProgress>> {
    Ok(
        super::progress(&OwnerView::reader(reader), work.object, work.replica)?
            .filter(|progress| progress.work == work),
    )
}

pub(in crate::apply) fn committed_container_work(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    node: &Node,
    project: ProjectScope,
    work: PermanentWork,
    launch: Fingerprint,
) -> StorageResult<bool> {
    if !eligible(node, project) {
        return Ok(false);
    }
    let check = || -> Decision<bool> {
        let view = permanent::execution(
            reader,
            Identity::Node(work.node()),
            work.object,
            work.replica,
        )?;
        Ok(view.runnable
            && view.permit == Some(work.permit)
            && view.reservation
                == Some(PermanentReservation {
                    object: work.object,
                    replica: work.replica,
                    generation: work.generation(),
                    node: work.node(),
                })
            && view.reservation_revision == work.permit.reservation_revision
            && view.resource.project == project
            && view.volumes.access == VolumeAccess::Ready
            && registry_allowed(reader, quota, project)?
            && storage::pinned_images(reader, work.object, work.generation())?.is_some_and(
                |images| container_launch_digest(&view.resource.spec, &images) == launch,
            )
            && progress(reader, work)?.is_some_and(|entry| {
                matches!(
                    entry.result,
                    RemoteResult::Accepted
                        | RemoteResult::Started
                        | RemoteResult::Probe { .. }
                        | RemoteResult::Unknown
                )
            }))
    };
    match check() {
        Ok(result) => Ok(result),
        Err(Failure::Rejected(_)) => Ok(false),
        Err(Failure::Store(error)) => Err(error),
    }
}

fn scaling_down(view: &PermanentExecution, replica: u16) -> bool {
    view.retiring_replica
        .is_some_and(|last| (view.resource.spec.replica_count()..=last).contains(&replica))
}

fn dispatch_host(
    reader: &impl Reader,
    identity: Identity,
    enrolment_key: &str,
    controller: NodeActor,
) -> Decision<(NodeActor, Node)> {
    scheduler_control(reader, Identity::Node(controller))?;
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let node = standing(reader, actor)?;
    if node.cluster.identity.enrolment_public_key.as_deref() != Some(enrolment_key) {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    Ok((actor, node))
}

/// A new host has no run to walk yet: its local pin must be provisioned
/// before placement can issue a permit. Keep this discovery on control and
/// require the same live identity and controller-specific mesh grant.
pub(in crate::apply) fn enrolled_volume_candidate(
    reader: &impl Reader,
    identity: Identity,
    host: NodeActor,
    enrolment_key: &str,
    organisation_id: Uuid,
    time: PlacementTime,
    cursor: Option<LocalVolumeCursor>,
) -> Decision<View> {
    use LocalVolumeCursor::{Organisations, Projects, Volumes};
    let Identity::Node(controller) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let (_, node) = dispatch_host(reader, Identity::Node(host), enrolment_key, controller)?;
    let cluster = &node.cluster;
    if cluster.roles.control
        || !cluster.roles.host.contains(&HostRole::Volume)
        || !cluster.roles.host.contains(&HostRole::Container)
        || cluster.budgets.volume_bytes == 0
        || cluster.placement.draining
        || cluster.tenancy != (NodeTenancy::Dedicated { organisation_id })
        || node.inventory.platform != HostPlatform::Linux
        || !admitted(
            reader,
            &node,
            maintenance::clock(reader)?.at,
            controller,
            time,
        )?
    {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    let cursor = match cursor {
        None => Projects {
            organisation_id,
            after: None,
        },
        Some(
            c @ Projects {
                organisation_id: tenant,
                ..
            },
        ) if tenant == organisation_id => c,
        Some(c @ Volumes { project, .. }) if project.organisation_id == organisation_id => c,
        _ => return Err(ErrorCode::InvalidRequest.into()),
    };
    Ok(match storage::pinned_candidate(reader, host, cursor)? {
        View::LocalVolumeCandidate {
            next: Some(Organisations { .. }),
            ..
        } => View::LocalVolumeCandidate {
            object: None,
            next: None,
        },
        page => page,
    })
}

/// Walk the same node index as dispatch, without treating a volume request
/// as permission to start a replica. Each read examines at most one run.
pub(in crate::apply) fn volume_work(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    identity: Identity,
    after: Option<Uuid>,
    enrolment_key: &str,
    controller: NodeActor,
    time: PlacementTime,
) -> Decision<View> {
    let (actor, node) = dispatch_host(reader, identity, enrolment_key, controller)?;
    let Some((index, record)) = reader
        .objects(Collection::PermanentRuns { node: actor }, after, 1)?
        .pop()
    else {
        return Ok(View::RemoteVolumeWork {
            step: None,
            next_after: None,
        });
    };
    let step = match record {
        Record::PermanentWork(work) if work.node() == actor => match work.object.collection {
            Collection::Permanent {
                resource_kind: PermanentKind::Service,
                ..
            } => {
                let view = permanent::execution(reader, identity, work.object, work.replica)?;
                if view.permit != Some(work.permit)
                    || !eligible(&node, view.resource.project)
                    || !admitted(
                        reader,
                        &node,
                        maintenance::clock(reader)?.at,
                        controller,
                        time,
                    )?
                {
                    None
                } else {
                    volume_step(reader, quota, work, &view)?
                }
            }
            _ => None,
        },
        Record::PermanentCleanupRun { .. } => None,
        _ => return Err(StoreError::Corrupt.into()),
    };
    Ok(View::RemoteVolumeWork {
        step: step.map(Box::new),
        next_after: Some(index.id),
    })
}

fn volume_step(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    work: PermanentWork,
    view: &PermanentExecution,
) -> Decision<Option<RemoteVolumeWork>> {
    let Some(run) = view.runs.iter().find(|run| run.work == work) else {
        return Ok(None);
    };
    let grants = &view.granted_volumes;
    if !view.runnable {
        // A superseded or uncertain run alone is not proof of stop. Read the
        // original permit's grants, since its replacement can name other disks.
        if grants.is_empty() || !storage::consumer_stopped(reader, work)? {
            return Ok(None);
        }
        return Ok(storage::service_copies(reader, work, grants)?
            .map(|copies| RemoteVolumeWork::Release { work, copies }));
    }
    if view.volumes.access != VolumeAccess::RequiresAttachment
        || view.volumes.node != Some(work.node())
        || run.hold.is_some()
        || run.first_dispatch.is_some()
        || run.sample.is_some()
        || progress(reader, work)?.is_some()
        || !registry_allowed(reader, quota, view.resource.project)?
        || storage::pinned_images(reader, work.object, work.generation())?.is_none()
    {
        return Ok(None);
    }
    let PermanentConfig::Service(service) = &view.resource.spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    // ID-only references are still readable, but the runner cannot bind
    // them. Avoid taking a writer for an unlaunchable service.
    if service
        .containers
        .iter()
        .flat_map(|c| &c.volumes)
        .any(|v| v.destination.is_none())
    {
        return Ok(None);
    }
    let mut missing = view.resource.spec.volume_ids();
    for grant in grants {
        if *grant != volume_object(view.resource.project, grant.id) || !missing.remove(&grant.id) {
            return Err(StoreError::Corrupt.into());
        }
    }
    if !missing.is_empty() {
        return Ok(Some(RemoteVolumeWork::Grant { work }));
    }
    Ok(storage::service_copies(reader, work, grants)?
        .map(|copies| RemoteVolumeWork::Prepare { work, copies }))
}

pub(in crate::apply) fn dispatch(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    identity: Identity,
    after: Option<Uuid>,
    enrolment_key: &str,
    controller: NodeActor,
    time: PlacementTime,
) -> Decision<View> {
    let (actor, node) = dispatch_host(reader, identity, enrolment_key, controller)?;
    let collection = Collection::PermanentRuns { node: actor };
    let page = reader.objects(collection, after, 1)?;
    let Some((index, record)) = page.into_iter().next() else {
        return Ok(View::RemoteDispatch {
            dispatch: None,
            next_after: None,
        });
    };
    let Record::PermanentWork(work) = record else {
        return Err(StoreError::Corrupt.into());
    };
    let view = permanent::execution(reader, identity, work.object, work.replica)?;
    let previous = progress(reader, work)?;
    let superseded = work.generation() < view.resource.generation;
    let cleanup_only = superseded || scaling_down(&view, work.replica);
    // Keep polling a retiring permit for cleanup. Its dispatch carries no
    // launch images. The host reads only its durable terminal result.
    let retiring = (cleanup_only || view.resource.state == PermanentState::Deleting)
        && previous.is_some_and(|entry| {
            matches!(
                entry.result,
                RemoteResult::Accepted
                    | RemoteResult::Started
                    | RemoteResult::Probe { .. }
                    | RemoteResult::Unknown
            )
        });
    let dispatch = if (retiring
        || (view.runnable
            && view.volumes.access == VolumeAccess::Ready
            && registry_allowed(reader, quota, view.resource.project)?))
        && view.permit == Some(work.permit)
        && eligible(&node, view.resource.project)
        && admitted(
            reader,
            &node,
            maintenance::clock(reader)?.at,
            controller,
            time,
        )? {
        let images = if cleanup_only {
            Some(ServiceImages::new())
        } else {
            storage::pinned_images(reader, work.object, work.generation())?
        };
        images.map(|images| {
            Box::new(RemoteDispatch {
                work,
                assignment_id: permanent_assignment(work.object, work.replica),
                spec: view.resource.spec,
                images,
                progress: previous,
            })
        })
    } else {
        None
    };
    Ok(View::RemoteDispatch {
        dispatch,
        next_after: Some(index.id),
    })
}

fn nested(command: &CommandV2, mutation: Mutation) -> CommandV2 {
    CommandV2 {
        mutation,
        ..command.clone()
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    identity: Identity,
    command: &CommandV2,
    controller: NodeActor,
    time: PlacementTime,
    action: &RemotePlacement,
) -> Decision<Plan> {
    use RemotePlacement::*;
    if !matches!(identity, Identity::Internal) {
        return Err(ErrorCode::Forbidden.into());
    }
    let identity = Identity::Node(controller);
    scheduler_control(reader, identity)?;
    if let Report {
        progress,
        enrolment_key,
    } = action
    {
        return report(
            reader,
            quota,
            command,
            *progress,
            enrolment_key,
            controller,
            time,
        );
    }
    let clock = maintenance::clock(reader)?.at;
    let mut plan = Plan::new(Applied::Empty);
    match *action {
        AttestMesh {
            node,
            identity_revision,
            expires_at,
            observed,
        } => {
            let target = standing(reader, node)?;
            network::attest_mesh(
                &mut plan,
                controller,
                time,
                clock,
                &target,
                node,
                identity_revision,
                expires_at,
                observed,
            )?;
        }
        ResolveImages {
            object,
            generation,
            ref images,
        } => {
            let (mut value, spec) = service(reader, object)?;
            if value.generation != generation || value.state != PermanentState::Desired {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            let before = storage::pinned_images(reader, object, generation)?;
            if let Some(known) = before {
                if images.as_ref() != Some(&known) {
                    return Err(ErrorCode::OperationConflict.into());
                }
                return Ok(plan);
            }
            let reason = IMAGE_RESOLUTION_UNCONFIRMED;
            if let Some(images) = images {
                let ids: std::collections::BTreeSet<_> = spec
                    .containers
                    .iter()
                    .map(|container| container.image.id)
                    .collect();
                if !registry_allowed(reader, quota, value.project)?
                    || !images.keys().copied().eq(ids)
                    || images
                        .values()
                        .any(|image| !image.valid(&spec.architecture))
                {
                    return Err(ErrorCode::InvalidRequest.into());
                }
                storage::pin_images(&mut plan, object, generation, images.clone());
                value
                    .conditions
                    .retain(|condition| condition.reason != reason);
                permanent::publish(&mut plan, object, value)?;
            } else if !value
                .conditions
                .iter()
                .any(|condition| condition.reason == reason)
            {
                value.conditions.push(PermanentCondition {
                    reason: reason.into(),
                    ..PermanentConditionType::ReferenceUnresolved.condition()
                });
                permanent::publish(&mut plan, object, value)?;
            }
        }
        Reserve {
            object,
            replica,
            generation,
            node,
            ledger_revision,
        } => {
            let (value, _) = service(reader, object)?;
            if value.generation != generation
                || storage::pinned_images(reader, object, generation)?.is_none()
                || !registry_allowed(reader, quota, value.project)?
            {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            if !matches!(
                choose(reader, holds, controller, object, replica, &value, time)?,
                PlacementDecision::Place { node: selected, expected_revision, .. }
                    if selected == node && expected_revision == ledger_revision
            ) {
                return Err(ErrorCode::NoEligibleNode.into());
            }
            plan = mutation::prepare(
                reader,
                identity,
                &nested(
                    command,
                    Mutation::AssignPermanent {
                        object,
                        replica,
                        generation,
                        node,
                        expected_revision: ledger_revision,
                    },
                ),
            )?;
            project_network::reserve(
                &mut plan,
                reader,
                value.project,
                node,
                permanent_assignment(object, replica),
            )?;
        }
        Offer {
            object,
            replica,
            generation,
            node,
        } => {
            let (value, _) = service(reader, object)?;
            if let Some(permit) = permanent::report_permit(reader, object, replica)? {
                let work = PermanentWork {
                    object,
                    replica,
                    permit,
                };
                if permit.node == node && permit.generation == generation {
                    let receipt = progress(reader, work)?;
                    let ready_to_clean = if let Some(entry) = receipt {
                        matches!(
                            entry.result,
                            RemoteResult::Exited { .. }
                                | RemoteResult::Refused { .. }
                                | RemoteResult::Absent
                        )
                    } else {
                        generation < value.generation
                            || value.state == PermanentState::Deleting
                            || (replica >= value.spec.replica_count()
                                && permanent::retiring_replica(reader, object, &value)?
                                    .is_some_and(|last| replica <= last))
                    };
                    if ready_to_clean {
                        permanent::clean_retired_remote_run(
                            &mut plan, reader, value, work, receipt,
                        )?;
                    }
                }
                return Ok(plan);
            }
            let target = standing(reader, node)?;
            if value.generation != generation
                || !eligible(&target, value.project)
                || storage::pinned_images(reader, object, generation)?.is_none()
                || !admitted(reader, &target, clock, controller, time)?
                || !registry_allowed(reader, quota, value.project)?
            {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            plan = permanent::prepare(
                reader,
                quota,
                identity,
                &nested(
                    command,
                    Mutation::PermitPermanentReport {
                        object,
                        replica,
                        generation,
                        node,
                    },
                ),
            )?;
            let Applied::PermanentPermit(permit) = plan.outcome else {
                return Err(StoreError::Corrupt.into());
            };
            let work = PermanentWork {
                object,
                replica,
                permit,
            };
            permanent::track_offer(&mut plan, reader, work)?;
        }
        Release { object, replica } => {
            let (value, _) = service(reader, object)?;
            let workload_id = permanent_assignment(object, replica);
            let reservation = value_reservation(reader, workload_id)?;
            let deleting = value.state == PermanentState::Deleting;
            let retiring = permanent::retiring_replica(reader, object, &value)? == Some(replica);
            let superseded = value.state == PermanentState::Desired
                && reservation.is_some_and(|held| held.generation < value.generation);
            // The restart policy declined another execution at this
            // generation, so nothing will reuse the host's reservation.
            let suppressed = value.state == PermanentState::Desired
                && reservation.is_some_and(|held| held.generation == value.generation)
                && permanent::restart_suppressed(reader, object, replica, value.generation)?;
            if !retiring
                && (!(deleting || superseded || suppressed)
                    || replica >= value.spec.replica_count())
            {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            // Unassign can accept committed stop evidence with a permit
            // still present. Remote release waits for the run cleanup too.
            if permanent::report_permit(reader, object, replica)?.is_some() {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if let Some(reservation) = reservation {
                let ledger = mutation::cluster_view::ledger(
                    &OwnerView::reader(reader),
                    reservation.node.node_id,
                )?;
                return mutation::prepare(
                    reader,
                    identity,
                    &nested(
                        command,
                        Mutation::Unassign {
                            node: reservation.node,
                            expected_revision: ledger.revision,
                            workload_id,
                        },
                    ),
                );
            }
            if retiring {
                return permanent::prepare(
                    reader,
                    quota,
                    identity,
                    &nested(
                        command,
                        Mutation::FinishServiceScaleDown { object, replica },
                    ),
                );
            }
            if deleting && replica + 1 == value.spec.replica_count() {
                return mutation::prepare(
                    reader,
                    identity,
                    &nested(command, Mutation::ConfirmPermanentRemoval { object }),
                );
            }
        }
        ActivateNetwork {
            project,
            node,
            generation,
            range_base,
            range_prefix,
        } => {
            project_network::check_activation_range(range_base, range_prefix)?;
            let host = standing(reader, node)?;
            project_network::acknowledge_activation(
                &mut plan,
                reader,
                &host,
                eligible(&host, project),
                project,
                node,
                generation,
            )?;
        }
        ReleaseNetworkAddress {
            project,
            node,
            generation,
            retirement,
        } => {
            mutation::cluster_view::node_at(reader, node)?;
            project_network::acknowledge_address_release(
                &mut plan, reader, project, node, generation, retirement,
            )?;
        }
        ReleaseNetwork {
            project,
            node,
            generation,
        } => {
            mutation::cluster_view::node_at(reader, node)?;
            project_network::acknowledge_release(&mut plan, reader, project, node, generation)?;
        }
        Report { .. } => unreachable!(),
    }
    Ok(plan)
}

/// Retire the work's live protected admission in this transaction. Cluster
/// owns the admission and names the record; Container only applies it.
fn retire_admission(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<()> {
    if let Some(staged) = crate::cluster_records::container_admission_retirement(reader, work)? {
        plan.stage(staged);
    }
    Ok(())
}

fn report(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    command: &CommandV2,
    next: RemoteProgress,
    enrolment_key: &str,
    controller: NodeActor,
    time: PlacementTime,
) -> Decision<Plan> {
    let work = next.work;
    let node = standing(reader, work.node())?;
    if node.cluster.identity.enrolment_public_key.as_deref() != Some(enrolment_key) {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let previous = progress(reader, work)?;
    let reported_result = next.result;
    // A terminal receipt accounts for cleanup, but a newly reported exit
    // after committed retirement cannot decide this replica's restart policy.
    let next = if previous != Some(next)
        && matches!(next.result, RemoteResult::Exited { .. })
        && crate::cluster_records::retired_container_execution(reader, work)?.is_some()
    {
        RemoteProgress {
            result: RemoteResult::Absent,
            ..next
        }
    } else {
        next
    };
    if previous == Some(next)
        && matches!(
            next.result,
            RemoteResult::Exited { .. } | RemoteResult::Refused { .. } | RemoteResult::Absent
        )
    {
        let mut plan = Plan::new(Applied::Empty);
        retire_admission(&mut plan, reader, work)?;
        return Ok(plan);
    }
    let identity = Identity::Node(work.node());
    let view = permanent::execution(reader, identity, work.object, work.replica)?;
    let superseded = work.generation() < view.resource.generation;
    if view.permit != Some(work.permit)
        || work.generation() > view.resource.generation
        || crate::cluster_records::execution_standing(reader, &node, work.node(), work.permit.id)?
            .execution_fenced
        || (!superseded
            && storage::pinned_images(reader, work.object, work.generation())?.is_none())
        || !eligible(&node, view.resource.project)
    {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    // Deletion and an edit withdraw renewal. The host still reports how the exact
    // dispatched permit ended: unknown keeps it held and a proven absence
    // retires it so deletion can finish. Started and probe reports are
    // acknowledged without a transition.
    let retiring = (superseded
        || view.resource.state == PermanentState::Deleting
        || scaling_down(&view, work.replica))
        && previous.is_some()
        && matches!(
            next.result,
            RemoteResult::Started
                | RemoteResult::Probe { .. }
                | RemoteResult::Unknown
                | RemoteResult::Absent
                | RemoteResult::Exited { .. }
                | RemoteResult::Refused { .. }
        );
    if !view.runnable && !retiring {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    if previous == Some(next) {
        return Ok(Plan::new(Applied::Empty));
    }
    if next.sequence != previous.map_or(1, |previous| previous.sequence.saturating_add(1))
        || next.sequence > MAX_API_INTEGER
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    use RemoteResult::*;
    if retiring && matches!(next.result, Started | Probe { .. }) {
        return Ok(Plan::new(Applied::Empty));
    }
    if let Exited { container, .. } = reported_result {
        let PermanentConfig::Service(spec) = &view.resource.spec.workload else {
            return Err(StoreError::Corrupt.into());
        };
        let count = if superseded {
            MAX_SERVICE_CONTAINERS
        } else {
            spec.containers.len()
        };
        if usize::from(container) >= count {
            return Err(ErrorCode::InvalidRequest.into());
        }
    }
    let update = |update| Mutation::UpdatePermanentRun { work, update };
    let mutation = match (previous.map(|previous| previous.result), next.result) {
        (None, Accepted)
            if view.volumes.access == VolumeAccess::Ready
                && admitted(
                    reader,
                    &node,
                    maintenance::clock(reader)?.at,
                    controller,
                    time,
                )?
                && registry_allowed(reader, quota, view.resource.project)? =>
        {
            update(PermanentRunUpdate::MarkDispatched {
                operation_id: permanent::remote_operation(work),
                unstarted: true,
            })
        }
        (Some(Accepted | Started | Probe { .. } | Unknown), Started) => {
            update(PermanentRunUpdate::Observe(PermanentObservation {
                sequence: next.sequence,
                exits: 0,
                restarts: 0,
                uncertain_if_live: true,
                state: PermanentObservationState::Running { ready: true },
            }))
        }
        (Some(Started | Probe { .. }), Probe { sample }) => Mutation::ReportServiceProbe {
            work,
            report: sample,
        },
        (
            Some(Accepted | Started | Probe { .. } | Unknown),
            Exited {
                container,
                exit_status,
            },
        ) if !retiring => {
            let mut plan = Plan::new(Applied::Empty);
            permanent::observe_remote_exit(
                &mut plan,
                reader,
                view.resource,
                work,
                next.sequence,
                container,
                exit_status,
            )?;
            retire_admission(&mut plan, reader, work)?;
            plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
            return Ok(plan);
        }
        (Some(Accepted | Started | Probe { .. }), Unknown) => {
            update(PermanentRunUpdate::Hold(PermanentHold::Start))
        }
        (Some(Accepted | Started | Probe { .. } | Unknown), Absent | Exited { .. }) => {
            // Only a cleanup that proved stop, destroy and detach reports
            // absence. It clears a start hold and releases the permit for a
            // fresh offer through the same path as a refused launch.
            let mut value = view.resource;
            let mut plan = Plan::new(Applied::Empty);
            if permanent::retire_absent_remote_run(
                &mut plan,
                reader,
                &mut value,
                work,
                next.sequence,
                false,
            )? {
                permanent::publish(&mut plan, work.object, value)?;
            }
            retire_admission(&mut plan, reader, work)?;
            plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
            return Ok(plan);
        }
        (Some(Accepted), Refused { reason })
        | (
            Some(Unknown),
            Refused {
                reason: reason @ RemoteRefusal::ExecutorRefused,
            },
        ) if view
            .runs
            .iter()
            .any(|run| run.work == work && run.sample.is_none()) =>
        {
            let mut value = view.resource;
            value.conditions.push(PermanentCondition {
                reason: match reason {
                    RemoteRefusal::NoExecutor => "no_executor",
                    RemoteRefusal::ExecutorRefused => "remote_executor_refused",
                }
                .into(),
                message: Some(permanent::refusal_message(work.replica, work.permit.id)),
                ..PermanentConditionType::HostUncertain.condition()
            });
            let mut plan = Plan::new(Applied::Empty);
            permanent::retire_refused_remote_run(&mut plan, reader, &mut value, work)?;
            retire_admission(&mut plan, reader, work)?;
            permanent::publish(&mut plan, work.object, value)?;
            plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
            return Ok(plan);
        }
        _ => return Err(ErrorCode::PermanentReportStale.into()),
    };
    let mut plan = permanent::prepare(reader, quota, identity, &nested(command, mutation))?;
    plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
    Ok(plan)
}
