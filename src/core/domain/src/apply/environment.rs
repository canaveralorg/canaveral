//! Environment: the ephemeral queue, its quota and the leases it grants.
//!
//! This root holds the ports other owners call and re-exports them from the
//! child modules, each of which keeps one concern:
//!
//! - `hold`: preemption holds and what Cluster consumes through them;
//! - `policy`: limits, the organisation ceiling and held usage;
//! - `queue`: waiting requests, fair admission and its indexes;
//! - `lifecycle`: request commands, lease fencing and returned quota;
//! - `preemption`: victim selection for a hold;
//! - `cleanup`: terminal history, the maintenance sweep and project removal;
//! - `invariants`: the index check that test and fixture builds run.
//!
//! The child modules are private, so an item they declare for the rest of
//! `apply` is reachable only through a re-export here.

use super::*;

mod cleanup;
mod hold;
#[cfg(any(test, feature = "testing"))]
mod invariants;
mod lifecycle;
mod policy;
mod preemption;
mod queue;
mod records;
pub(crate) use records::memory_assignment_ids;

use hold::*;
// Shadows the Identity `grant` that `super::*` brings in.
use hold::grant;
use lifecycle::*;
use policy::*;
use preemption::*;
use queue::*;
use records::{
    AssignmentKey, CeilingKey, GenerationKey, HistoryKey, HoldKey, PolicyKey, QueueKey, RefusalRow,
    RefusalsKey, ServiceKey, ShapeCountKey, ShapeIdKey, TriggerKey, UsageKey,
};

// Foundation coordinator: the apply loop, receipts, queries and the
// maintenance clock.
pub(super) use cleanup::{maintain, record_terminal, scan_expiry};
#[cfg(any(test, feature = "testing"))]
pub(super) use invariants::check_invariants;
pub(super) use lifecycle::{bind, guard, internal_command};
pub(super) use policy::{ceiling, read_policy};
pub(super) use queue::{choose, explain, queue, relative_queue_deadline, waiting};
// The records the store keeps for Environment.
pub(super) use hold::{Hold, HoldRef};
pub(super) use queue::{Queue, Service};

// Mutation dispatch.
pub(super) use lifecycle::prepare;

// Cluster handoff: Cluster defines `mutation::PlacementHolds` and
// `Holds` implements it, so a hold is read, consumed and fenced only through
// that port.
pub(super) use hold::Holds;

// Quota facts for Compute, Container and Identity. Environment keeps the
// shared quota; peers read the effective policy and held usage, and Identity
// drops a removed project's queue state.
pub(super) use cleanup::drop_project;
pub(super) use policy::Quota;
pub(super) use policy::{policy, usage};

// Index keys that only the domain tests build by hand.
#[cfg(test)]
pub(super) use queue::{index_shape, priority_key, rank_key, shape_count};

/// What Environment records about one lease of a request: the generation
/// that holds it and the request's state. `lease` is the request's current
/// lease only while it carries the lease ID asked for.
#[derive(Clone, Copy, Debug)]
pub(super) struct LeaseFacts {
    pub(super) generation: u64,
    pub(super) state: EphemeralState,
    pub(super) lease: Option<EphemeralLease>,
}

/// The raw facts for a lease, without the liveness rule. `None` when the
/// organisation is not active, or the project or the request is gone.
pub(super) fn lease_facts(reader: &impl Reader, scope: LeaseScope) -> Decision<Option<LeaseFacts>> {
    if !organisation(reader, scope.project.organisation_id)?
        .is_some_and(|org| org.state == OrganisationState::Active)
        || object_resource(reader, project_object(scope.project))?.is_none()
    {
        return Ok(None);
    }
    let Some(Resource::Ephemeral(request)) =
        object_resource(reader, request_object(scope.project, scope.request_id))?
    else {
        return Ok(None);
    };
    Ok(Some(LeaseFacts {
        generation: request.generation,
        state: request.state,
        lease: request.lease.filter(|lease| lease.id == scope.lease_id),
    }))
}

/// The lease rule: a lease is live at `at` while it belongs to `generation`,
/// is not fenced or ended, both its deadline and any notice deadline are
/// still ahead, and its request is running. Anything else is not found.
pub(super) fn live_lease(
    reader: &impl Reader,
    at: Timestamp,
    scope: LeaseScope,
    generation: u64,
) -> Decision<(EphemeralState, EphemeralLease)> {
    let facts = lease_facts(reader, scope)?.ok_or(ErrorCode::NotFound)?;
    if facts.generation != generation {
        return Err(ErrorCode::NotFound.into());
    }
    let lease = facts.lease.filter(|lease| {
        !lease.fenced
            && lease.ended_as.is_none()
            && at < lease.deadline
            && lease.notice_deadline.is_none_or(|deadline| at < deadline)
    });
    let lease = lease
        .filter(|_| facts.state.running())
        .ok_or(ErrorCode::NotFound)?;
    Ok((facts.state, lease))
}
