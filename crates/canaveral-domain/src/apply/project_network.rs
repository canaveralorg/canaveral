use super::*;
use crate::network::{ingress_address_conflicts, Slice, ENDPOINT_OFFSETS, HOST_SLOTS};
use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;

pub fn committed_project_network(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<Option<ProjectNetwork>> {
    match reader.get(&RecordKey::ProjectNetwork(project))? {
        Some(Record::ProjectNetwork(network)) => Ok(Some(network)),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

pub fn committed_host_networks(
    reader: &impl Reader,
    node: Uuid,
) -> StorageResult<Vec<ProjectScope>> {
    match reader.get(&RecordKey::ProjectNetworkHost(node))? {
        Some(Record::ProjectNetworkHost(projects))
            if projects.len() <= MAX_HOST_PROJECT_NETWORKS =>
        {
            Ok(projects)
        }
        None => Ok(Vec::new()),
        _ => Err(StoreError::Corrupt),
    }
}

pub fn host_project_networks(
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<Vec<HostProjectNetwork>> {
    committed_host_networks(reader, node.node_id)?
        .into_iter()
        .map(|project| {
            let network = committed_project_network(reader, project)?.ok_or(StoreError::Corrupt)?;
            let slice = network
                .slices()
                .find(|slice| slice.node == node)
                .ok_or(StoreError::Corrupt)?;
            Ok(HostProjectNetwork {
                project,
                slice,
                retired: network.retired_addresses(node).collect(),
            })
        })
        .collect()
}

/// Resolve only the exact current consumer reservation, and only for the
/// host that runs it.
pub fn project_member_address(
    reader: &impl Reader,
    caller: NodeActor,
    work: PermanentWork,
) -> StorageResult<Option<Ipv4Addr>> {
    if work.node() != caller {
        return Ok(None);
    }
    let Some(project) = work.object.collection.project() else {
        return Ok(None);
    };
    let view = match permanent::execution(
        reader,
        Identity::Node(work.node()),
        work.object,
        work.replica,
    ) {
        Ok(view) => view,
        Err(Failure::Store(error)) => return Err(error),
        Err(Failure::Rejected(_)) => return Ok(None),
    };
    if !view.runnable || view.permit != Some(work.permit) {
        return Ok(None);
    }
    Ok(
        committed_project_network(reader, project)?.and_then(|network| {
            network.address(work.node(), permanent_assignment(work.object, work.replica))
        }),
    )
}

/// Prefixes visible to one host. A host sees only routed, nonempty
/// slices of projects in which that exact incarnation has an active slice.
pub fn routed_project_slices(
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<Vec<ProjectNetworkSlice>> {
    let mut slices = Vec::new();
    for project in committed_host_networks(reader, node.node_id)? {
        let network = committed_project_network(reader, project)?.ok_or(StoreError::Corrupt)?;
        if network
            .slices()
            .any(|slice| slice.node == node && slice.routed && !slice.empty)
        {
            slices.extend(
                network
                    .slices()
                    .filter(|slice| slice.node != node && slice.routed && !slice.empty),
            );
        }
    }
    Ok(slices)
}

fn slots(reader: &impl Reader) -> StorageResult<Vec<u8>> {
    match reader.get(&RecordKey::ProjectNetworkSlots)? {
        Some(Record::ProjectNetworkSlots(slots)) if slots.len() <= 256 => Ok(slots),
        None => Ok(Vec::new()),
        _ => Err(StoreError::Corrupt),
    }
}

enum Allocation {
    Existing { host_slot: u8, offset: u8 },
    NewSlice { project_slot: u8, host_slot: u8 },
}

fn next_address(slice: &Slice) -> Option<u8> {
    let used: BTreeSet<_> = slice.members.values().copied().collect();
    ENDPOINT_OFFSETS
        .clone()
        .find(|offset| !used.contains(offset) && !slice.retired.contains_key(offset))
}

fn allocation(
    reader: &impl Reader,
    network: Option<&ProjectNetwork>,
    node: NodeActor,
    assignment: Uuid,
) -> StorageResult<Result<Allocation, PlacementBlockReason>> {
    use PlacementBlockReason::*;
    if let Some((host_slot, slice)) = network.and_then(|network| network.slice(node.node_id)) {
        if slice.node != node || slice.members.is_empty() {
            return Ok(Err(ProjectNetworkCleanupPending));
        }
        return Ok(slice
            .members
            .get(&assignment)
            .copied()
            .or_else(|| next_address(slice))
            .map(|offset| Allocation::Existing { host_slot, offset })
            .ok_or(ProjectHostAddressesExhausted));
    }
    if committed_host_networks(reader, node.node_id)?.len() == MAX_HOST_PROJECT_NETWORKS {
        return Ok(Err(HostProjectNetworkLimit));
    }
    if let Some(network) = network {
        return Ok((0..HOST_SLOTS)
            .find(|slot| !network.slices.contains_key(slot))
            .map(|host_slot| Allocation::NewSlice {
                project_slot: network.slot,
                host_slot,
            })
            .ok_or(ProjectHostSlicesExhausted));
    }
    let busy: BTreeSet<_> = slots(reader)?.into_iter().collect();
    Ok((0..=u8::MAX)
        .find(|slot| !busy.contains(slot))
        .map(|project_slot| Allocation::NewSlice {
            project_slot,
            host_slot: 0,
        })
        .ok_or(ProjectNetworkPoolExhausted))
}

pub(super) fn refusal(
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    assignment: Uuid,
) -> StorageResult<Option<PlacementBlockReason>> {
    let network = committed_project_network(reader, project)?;
    Ok(allocation(reader, network.as_ref(), node, assignment)?.err())
}

/// Append the address reservation to the same atomic plan as placement.
pub(super) fn reserve(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    assignment: Uuid,
) -> Decision<(Ipv4Addr, Version)> {
    reserve_with_error(plan, reader, project, node, assignment, |_| {
        ErrorCode::NoEligibleNode
    })
}

fn reserve_with_error(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    assignment: Uuid,
    refusal: impl FnOnce(PlacementBlockReason) -> ErrorCode,
) -> Decision<(Ipv4Addr, Version)> {
    let network_key = RecordKey::ProjectNetwork(project);
    let mut network = match plan.get(reader, &network_key)? {
        Some(Record::ProjectNetwork(network)) => Some(network),
        None => None,
        _ => return Err(StoreError::Corrupt.into()),
    };
    let allocation = allocation(reader, network.as_ref(), node, assignment)?.map_err(refusal)?;
    let (host_slot, offset) = match allocation {
        Allocation::Existing { host_slot, offset } => (host_slot, offset),
        Allocation::NewSlice {
            project_slot,
            host_slot,
        } => {
            let generation = match plan.get(reader, &RecordKey::ProjectNetworkSequence)? {
                Some(Record::ExecutionRevision(generation)) => {
                    generation.checked_add(1).ok_or(StoreError::Corrupt)?
                }
                None => 1,
                _ => return Err(StoreError::Corrupt.into()),
            };
            plan.put(
                RecordKey::ProjectNetworkSequence,
                Record::ExecutionRevision(generation),
            );
            let mut projects = committed_host_networks(reader, node.node_id)?;
            projects.push(project);
            plan.put(
                RecordKey::ProjectNetworkHost(node.node_id),
                Record::ProjectNetworkHost(projects),
            );
            if network.is_none() {
                let mut busy = slots(reader)?;
                busy.push(project_slot);
                plan.put(
                    RecordKey::ProjectNetworkSlots,
                    Record::ProjectNetworkSlots(busy),
                );
            }
            network
                .get_or_insert_with(|| ProjectNetwork {
                    slot: project_slot,
                    slices: BTreeMap::new(),
                })
                .slices
                .insert(
                    host_slot,
                    Slice {
                        node,
                        generation,
                        members: BTreeMap::new(),
                        routed: false,
                        retired: BTreeMap::new(),
                    },
                );
            (host_slot, ENDPOINT_OFFSETS.start)
        }
    };
    let mut network = network.ok_or(StoreError::Corrupt)?;
    let address = (network.base(host_slot) + u32::from(offset)).into();
    let slice = network
        .slices
        .get_mut(&host_slot)
        .ok_or(StoreError::Corrupt)?;
    slice.members.insert(assignment, offset);
    let generation = slice.generation;
    plan.put(network_key, Record::ProjectNetwork(network));
    Ok((address, generation))
}

/// What a feature asks Network to attach to a project's network: an address
/// on `node`'s slice for `assignment`. The caller derives the assignment id
/// (ingress derives it from its fingerprint) and owns the meaning of the
/// attachment; Network owns the slice, the address and its quarantine.
///
/// `claimed_assignments` and `may_activate_slice` are Network-internal
/// readers of ingress attachments. This module reaches them only through the
/// Network facade, never directly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct AttachmentIntent {
    pub(in crate::apply) project: ProjectScope,
    pub(in crate::apply) node: NodeActor,
    pub(in crate::apply) assignment: Uuid,
}

/// The address an attachment was given and the slice generation it lives in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct Attachment {
    pub(in crate::apply) address: Ipv4Addr,
    pub(in crate::apply) slice_generation: Version,
}

/// An existing attachment, as recorded by the feature that made it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct AttachmentRef {
    pub(in crate::apply) node: NodeActor,
    pub(in crate::apply) assignment: Uuid,
    pub(in crate::apply) slice_generation: Version,
}

impl From<&IngressAttachment> for AttachmentRef {
    fn from(attachment: &IngressAttachment) -> Self {
        Self {
            node: attachment.node,
            assignment: attachment.assignment_id,
            slice_generation: attachment.slice_generation,
        }
    }
}

/// Attach in the caller's atomic plan. `refusal` maps the reason Network
/// cannot place the attachment to the caller's error.
pub(in crate::apply) fn attach(
    plan: &mut Plan,
    reader: &impl Reader,
    intent: AttachmentIntent,
    refusal: impl FnOnce(PlacementBlockReason) -> ErrorCode,
) -> Decision<Attachment> {
    let (address, slice_generation) = reserve_with_error(
        plan,
        reader,
        intent.project,
        intent.node,
        intent.assignment,
        refusal,
    )?;
    Ok(Attachment {
        address,
        slice_generation,
    })
}

/// Quarantine the attachment's address until the network worker
/// acknowledges the exact `retirement`.
pub(in crate::apply) fn retire_attachment(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    attachment: AttachmentRef,
    retirement: Version,
) -> StorageResult<()> {
    retire_ingress_attachment(plan, reader, project, attachment, retirement)
}

/// Free the attachment's slot at once; only for the fenced incarnation.
pub(in crate::apply) fn release_fenced_attachment(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    attachment: AttachmentRef,
) -> StorageResult<()> {
    release_fenced_ingress(plan, reader, project, attachment)
}

/// Whether `address` lies in the project address pool, which no feature may
/// hand out as its own.
pub(in crate::apply) fn in_project_pool(address: Ipv4Addr) -> bool {
    ingress_address_conflicts(address)
}

/// Quarantine the address until the network worker confirms flow cleanup.
fn retire_ingress_attachment(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    attachment: AttachmentRef,
    retirement: Version,
) -> StorageResult<()> {
    let Some(mut network) = committed_project_network(reader, project)? else {
        return Ok(());
    };
    let Some((slot, slice)) = network.slice(attachment.node.node_id) else {
        return Ok(());
    };
    if slice.node != attachment.node || slice.generation != attachment.slice_generation {
        return Ok(());
    }
    let slice = network.slices.get_mut(&slot).ok_or(StoreError::Corrupt)?;
    if let Some(offset) = slice.members.remove(&attachment.assignment) {
        if slice.retired.insert(offset, retirement).is_some() {
            return Err(StoreError::Corrupt);
        }
    }
    plan.put(
        RecordKey::ProjectNetwork(project),
        Record::ProjectNetwork(network),
    );
    Ok(())
}

/// Retain an empty slice while the host removes its owned network generation.
/// An empty slice is outside forwarding authority and occupies its capacity
/// until exact cleanup or committed node fencing.
pub(super) fn retire_member(
    plan: &mut Plan,
    reader: &impl Reader,
    node: NodeActor,
    assignment: Uuid,
) -> StorageResult<()> {
    let Some(Record::PermanentReservation(reservation)) =
        reader.get(&RecordKey::PermanentReservation(assignment))?
    else {
        return Ok(());
    };
    let project = reservation
        .object
        .collection
        .project()
        .ok_or(StoreError::Corrupt)?;
    let Some(mut network) = committed_project_network(reader, project)? else {
        return Ok(());
    };
    let Some((slot, _)) = network.slice(node.node_id) else {
        return Ok(());
    };
    let slice = network.slices.get_mut(&slot).ok_or(StoreError::Corrupt)?;
    if slice.node != node {
        return Ok(());
    }
    if let Some(offset) = slice.members.remove(&assignment) {
        let Some(Record::ExecutionRevision(retirement)) =
            reader.get(&RecordKey::AssignmentRevision(assignment))?
        else {
            return Err(StoreError::Corrupt);
        };
        if slice.retired.insert(offset, retirement).is_some() {
            return Err(StoreError::Corrupt);
        }
        plan.put(
            RecordKey::ProjectNetwork(project),
            Record::ProjectNetwork(network),
        );
    }
    Ok(())
}

/// A slice range a host reports for activation must be a workload range
/// disjoint from the project pool. Checked before any state is read.
pub(super) fn check_activation_range(base: Ipv4Addr, prefix: u8) -> Decision<()> {
    if disjoint_workload_range(base, prefix) {
        Ok(())
    } else {
        Err(ErrorCode::InvalidRequest.into())
    }
}

/// A host's acknowledgement that its slice is routed. The Cluster standing
/// check has already passed; `container_eligible` is Container's verdict on
/// the host, and Network's own ingress rule ([`network::may_activate_slice`])
/// is the alternative for an ingress host.
pub(super) fn acknowledge_activation(
    plan: &mut Plan,
    reader: &impl Reader,
    host: &Node,
    container_eligible: bool,
    project: ProjectScope,
    node: NodeActor,
    generation: Version,
) -> Decision<()> {
    if !container_eligible && !network::may_activate_slice(reader, host, project, generation)? {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    activate(plan, reader, project, node, generation)
}

/// A host's acknowledgement that a retired address is cleaned up.
pub(super) fn acknowledge_address_release(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    generation: Version,
    retirement: Version,
) -> Decision<()> {
    release_address(plan, reader, project, node, generation, retirement)
}

/// A host's acknowledgement that its empty slice is removed.
pub(super) fn acknowledge_release(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    generation: Version,
) -> Decision<()> {
    release(plan, reader, project, node, generation)
}

/// Local packet containment is installed and read back before this command.
fn activate(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    generation: Version,
) -> Decision<()> {
    let mut network =
        committed_project_network(reader, project)?.ok_or(ErrorCode::PermanentReportStale)?;
    let (slot, slice) = network
        .slice(node.node_id)
        .ok_or(ErrorCode::PermanentReportStale)?;
    if slice.node != node || slice.generation != generation || slice.members.is_empty() {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    if !slice.routed {
        network
            .slices
            .get_mut(&slot)
            .ok_or(StoreError::Corrupt)?
            .routed = true;
        plan.put(
            RecordKey::ProjectNetwork(project),
            Record::ProjectNetwork(network),
        );
    }
    Ok(())
}

fn release_address(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    generation: Version,
    retirement: Version,
) -> Decision<()> {
    let mut network =
        committed_project_network(reader, project)?.ok_or(ErrorCode::PermanentReportStale)?;
    let (slot, slice) = network
        .slice(node.node_id)
        .ok_or(ErrorCode::PermanentReportStale)?;
    if slice.node != node || slice.generation != generation {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    let offset = slice
        .retired
        .iter()
        .find_map(|(&offset, &token)| (token == retirement).then_some(offset))
        .ok_or(ErrorCode::PermanentReportStale)?;
    network
        .slices
        .get_mut(&slot)
        .ok_or(StoreError::Corrupt)?
        .retired
        .remove(&offset);
    plan.put(
        RecordKey::ProjectNetwork(project),
        Record::ProjectNetwork(network),
    );
    Ok(())
}

fn release(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
    generation: Version,
) -> Decision<()> {
    let network =
        committed_project_network(reader, project)?.ok_or(ErrorCode::PermanentReportStale)?;
    let (slot, slice) = network
        .slice(node.node_id)
        .ok_or(ErrorCode::PermanentReportStale)?;
    if slice.node != node || slice.generation != generation {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    if !slice.members.is_empty() {
        return Err(ErrorCode::PermanentBusy.into());
    }
    if let Some(slot) = remove_slice(plan, project, network, slot) {
        let mut busy = slots(reader)?;
        busy.retain(|entry| *entry != slot);
        plan.put(
            RecordKey::ProjectNetworkSlots,
            Record::ProjectNetworkSlots(busy),
        );
    }
    let mut projects = committed_host_networks(reader, node.node_id)?;
    projects.retain(|entry| *entry != project);
    write_host(plan, node.node_id, projects);
    Ok(())
}

/// Confirmed fencing stops the old slice routing. Its exact ingress source
/// remains reserved until the listener deadline or the old holder's proof.
fn release_fenced_ingress(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    attachment: AttachmentRef,
) -> StorageResult<()> {
    let node = attachment.node;
    let Some(mut network) = committed_project_network(reader, project)? else {
        return Ok(());
    };
    let Some((slot, slice)) = network.slice(node.node_id) else {
        return Ok(());
    };
    if slice.node != node || slice.generation != attachment.slice_generation {
        return Ok(());
    }
    let slice = network.slices.get_mut(&slot).ok_or(StoreError::Corrupt)?;
    if slice.members.remove(&attachment.assignment).is_none() {
        return Ok(());
    }
    if !slice.members.is_empty() {
        plan.put(
            RecordKey::ProjectNetwork(project),
            Record::ProjectNetwork(network),
        );
        return Ok(());
    }
    if let Some(slot) = remove_slice(plan, project, network, slot) {
        let mut busy = slots(reader)?;
        busy.retain(|entry| *entry != slot);
        plan.put(
            RecordKey::ProjectNetworkSlots,
            Record::ProjectNetworkSlots(busy),
        );
    }
    let mut projects = committed_host_networks(reader, node.node_id)?;
    projects.retain(|entry| *entry != project);
    write_host(plan, node.node_id, projects);
    Ok(())
}

pub(super) fn fence(plan: &mut Plan, reader: &impl Reader, node: NodeActor) -> StorageResult<()> {
    let ingress = network::claimed_assignments(reader, node)?;
    let projects = committed_host_networks(reader, node.node_id)?;
    let mut retained = Vec::new();
    let mut retired = Vec::new();
    for &project in &projects {
        let mut network = committed_project_network(reader, project)?.ok_or(StoreError::Corrupt)?;
        let (slot, slice) = network.slice(node.node_id).ok_or(StoreError::Corrupt)?;
        if slice.node == node {
            let entry = network.slices.get_mut(&slot).ok_or(StoreError::Corrupt)?;
            entry
                .members
                .retain(|assignment, _| ingress.contains(assignment));
            if entry.members.is_empty() {
                retired.extend(remove_slice(plan, project, network, slot));
                continue;
            }
            entry.routed = false;
            entry.retired.clear();
            plan.put(
                RecordKey::ProjectNetwork(project),
                Record::ProjectNetwork(network),
            );
            retained.push(project);
        } else {
            retained.push(project);
        }
    }
    if !retired.is_empty() {
        let mut busy = slots(reader)?;
        busy.retain(|slot| !retired.contains(slot));
        plan.put(
            RecordKey::ProjectNetworkSlots,
            Record::ProjectNetworkSlots(busy),
        );
    }
    if retained.len() != projects.len() {
        write_host(plan, node.node_id, retained);
    }
    Ok(())
}

fn remove_slice(
    plan: &mut Plan,
    project: ProjectScope,
    mut network: ProjectNetwork,
    slot: u8,
) -> Option<u8> {
    network.slices.remove(&slot);
    let retired = network.slices.is_empty().then_some(network.slot);
    let value = if retired.is_some() {
        Record::Pruned
    } else {
        Record::ProjectNetwork(network)
    };
    plan.put(RecordKey::ProjectNetwork(project), value);
    retired
}

fn write_host(plan: &mut Plan, node: Uuid, projects: Vec<ProjectScope>) {
    let value = if projects.is_empty() {
        Record::Pruned
    } else {
        Record::ProjectNetworkHost(projects)
    };
    plan.put(RecordKey::ProjectNetworkHost(node), value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::RetiredProjectAddress;
    use crate::store::MemoryTransaction;

    const FIRST: NodeActor = NodeActor {
        node_id: Uuid::from_u128(10),
        incarnation: 1,
    };
    const SECOND: NodeActor = NodeActor {
        incarnation: 2,
        ..FIRST
    };
    const PROJECT: ProjectScope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };

    #[test]
    fn all_project_host_slices_are_disjoint_and_inside_the_pool() {
        let mut seen = BTreeSet::new();
        for slot in 0..=u8::MAX {
            let network = ProjectNetwork {
                slot,
                slices: BTreeMap::new(),
            };
            for host_slot in 0..HOST_SLOTS {
                let base = network.base(host_slot);
                assert_eq!(base % 64, 0);
                assert!((0x0a80_0000..0x0a90_0000).contains(&base));
                assert!(seen.insert(base));
            }
        }
        assert_eq!(seen.len(), 16_384);
    }

    fn commit(tx: &mut MemoryTransaction, plan: Plan) {
        for (key, value) in plan.writes {
            tx.put(key, value).unwrap();
        }
    }

    fn add(tx: &mut MemoryTransaction, assignment: Uuid) -> Ipv4Addr {
        let mut plan = Plan::new(Applied::Empty);
        assert!(reserve(&mut plan, tx, PROJECT, FIRST, assignment).is_ok());
        commit(tx, plan);
        committed_project_network(tx, PROJECT)
            .unwrap()
            .unwrap()
            .address(FIRST, assignment)
            .unwrap()
    }

    #[test]
    fn retired_address_is_quarantined_until_exact_acknowledgement() {
        let mut tx = MemoryTransaction::default();
        let assignment = Uuid::from_u128(50);
        let object = Object {
            id: Uuid::from_u128(40),
            collection: Collection::Permanent {
                project: PROJECT,
                resource_kind: PermanentKind::Service,
            },
        };
        let address = add(&mut tx, assignment);
        add(&mut tx, Uuid::from_u128(51));
        tx.put(
            RecordKey::PermanentReservation(assignment),
            Record::PermanentReservation(PermanentReservation {
                object,
                node: FIRST,
                replica: 0,
                generation: 1,
            }),
        )
        .unwrap();
        tx.put(
            RecordKey::AssignmentRevision(assignment),
            Record::ExecutionRevision(17),
        )
        .unwrap();
        let mut plan = Plan::new(Applied::Empty);
        retire_member(&mut plan, &tx, FIRST, assignment).unwrap();
        commit(&mut tx, plan);

        let network = committed_project_network(&tx, PROJECT).unwrap().unwrap();
        assert_eq!(network.address(FIRST, assignment), None);
        let retired: Vec<_> = network.retired_addresses(FIRST).collect();
        assert_eq!(
            retired,
            [RetiredProjectAddress {
                generation: 1,
                retirement: 17,
                address
            }]
        );
        assert_eq!(network.retired_addresses(SECOND).count(), 0);
        assert_eq!(
            refusal(&tx, PROJECT, SECOND, assignment).unwrap(),
            Some(PlacementBlockReason::ProjectNetworkCleanupPending)
        );
        assert_ne!(add(&mut tx, Uuid::from_u128(52)), address);
        for (node, generation, retirement) in [(SECOND, 1, 17), (FIRST, 2, 17), (FIRST, 1, 16)] {
            let mut plan = Plan::new(Applied::Empty);
            assert!(matches!(
                release_address(&mut plan, &tx, PROJECT, node, generation, retirement),
                Err(Failure::Rejected(ErrorCode::PermanentReportStale))
            ));
            assert!(plan.writes.is_empty());
        }
        let mut plan = Plan::new(Applied::Empty);
        assert!(release_address(&mut plan, &tx, PROJECT, FIRST, 1, 17).is_ok());
        commit(&mut tx, plan);
        assert_eq!(add(&mut tx, Uuid::from_u128(53)), address);
        let mut plan = Plan::new(Applied::Empty);
        assert!(matches!(
            release_address(&mut plan, &tx, PROJECT, FIRST, 1, 17),
            Err(Failure::Rejected(ErrorCode::PermanentReportStale))
        ));
    }

    fn intent(node: NodeActor, assignment: u128) -> AttachmentIntent {
        AttachmentIntent {
            project: PROJECT,
            node,
            assignment: Uuid::from_u128(assignment),
        }
    }

    fn attached(tx: &mut MemoryTransaction, node: NodeActor, assignment: u128) -> Attachment {
        let mut plan = Plan::new(Applied::Empty);
        let Ok(attachment) = attach(&mut plan, tx, intent(node, assignment), |_| {
            ErrorCode::NoEligibleNode
        }) else {
            panic!("attach failed")
        };
        commit(tx, plan);
        attachment
    }

    fn reference(node: NodeActor, assignment: u128, slice_generation: Version) -> AttachmentRef {
        AttachmentRef {
            node,
            assignment: Uuid::from_u128(assignment),
            slice_generation,
        }
    }

    #[test]
    fn attach_then_retire_attachment_quarantines_until_the_exact_release() {
        let mut tx = MemoryTransaction::default();
        let first = attached(&mut tx, FIRST, 60);
        assert!(in_project_pool(first.address));
        let mut plan = Plan::new(Applied::Empty);
        assert!(retire_attachment(
            &mut plan,
            &tx,
            PROJECT,
            reference(FIRST, 60, first.slice_generation),
            31
        )
        .is_ok());
        commit(&mut tx, plan);
        let network = committed_project_network(&tx, PROJECT).unwrap().unwrap();
        assert_eq!(network.address(FIRST, Uuid::from_u128(60)), None);
        assert_eq!(
            network.retired_addresses(FIRST).collect::<Vec<_>>(),
            [RetiredProjectAddress {
                generation: first.slice_generation,
                retirement: 31,
                address: first.address
            }]
        );
        let mut plan = Plan::new(Applied::Empty);
        assert!(matches!(
            acknowledge_address_release(&mut plan, &tx, PROJECT, FIRST, first.slice_generation, 30),
            Err(Failure::Rejected(ErrorCode::PermanentReportStale))
        ));
        assert!(acknowledge_address_release(
            &mut plan,
            &tx,
            PROJECT,
            FIRST,
            first.slice_generation,
            31
        )
        .is_ok());
        commit(&mut tx, plan);
        let network = committed_project_network(&tx, PROJECT).unwrap().unwrap();
        assert_eq!(network.retired_addresses(FIRST).count(), 0);
    }

    #[test]
    fn release_fenced_attachment_frees_the_slot_only_for_the_fenced_incarnation() {
        let mut tx = MemoryTransaction::default();
        let first = attached(&mut tx, FIRST, 61);
        let mut plan = Plan::new(Applied::Empty);
        for stale in [
            reference(SECOND, 61, first.slice_generation),
            reference(FIRST, 61, first.slice_generation + 1),
            reference(FIRST, 62, first.slice_generation),
        ] {
            assert!(release_fenced_attachment(&mut plan, &tx, PROJECT, stale).is_ok());
            assert!(plan.writes.is_empty());
        }
        assert!(release_fenced_attachment(
            &mut plan,
            &tx,
            PROJECT,
            reference(FIRST, 61, first.slice_generation)
        )
        .is_ok());
        commit(&mut tx, plan);
        assert_eq!(committed_project_network(&tx, PROJECT).unwrap(), None);
        assert!(committed_host_networks(&tx, FIRST.node_id)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn attach_refusal_maps_through_the_supplied_closure() {
        let mut tx = MemoryTransaction::default();
        let first = attached(&mut tx, FIRST, 63);
        let mut plan = Plan::new(Applied::Empty);
        retire_attachment(
            &mut plan,
            &tx,
            PROJECT,
            reference(FIRST, 63, first.slice_generation),
            9,
        )
        .unwrap();
        commit(&mut tx, plan);
        let mut seen = None;
        let mut plan = Plan::new(Applied::Empty);
        let result = attach(&mut plan, &tx, intent(SECOND, 64), |reason| {
            seen = Some(reason);
            ErrorCode::IngressNodeUnavailable
        });
        assert!(matches!(
            result,
            Err(Failure::Rejected(ErrorCode::IngressNodeUnavailable))
        ));
        assert_eq!(
            seen,
            Some(PlacementBlockReason::ProjectNetworkCleanupPending)
        );
        assert!(plan.writes.is_empty());
    }

    #[test]
    fn activation_range_inside_the_pool_is_invalid_and_slices_must_match_exactly() {
        let inside: Ipv4Addr = "10.128.0.0".parse().unwrap();
        let outside: Ipv4Addr = "10.161.0.0".parse().unwrap();
        for (base, prefix) in [
            (inside, 24),
            (outside, 15),
            (outside, 29),
            ("10.161.0.1".parse().unwrap(), 24),
        ] {
            assert!(
                matches!(
                    check_activation_range(base, prefix),
                    Err(Failure::Rejected(ErrorCode::InvalidRequest))
                ),
                "{base}/{prefix}"
            );
        }
        assert!(check_activation_range(outside, 24).is_ok());

        let mut tx = MemoryTransaction::default();
        let slice = attached(&mut tx, FIRST, 65);
        let host = crate::apply::cluster_tests::node(FIRST, false);
        for (case, node, generation) in [
            ("older generation", FIRST, slice.slice_generation - 1),
            ("other incarnation", SECOND, slice.slice_generation),
        ] {
            let mut plan = Plan::new(Applied::Empty);
            assert!(
                matches!(
                    acknowledge_activation(&mut plan, &tx, &host, true, PROJECT, node, generation),
                    Err(Failure::Rejected(ErrorCode::PermanentReportStale))
                ),
                "{case}"
            );
            assert!(
                matches!(
                    acknowledge_release(&mut plan, &tx, PROJECT, node, generation),
                    Err(Failure::Rejected(ErrorCode::PermanentReportStale))
                ),
                "{case}"
            );
        }
        let mut plan = Plan::new(Applied::Empty);
        assert!(acknowledge_activation(
            &mut plan,
            &tx,
            &host,
            true,
            PROJECT,
            FIRST,
            slice.slice_generation
        )
        .is_ok());
        commit(&mut tx, plan);
        let network = committed_project_network(&tx, PROJECT).unwrap().unwrap();
        assert!(network
            .slices()
            .any(|slice| slice.node == FIRST && slice.routed));
        let mut plan = Plan::new(Applied::Empty);
        assert!(matches!(
            acknowledge_activation(
                &mut plan,
                &tx,
                &host,
                false,
                PROJECT,
                FIRST,
                slice.slice_generation
            ),
            Err(Failure::Rejected(ErrorCode::PermanentReportAuthority))
        ));
    }
}
