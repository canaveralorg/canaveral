//! One control-side iteration over committed ephemeral requests.

use canaveral_domain::{
    Actor, Applied, Command, CommandV2, EphemeralAdmission, EphemeralState, ErrorCode, Fingerprint,
    Mutation, NodeActor, Operation, Outcome, ProjectScope, Query, QueryKind, ReadResult, Resource,
    StorageResult, StoreError, Timestamp, View,
};
use std::future::Future;
use uuid::Uuid;

pub const EXPIRY_BATCH: usize = 16;

/// A waiting or running generation observed by the caller's committed
/// request scan. Apply checks the current state, generation and deadline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpiryTarget {
    pub project: ProjectScope,
    pub request_id: Uuid,
    pub generation: u64,
    pub deadline: Timestamp,
}

pub trait Control: Sync {
    fn actor(&self) -> NodeActor;
    /// Require local scheduler authority and an available committed clock.
    fn check(&self) -> impl Future<Output = ReadResult<()>> + Send;
    /// Read at a committed barrier.
    fn read(&self, query: Query) -> impl Future<Output = ReadResult<View>> + Send;
    /// Verify the native offer for this exact request generation, node
    /// incarnation and reservation revision. A host role alone is insufficient.
    fn verified_offer(
        &self,
        expected: EphemeralAdmission,
    ) -> impl Future<Output = StorageResult<bool>> + Send;
    /// Commit locally under the same scheduler authority and clock
    /// qualification. An admission still requires a current offer at submission.
    fn commit(&self, command: Command) -> impl Future<Output = StorageResult<Outcome>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Admission {
    NoCandidate,
    NoVerifiedOffer,
    CandidateChanged,
    Admitted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Iteration {
    pub examined: usize,
    pub expired: usize,
    pub admission: Admission,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Store(StoreError),
    Rejected(ErrorCode),
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Process at most one batch of expiry targets and one fair admission.
/// A later iteration always reads fresh committed state after a failed or
/// uncertain submission. Apply rechecks the candidate and lease generation.
pub async fn step(control: &impl Control, targets: &[ExpiryTarget]) -> Result<Iteration, Failure> {
    control.check().await?.map_err(Failure::Rejected)?;
    let actor = Actor::Node(control.actor());
    let targets = &targets[..targets.len().min(EXPIRY_BATCH)];
    let expired = expire(control, actor, targets).await?;
    let admission = admit(control, actor).await?;
    Ok(Iteration {
        examined: targets.len(),
        expired,
        admission,
    })
}

async fn expire(
    control: &impl Control,
    actor: Actor,
    targets: &[ExpiryTarget],
) -> Result<usize, Failure> {
    if targets.is_empty() {
        return Ok(0);
    }
    let View::Clock(at) = read(control, Actor::Internal, QueryKind::Clock).await? else {
        return Err(StoreError::Corrupt.into());
    };
    let mut expired = 0;
    for &target in targets {
        if at < target.deadline {
            continue;
        }
        match commit(
            control,
            actor,
            Mutation::ExpireEphemeral {
                project: target.project,
                request_id: target.request_id,
                generation: target.generation,
            },
        )
        .await?
        {
            Applied::Resource(Resource::Ephemeral(request))
                if matches!(
                    request.state,
                    EphemeralState::DeadlinePassed | EphemeralState::Expired
                ) =>
            {
                expired += 1;
            }
            Applied::Rejected(ErrorCode::EphemeralTransition | ErrorCode::NotFound) => {}
            Applied::Rejected(code) => return Err(Failure::Rejected(code)),
            _ => return Err(StoreError::Corrupt.into()),
        }
    }
    Ok(expired)
}

async fn admit(control: &impl Control, actor: Actor) -> Result<Admission, Failure> {
    let View::EphemeralAdmission(expected) =
        read(control, actor, QueryKind::PlanEphemeralAdmission).await?
    else {
        return Err(StoreError::Corrupt.into());
    };
    let Some(expected) = expected else {
        return Ok(Admission::NoCandidate);
    };
    if !control.verified_offer(expected).await? {
        return Ok(Admission::NoVerifiedOffer);
    }
    let lease_id = Uuid::new_v4();
    match commit(
        control,
        actor,
        Mutation::AdmitEphemeral { expected, lease_id },
    )
    .await?
    {
        Applied::Resource(Resource::Ephemeral(request))
            if request.state == EphemeralState::Admitted =>
        {
            Ok(Admission::Admitted)
        }
        Applied::Rejected(ErrorCode::EphemeralAdmissionChanged) => Ok(Admission::CandidateChanged),
        Applied::Rejected(code) => Err(Failure::Rejected(code)),
        _ => Err(StoreError::Corrupt.into()),
    }
}

async fn read(control: &impl Control, actor: Actor, kind: QueryKind) -> Result<View, Failure> {
    control
        .read(Query { actor, at: 0, kind })
        .await?
        .map_err(Failure::Rejected)
}

async fn commit(
    control: &impl Control,
    actor: Actor,
    mutation: Mutation,
) -> StorageResult<Applied> {
    let id = Uuid::new_v4();
    let Outcome::V1(applied) = control
        .commit(Command::V2(CommandV2 {
            actor,
            at: 0,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            if_match: None,
            mutation,
        }))
        .await?;
    Ok(applied)
}

#[cfg(test)]
mod tests;
