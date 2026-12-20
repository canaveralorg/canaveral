//! Cluster's half of a survivor's return after recovery by approval (D32):
//! `Join` and `Promote` of the lease model's `RecoveryEpoch`, with `Clean`
//! checked in the same transaction as `Promote`.
//!
//! A node of an older epoch returns as a new incarnation of the same node
//! ID. Its earlier incarnation's mesh key is revoked, its certificate is
//! cleared and it stays `Joining`, so it holds no mesh access, placement or
//! report authority. Only a cleanup report bound to the still-current
//! ledger revision and revocation journal promotes it, and the same write
//! records the mesh cleanup that admits its fresh key.

use super::*;
use crate::{
    apply::compose::{RejoinCertificate, RejoinCleanup, RejoinRequest},
    persistence::{installation_epoch, mesh_fences},
    MeshFences, MeshRevision, MeshRevocation, INITIAL_EPOCH,
};

/// What `Join` decided.
pub(in crate::apply) enum Rejoined {
    /// The same request was already applied; nothing is written.
    Retry(NodeActor),
    /// The new incarnation's row, ledger and revocation, with the earlier
    /// incarnation and the copies it holds, for Storage and Compute.
    Fresh {
        plan: Box<Plan>,
        previous: NodeActor,
        copies: Vec<Uuid>,
    },
}

fn actor(node: &Node) -> NodeActor {
    NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    }
}

/// The current epoch, which must be one a recovery started.
fn recovered_epoch(reader: &impl Reader) -> Decision<u64> {
    let epoch = installation_epoch(reader)?;
    if epoch <= INITIAL_EPOCH {
        return Err(ErrorCode::Forbidden.into());
    }
    Ok(epoch)
}

/// Revocations of an earlier incarnation of `node` that no cleanup has
/// closed yet.
fn open_revocations(
    fences: &MeshFences,
    node: NodeActor,
) -> impl Iterator<Item = MeshRevision> + '_ {
    fences
        .revocations
        .iter()
        .filter(move |(_, fence)| {
            fence.target.node_id == node.node_id
                && fence.target.incarnation < node.incarnation
                && fence.cleaned.is_none()
        })
        .map(|(&index, _)| index)
}

// Ordinary re-enrolment after a loss may have the same open revocation. It
// activates first, then confirms mesh cleanup. Only a recovery Join writes
// this marker, including when publication already revoked the previous key.
fn recovery_fence(fence: &MeshRevocation, node: NodeActor) -> bool {
    fence.target.node_id == node.node_id && fence.recovery_incarnation == Some(node.incarnation)
}

/// Whether `node` is a returning incarnation still waiting for its cleanup
/// to be confirmed. `ActivateNode` refuses such a node: only
/// [`promote`] may give it a certificate.
pub(in crate::apply) fn quarantined(reader: &impl Reader, node: &Node) -> Decision<bool> {
    if installation_epoch(reader)? <= INITIAL_EPOCH {
        return Ok(false);
    }
    Ok(mesh_fences(reader)?
        .revocations
        .values()
        .any(|fence| recovery_fence(fence, actor(node)) && fence.cleaned.is_none()))
}

/// `Join`: take `request.node` back as its next incarnation. `revocation`
/// is the position of the committing entry and keys the revocation of the
/// earlier incarnation's mesh key when none is recorded yet.
pub(in crate::apply) fn rejoin(
    reader: &impl Reader,
    request: &RejoinRequest,
    revocation: u64,
    host_networks: bool,
    at: Timestamp,
) -> Decision<Rejoined> {
    let epoch = recovered_epoch(reader)?;
    // D122: an epochless offer counts as the epoch before any recovery.
    let offered = request.epoch.unwrap_or(INITIAL_EPOCH);
    if offered < INITIAL_EPOCH || offered > epoch {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if offered == epoch {
        // A node of the current epoch catches up; it does not rejoin.
        return Err(ErrorCode::Forbidden.into());
    }
    let mut value = read_node(reader, request.node.node_id)?;
    let mut fences = mesh_fences(reader)?;
    let previous = request.node;
    let next = previous
        .incarnation
        .checked_add(1)
        .ok_or(ErrorCode::InvalidRequest)?;
    let identity = &value.cluster.identity;
    if value.cluster.incarnation == next
        && value.cluster.state == NodeState::Joining
        && identity.mesh_public_key == request.mesh_public_key
        && identity.enrolment_public_key.as_deref() == Some(&request.enrolment_public_key)
        && fences
            .revocations
            .values()
            .any(|fence| recovery_fence(fence, actor(&value)) && fence.cleaned.is_none())
    {
        return Ok(Rejoined::Retry(actor(&value)));
    }
    if value.cluster.incarnation != previous.incarnation {
        return Err(ErrorCode::StaleIncarnation.into());
    }
    if value.cluster.state != NodeState::Active {
        return Err(ErrorCode::NodeNotActive.into());
    }
    // The transport proved possession of this key over the join path.
    if identity.enrolment_public_key.as_deref() != Some(&request.enrolment_public_key) {
        return Err(ErrorCode::InvalidCredentials.into());
    }
    // Publication removed every old issuer's control authority (D34); the
    // candidate keeps its own and never rejoins.
    if value.cluster.roles.control || value.cluster.control_ca.is_some() {
        return Err(ErrorCode::Forbidden.into());
    }
    validate_public(&request.mesh_public_key)?;
    if request.mesh_public_key == identity.mesh_public_key
        || fences
            .revocations
            .values()
            .any(|fence| fence.public_key == request.mesh_public_key)
    {
        return Err(ErrorCode::InvalidCredentials.into());
    }
    unique_identity(
        reader,
        previous.node_id,
        Some(&request.mesh_public_key),
        None,
    )?;
    let mut ledger = node_ledger(reader, previous.node_id)?;
    // The recovered state must already have moved or released everything
    // it assigned to the earlier incarnation. Volume copies stay, as stale
    // copies, until resynchronised or discarded.
    if !ledger.reservations.is_empty() || host_networks {
        return Err(ErrorCode::NodeHasReservations.into());
    }
    if let Some(fence) = fences
        .revocations
        .values_mut()
        .find(|fence| fence.target == previous)
    {
        // A still-active host may rotate its mesh key after revocation.
        // Never reuse a record for a different key or reopen a closed one.
        if fence.public_key != identity.mesh_public_key || fence.cleaned.is_some() {
            return Err(ErrorCode::Forbidden.into());
        }
        fence.recovery_incarnation = Some(next);
    } else {
        if revocation == 0 || fences.at(revocation).next().is_some() {
            return Err(ErrorCode::InvalidRequest.into());
        }
        if fences.revocations.len() >= MeshFences::MAX_REVOCATIONS {
            return Err(ErrorCode::MeshFenceCapacity.into());
        }
        fences.revocations.insert(
            MeshRevision::at(revocation),
            MeshRevocation {
                target: previous,
                public_key: identity.mesh_public_key.clone(),
                cleaned: None,
                recovery_incarnation: Some(next),
            },
        );
    }
    if !fences.valid() {
        return Err(StoreError::Corrupt.into());
    }
    let copies = ledger.volume_copies.keys().copied().collect();
    let cluster = &mut value.cluster;
    cluster.incarnation = next;
    cluster.state = NodeState::Joining;
    cluster.control_set_confirmation = None;
    cluster
        .identity
        .mesh_public_key
        .clone_from(&request.mesh_public_key);
    cluster.identity.certificate_fingerprint = None;
    cluster.identity.certificate_issuer = None;
    cluster.identity.revision = cluster
        .identity
        .revision
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    let mut plan = write_ledger(value, ledger, at)?;
    plan.put(RecordKey::MeshFences, Record::MeshFences(fences));
    Ok(Rejoined::Fresh {
        plan: Box::new(plan),
        previous,
        copies,
    })
}

/// `Clean` and `Promote`: confirm the returning incarnation's cleanup
/// against the current revision and, in the same write, activate it with
/// its new certificate and close the revocations of its earlier
/// incarnations. Returns `None` when this exact promotion already applied.
pub(in crate::apply) fn promote(
    reader: &impl Reader,
    cleanup: &RejoinCleanup,
    certificate: &RejoinCertificate,
    at: Timestamp,
) -> Decision<Option<Plan>> {
    recovered_epoch(reader)?;
    let mut value = read_node(reader, cleanup.node.node_id)?;
    if value.cluster.incarnation != cleanup.node.incarnation {
        return Err(ErrorCode::StaleIncarnation.into());
    }
    let mut fences = mesh_fences(reader)?;
    let open: Vec<MeshRevision> = open_revocations(&fences, cleanup.node).collect();
    let identity = &value.cluster.identity;
    let recovery = fences
        .revocations
        .values()
        .find(|fence| recovery_fence(fence, cleanup.node));
    if value.cluster.state == NodeState::Active
        && open.is_empty()
        && identity.certificate_fingerprint.as_deref() == Some(&certificate.fingerprint)
        && identity.certificate_issuer.as_ref() == Some(&certificate.issuer)
        && recovery.is_some_and(|fence| fence.cleaned == Some(cleanup.node))
    {
        return Ok(None);
    }
    if value.cluster.state != NodeState::Joining {
        return Err(ErrorCode::NodeNotActive.into());
    }
    if !recovery.is_some_and(|fence| fence.cleaned.is_none())
        || value.cluster.roles.control
        || value.cluster.control_ca.is_some()
    {
        return Err(ErrorCode::Forbidden.into());
    }
    // The report must come from the exact incarnation that rejoined.
    if identity.mesh_public_key != cleanup.mesh_public_key
        || identity.enrolment_public_key.as_deref() != Some(&cleanup.enrolment_public_key)
    {
        return Err(ErrorCode::InvalidCredentials.into());
    }
    // Bound to the still-current assignment revision, and to a revocation
    // journal at least as new as the committed one.
    let ledger = node_ledger(reader, cleanup.node.node_id)?;
    if cleanup.ledger_revision != ledger.revision
        || value.cluster.ledger_revision != ledger.revision
        || fences
            .latest_index()
            .is_some_and(|latest| cleanup.revocations_through < latest)
    {
        return Err(ErrorCode::VersionConflict.into());
    }
    // Nothing found on the node is current: it runs only what this
    // incarnation is assigned, keeps nothing of an ephemeral environment and
    // has every volume detached.
    if cleanup
        .executions
        .iter()
        .any(|execution| !ledger.reservations.contains_key(execution))
        || !cleanup.ephemeral.is_empty()
        || !cleanup.attached.is_empty()
    {
        return Err(ErrorCode::NodeHasReservations.into());
    }
    // Every copy the ledger charges is kept, and no other.
    if !cleanup.stale_copies.iter().eq(ledger.volume_copies.keys()) {
        return Err(ErrorCode::VersionConflict.into());
    }
    validate_public(&certificate.fingerprint)?;
    unique_identity(
        reader,
        cleanup.node.node_id,
        None,
        Some(&certificate.fingerprint),
    )?;
    // Issued by a CA of the current epoch: an active control node's.
    let issuer = &certificate.issuer;
    let trusted = issuer.node_id != cleanup.node.node_id
        && matches!(object_resource(reader, node_object(issuer.node_id))?,
            Some(Resource::Node(control)) if control.cluster.state == NodeState::Active
                && control.cluster.roles.control
                && control.cluster.control_ca.as_ref()
                    .is_some_and(|ca| ca.fingerprint() == issuer.ca_fingerprint));
    if !trusted {
        return Err(ErrorCode::UntrustedCertificateIssuer.into());
    }
    // All earlier incarnations of this same node are covered by the exact
    // ledger, full stale-copy inventory and journal watermark checked above.
    // Leaving one open would still exclude the new key from the mesh.
    for index in open {
        if let Some(fence) = fences.revocations.get_mut(&index) {
            fence.cleaned = Some(cleanup.node);
        }
    }
    if !fences.valid() {
        return Err(StoreError::Corrupt.into());
    }
    let cluster = &mut value.cluster;
    cluster.state = NodeState::Active;
    cluster.identity.certificate_fingerprint = Some(certificate.fingerprint.clone());
    cluster.identity.certificate_issuer = Some(certificate.issuer.clone());
    cluster.identity.revision = cluster
        .identity
        .revision
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    let mut plan = write_node(value, at)?;
    plan.put(RecordKey::MeshFences, Record::MeshFences(fences));
    Ok(Some(plan))
}
