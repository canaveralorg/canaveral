use super::control::Authority;
use super::*;
use canaveral_store::{
    replication::{PromiseRequest, PromiseScope, RenewalInstant, Revision},
    SqliteStore,
};
use canaveral_supervisor::{
    promise::{ActivationProof, Signed, Statement},
    renewal::{LeaseDuration, LogId},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Roster,
    Reserve {
        promise: Box<canaveral_supervisor::promise::Request>,
    },
}

pub(super) async fn answer(
    store: &SqliteStore,
    subject: SubjectId,
    checkpoint: &Checkpoint,
    applied_epoch: u64,
    ca: &Authority,
    request: Request,
) -> Result<Signed, Failure> {
    let unavailable = || Failure::Api(ErrorCode::Unavailable);
    let roster = canaverald::control_renewal::renewal_roster_at_epoch(checkpoint, applied_epoch)
        .ok_or_else(unavailable)?;
    let issuer = ca.node.node_id;
    if !roster.can_sign(issuer) || checkpoint.authorities.get(&issuer) != Some(&ca.certificate) {
        return Err(unavailable());
    }
    let duration = LeaseDuration(LEASE_DURATION_NS);
    let policy = roster.policy(duration);
    let Some((revision, scopes)) = store.promise_roster().await.map_err(|_| unavailable())? else {
        return Err(unavailable());
    };
    if revision != revision_of(roster.id) {
        return Err(unavailable());
    }
    let statement = match request {
        Request::Roster => Statement::Roster(ActivationProof {
            installation: roster.installation,
            epoch: roster.epoch,
            policy,
            activations: scopes
                .iter()
                .map(|scope| {
                    let PromiseScope::Activation { activation, .. } = scope else {
                        return Err(unavailable());
                    };
                    Ok(LogId {
                        index: activation.index,
                        term: activation.term,
                        leader: activation.leader,
                    })
                })
                .collect::<Result<_, Failure>>()?,
        }),
        Request::Reserve { promise } => {
            let heartbeat = promise.heartbeat;
            let execution = renewal::execution(heartbeat);
            if execution.installation_id != subject.installation_id
                || execution.node != subject.actor()
                || execution.epoch != applied_epoch
                || heartbeat.policy != policy
                || heartbeat.request.challenge == 0
            {
                return Err(Failure::Api(ErrorCode::InvalidRequest));
            }
            let scope = scopes
                .get(usize::from(promise.list))
                .ok_or_else(unavailable)?;
            if !matches!(scope, PromiseScope::Activation { activation, .. }
                if *activation == revision_of(promise.activation))
            {
                return Err(unavailable());
            }
            let request = PromiseRequest {
                target: execution.node.into(),
                execution: Some(execution),
                scope: scope.clone(),
                challenge: Uuid::from_u128(u128::from(heartbeat.request.challenge)),
                sent: RenewalInstant {
                    origin: heartbeat.request.origin.boot,
                    elapsed_nanos: heartbeat.request.sent.0,
                },
                duration_nanos: duration.0,
            };
            // The store returns only once the exact reservation has committed.
            if store
                .reserve_channel_promise(request, revision)
                .await
                .map_err(|_| unavailable())?
                .is_none()
            {
                return Err(unavailable());
            }
            Statement::Reserved(*promise)
        }
    };
    let key = key_from_base64(&ca.private_key)?;
    let message = Signed::signing_bytes(issuer, &statement).map_err(|_| unavailable())?;
    let signature = key.sign(&message).map_err(|_| unavailable())?;
    if let Statement::Reserved(request) = &statement {
        record_reserved(issuer, request, crate::remote_placement::boot_time().ok());
    }
    Ok(Signed {
        issuer,
        statement,
        signature,
    })
}

/// One record per reserved promise this voter signed, written after the
/// store committed the reservation and the signature exists. A refusal
/// writes nothing. A retry of the same reservation signs again and writes
/// the same identifiers again. Identifiers and nanosecond values are decimal
/// strings: `sent_ns` and `deadline_ns` are on the host's `host_boot`, and
/// `boot_ns` is this voter's CLOCK_BOOTTIME on `boot`. See docs/vm-dispatch.md.
fn record_reserved(
    issuer: Uuid,
    request: &canaveral_supervisor::promise::Request,
    signed: Option<canaveral_domain::PlacementTime>,
) {
    let heartbeat = request.heartbeat;
    let (execution, sent) = (heartbeat.execution, heartbeat.request);
    let duration = heartbeat.policy.duration.0;
    tracing::info!(
        target: "canaveral::vm_promise_evidence",
        event = "reserved_promise_signed", issuer = %issuer,
        installation = %execution.target.installation, host = %execution.target.host,
        workload = %execution.target.workload, execution = %execution.generation,
        epoch = %execution.placement.epoch, incarnation = %execution.placement.incarnation,
        generation = %execution.placement.generation, host_boot = %sent.origin.boot,
        supervisor = %sent.origin.supervisor, challenge = %sent.challenge,
        sent_ns = %sent.sent.0, duration_ns = %duration,
        deadline_ns = sent.sent.0.checked_add(duration).map(tracing::field::display),
        list = request.list, activation_index = %request.activation.index,
        activation_term = %request.activation.term,
        activation_leader = %request.activation.leader,
        boot = signed.as_ref().map(|at| tracing::field::display(at.boot)),
        boot_ns = signed.as_ref().map(|at| tracing::field::display(at.elapsed_nanos)),
        "reserved continuation promise signed"
    );
}

fn revision_of(id: LogId) -> Revision {
    Revision {
        index: id.index,
        term: id.term,
        leader: id.leader,
    }
}
