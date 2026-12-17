//! Cluster's host contact records: the last applied contact of each enrolled
//! host incarnation.

use super::protected::ContactId;
use crate::apply::OwnerView;
use crate::{
    Collection, ErrorCode, HostContact, NodeActor, NodeState, Object, Record, RecordKey, Resource,
    StorageResult, StoreError, Subject, Timestamp, Version,
};

const MIN_INTERVAL: Timestamp = 5;

pub(crate) fn read(view: &OwnerView<'_>, node: NodeActor) -> StorageResult<Option<HostContact>> {
    match view.get(&ContactId::new(node.node_id))? {
        Some(contact) if contact.node.node_id == node.node_id => {
            Ok((contact.node == node).then_some(contact))
        }
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

/// The enrolled daemon reports every 15 seconds. The committed contact is
/// recent for three report intervals in the receiving controller's wall clock.
pub(crate) fn vm_host_recent(
    view: &OwnerView<'_>,
    node: NodeActor,
    observed_at: Timestamp,
) -> StorageResult<bool> {
    Ok(read(view, node)?
        .and_then(|contact| contact.last_report_at)
        .and_then(|last| observed_at.checked_sub(last))
        .is_some_and(|age| age <= 45))
}

pub(crate) fn observe(
    view: &OwnerView<'_>,
    node: NodeActor,
    report: Option<(Version, Timestamp)>,
) -> StorageResult<Result<HostContact, ErrorCode>> {
    let Some(Record::Resource(Resource::Node(current))) =
        view.committed()
            .get(&RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Nodes,
                id: node.node_id,
            })))?
    else {
        return Ok(Err(ErrorCode::NotFound));
    };
    if current.cluster.incarnation != node.incarnation
        || current.cluster.state != NodeState::Active
        || current.cluster.roles.host.is_empty()
        || current.cluster.placement.fenced
    {
        return Ok(Err(ErrorCode::Forbidden));
    }
    let previous = read(view, node)?;
    let revision = previous.map_or(0, |contact| contact.revision);
    let mut last_report_at = previous.and_then(|contact| contact.last_report_at);
    if let Some((expected, at)) = report {
        if expected != revision {
            return Ok(Err(ErrorCode::VersionConflict));
        }
        // A controller change or a backwards clock step starts a new interval.
        // The revision check above still rejects replayed observations.
        if last_report_at
            .and_then(|last| at.checked_sub(last))
            .is_some_and(|elapsed| elapsed < MIN_INTERVAL)
        {
            return Ok(Err(ErrorCode::RateLimited));
        }
        last_report_at = Some(at);
    }
    Ok(Ok(HostContact {
        node,
        revision: revision.checked_add(1).ok_or(StoreError::Corrupt)?,
        last_report_at,
    }))
}
