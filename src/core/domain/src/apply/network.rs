//! Network inside apply: ingress and hostname handlers. The project network
//! record adapter stays in `project_network` beside them.
//!
//! Every caller outside `apply::network` goes through the facade functions
//! below; `ingress` and `hostname` are visible only inside this module. The
//! facade functions only delegate. Identity's decisions reach Network through
//! `ports`, the only Network file that calls Identity.

use super::*;

mod hostname;
mod ingress;
mod mesh_admission;
mod ports;
mod records;

pub use ingress::IngressBudget;
pub(in crate::apply) use mesh_admission::{attest as attest_mesh, mesh_admitted, Gate};
use ports::IngressHost;
pub(in crate::apply) use ports::{member_reservation, retirement_revision, EndpointGrants};
// Network's own files outside this module (`apply::project_network` and
// `apply::project_endpoints`) reach its records through these.
pub(in crate::apply) use records::{
    host_networks, ingress_claim, ingress_project_routes, network_sequence, network_slots,
    project_network, stage_host_networks, stage_network_sequence, stage_network_slots,
    stage_project_network,
};

/// Network's admission for a mutation: hostname first, then ingress.
pub(in crate::apply) fn guard(
    reader: &impl Reader,
    identity: Identity,
    mutation: &Mutation,
) -> Decision<()> {
    hostname::guard(reader, identity, mutation)?;
    ingress::guard(reader, identity, mutation)
}

/// Whether Network owns `mutation`; [`prepare`] handles exactly these.
pub(in crate::apply) fn owns(mutation: &Mutation) -> bool {
    hostname_mutation(mutation) || ingress_mutation(mutation)
}

fn hostname_mutation(mutation: &Mutation) -> bool {
    matches!(
        mutation,
        Mutation::SetHostnameLimits { .. }
            | Mutation::SetSharedWebListeners { .. }
            | Mutation::ClaimHostname { .. }
            | Mutation::VerifyHostname { .. }
            | Mutation::RefreshHostnameProof { .. }
            | Mutation::WithdrawHostname { .. }
            | Mutation::AuthorizeHostnameServing { .. }
            | Mutation::ObserveHostnameNode { .. }
            | Mutation::CheckHostnameWrappingKey { .. }
            | Mutation::UpdateHostnameAcmeAccount { .. }
            | Mutation::BeginHostnameOrder { .. }
            | Mutation::UpdateHostnameOrder { .. }
            | Mutation::FinishHostnameOrder { .. }
    )
}

fn ingress_mutation(mutation: &Mutation) -> bool {
    matches!(
        mutation,
        Mutation::IssueIngressProjection { .. }
            | Mutation::SetIngressLimits { .. }
            | Mutation::SetIngressAddresses { .. }
            | Mutation::SetIngressDelegation { .. }
            | Mutation::SetIngressPermission { .. }
            | Mutation::PublishIngress { .. }
            | Mutation::WithdrawIngress { .. }
            | Mutation::ConfirmIngressWithdrawal { .. }
    )
}

/// Plan a Network mutation. Callers check [`owns`] first.
pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    grants: &impl EndpointGrants,
) -> Decision<Plan> {
    if hostname_mutation(&command.mutation) {
        hostname::prepare(reader, identity, command, grants)
    } else if ingress_mutation(&command.mutation) {
        ingress::prepare(reader, identity, command, grants)
    } else {
        Err(StoreError::Corrupt.into())
    }
}

/// The public route and policy action of a Network mutation, or `None` for
/// a mutation whose access Network does not describe.
pub(in crate::apply) fn access(mutation: &Mutation) -> Option<Decision<mutation::Access>> {
    Some(match *mutation {
        Mutation::ClaimHostname { route, .. } => {
            ingress::route_access(route, operation::route(OperationId::ClaimHostname))
        }
        Mutation::VerifyHostname { route, .. } => {
            ingress::route_access(route, operation::route(OperationId::VerifyHostname))
        }
        Mutation::WithdrawHostname { route } => {
            ingress::route_access(route, operation::route(OperationId::WithdrawHostname))
        }
        Mutation::SetIngressPermission { member, .. } => ingress::member_access(member),
        Mutation::PublishIngress { route, .. } => {
            ingress::route_access(route, operation::route(OperationId::PublishIngress))
        }
        Mutation::WithdrawIngress { route } => {
            ingress::route_access(route, operation::route(OperationId::WithdrawIngress))
        }
        _ => return None,
    })
}

pub(in crate::apply) fn read_hostname(
    reader: &impl Reader,
    identity: Identity,
    query: HostnameQuery,
) -> Decision<View> {
    hostname::read(reader, identity, query)
}

pub(in crate::apply) fn read_ingress(
    reader: &impl Reader,
    identity: Identity,
    query: IngressQuery,
    grants: &impl EndpointGrants,
) -> Decision<View> {
    ingress::read(reader, identity, query, grants)
}

/// Network's maintenance when the clock advances.
pub(in crate::apply) fn maintain(tx: &mut impl Transaction, at: Timestamp) -> StorageResult<()> {
    ingress::maintain(tx, at)
}

pub(in crate::apply) fn limits(reader: &impl Reader) -> StorageResult<IngressLimits> {
    ingress::limits(reader)
}

/// Fill in a permanent resource's ingress status for a read.
pub(in crate::apply) fn project_status(
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
    grants: &impl EndpointGrants,
) -> Decision<()> {
    ingress::project_status(reader, object, value, grants)
}

/// Refuse to edit or delete a route that is still published or claimed.
pub(in crate::apply) fn require_route_unclaimed(
    reader: &impl Reader,
    route: Object,
) -> Decision<()> {
    ingress::require_unclaimed(reader, route)
}

/// Whether any published route on `node` still claims an assignment.
pub(in crate::apply) fn node_has_ingress_claims(
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<bool> {
    Ok(!ingress::claimed_assignments(reader, node)?.is_empty())
}

/// The assignments that published routes on `node` claim.
pub(in crate::apply) fn claimed_assignments(
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<std::collections::BTreeSet<Uuid>> {
    ingress::claimed_assignments(reader, node)
}

/// Fence `node`'s ingress claims when it is held from placement.
pub(in crate::apply) fn fence_node(
    plan: &mut Plan,
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<()> {
    ingress::fence(plan, reader, node)
}

/// Whether `host` may activate its slice of `project` at `generation`.
pub(in crate::apply) fn may_activate_slice(
    reader: &impl Reader,
    host: &Node,
    project: ProjectScope,
    generation: Version,
) -> StorageResult<bool> {
    ingress::may_activate_slice(reader, &IngressHost::from_node(host), project, generation)
}

/// Forget a deleted project: the ingress permissions of its removed members,
/// in order, then its delegation and its connection budget.
pub(in crate::apply) fn forget_project(
    plan: &mut Plan,
    project: ProjectScope,
    removed_members: &[Object],
) {
    for member in removed_members {
        forget_member_permission(plan, *member);
    }
    plan.put(RecordKey::IngressDelegation(project), Record::Pruned);
    ingress::cleanup_budget(plan, project);
}

/// Forget a project member's ingress permission, when the member is deleted
/// or no longer a project owner.
pub(in crate::apply) fn forget_member_permission(plan: &mut Plan, member: Object) {
    plan.put(RecordKey::IngressPermission(member), Record::Pruned);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forget_project_keeps_the_prune_order() {
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        };
        let owner = obj(Collection::ProjectMembers { project }, Uuid::from_u128(3));
        let member = obj(Collection::ProjectMembers { project }, Uuid::from_u128(4));
        let mut plan = Plan::new(Applied::Empty);
        forget_project(&mut plan, project, &[owner, member]);
        assert_eq!(
            plan.writes,
            vec![
                (RecordKey::IngressPermission(owner), Record::Pruned),
                (RecordKey::IngressPermission(member), Record::Pruned),
                (RecordKey::IngressDelegation(project), Record::Pruned),
                (RecordKey::IngressBudget(project), Record::Pruned),
            ]
        );
        assert!(plan.events.is_empty());
    }
}
