//! Terminal reports from enrolled VM hosts. A transport nonce belongs to
//! one exchange. A receipt belongs to the exact run and report, including
//! across a lost reply, a fresh connection or a later replacement permit.
use super::*;

fn exact_work(subject: SubjectId, work: PermanentWork, execution: ProtectedExecution) -> bool {
    matches!(
        work.object.collection,
        Collection::Permanent {
            resource_kind: PermanentKind::Vm,
            ..
        }
    ) && work.replica == 0
        && work.permit.id != 0
        && work.permit.reservation_revision.is_some()
        && work.node() == subject.actor()
        && execution.installation_id == subject.installation_id
        && execution.node == subject.actor()
        && execution.epoch == EPOCH
        && !execution.execution_generation.is_nil()
        && !execution.boot_origin.is_nil()
        && execution.supervisor_origin != 0
        && execution.workload_id == permanent_assignment(work.object, work.replica)
        && execution.generation == work.generation()
}

fn command(subject: SubjectId, stop: &placement::VmStop) -> Result<CommandV2, Failure> {
    let placement::VmStop {
        work,
        execution,
        report,
    } = stop;
    if !exact_work(subject, *work, *execution)
        || report.replica != work.replica
        || report.permit_id != work.permit.id
        || report.generation != work.generation()
        || report.state != ReplicaState::Stopped
        || !(report.stop_evidence == Some(StopEvidence::ExitConfirmed)
            || (work.permit.protection == PermanentProtection::FailoverProtected
                && report.stop_evidence == Some(StopEvidence::AbsenceConfirmed)))
    {
        return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
    }
    let bytes = serde_json::to_vec(&("canaveral-vm-stop-v1", stop)).map_err(|_| crypto_error())?;
    let fingerprint = Fingerprint::of(&bytes);
    let id = uuid::Builder::from_custom_bytes(
        fingerprint.bytes()[..16].try_into().expect("digest prefix"),
    )
    .into_uuid();
    Ok(CommandV2 {
        actor: Actor::Node(subject.actor()),
        at: now(),
        if_match: None,
        operation: Some(Operation { id, fingerprint }),
        mutation: if report.stop_evidence == Some(StopEvidence::AbsenceConfirmed) {
            Mutation::UpdatePermanentRun {
                work: *work,
                update: PermanentRunUpdate::AbandonVmStart {
                    execution: *execution,
                    start_challenge: None,
                },
            }
        } else {
            Mutation::ReportPermanent {
                object: work.object,
                report: report.clone(),
            }
        },
    })
}

async fn read(store: &SqliteStore, actor: Actor, kind: QueryKind) -> Result<View, Failure> {
    Ok(store
        .read(Query {
            actor,
            at: now(),
            kind,
        })
        .await
        .map_err(|_| Failure::Api(ErrorCode::Unavailable))?
        .map_err(Failure::Api)?
        .value)
}

async fn recorded(store: &SqliteStore, command: &CommandV2) -> Result<bool, Failure> {
    match read(
        store,
        command.actor,
        QueryKind::Replay(Box::new(command.clone())),
    )
    .await?
    {
        View::Replay(Some(Outcome::V1(Applied::Recorded { .. }))) => Ok(true),
        View::Replay(Some(Outcome::V1(Applied::Resource(_))))
            if matches!(command.mutation, Mutation::UpdatePermanentRun { .. }) =>
        {
            Ok(true)
        }
        View::Replay(None) => Ok(false),
        _ => Err(Failure::Api(ErrorCode::Unavailable)),
    }
}

// Read the admission first. Its permit ID and execution UUID can never be
// rebound. Apply rechecks the actor and current permit, so an intervening
// move cannot turn this report into a stop for another run.
async fn current(
    store: &SqliteStore,
    work: PermanentWork,
    execution: ProtectedExecution,
    never_started: bool,
) -> Result<bool, Failure> {
    let admission = read(
        store,
        Actor::Internal,
        QueryKind::LeaseAdmission {
            execution_generation: execution.execution_generation,
        },
    )
    .await?;
    let admission_matches = match admission {
        View::LeaseAdmission(Some(a)) => {
            a.execution == execution
                && a.binding == LeaseBinding::Vm
                && a.permit_id == work.permit.id
        }
        View::LeaseAdmission(None) => never_started,
        _ => false,
    };
    if !admission_matches {
        return Ok(false);
    }
    let view = read(
        store,
        Actor::Node(work.node()),
        QueryKind::PermanentExecution {
            object: work.object,
            replica: work.replica,
        },
    )
    .await?;
    // A draining host is no longer runnable and must still report a halt.
    Ok(matches!(view, View::PermanentExecution(view) if view.permit == Some(work.permit)))
}

pub(super) async fn accept(
    services: &Services<'_>,
    checkpoint: &Checkpoint,
    subject: SubjectId,
    stop: &placement::VmStop,
) -> Result<(), Failure> {
    let command = command(subject, stop)?;
    let store = services.store.as_ref();
    let unavailable = || Failure::Api(ErrorCode::Unavailable);
    let epoch = services
        .renewal_lane
        .check_membership(store)
        .await
        .map_err(|_| unavailable())?;
    let authority = store
        .leader_command_authority()
        .await
        .map_err(|_| unavailable())?;
    services
        .renewal_lane
        .check_position(authority.membership)
        .map_err(|_| unavailable())?;
    let roster = canaverald::control_renewal::roster_from_verified_checkpoint(checkpoint, epoch)
        .ok_or_else(unavailable)?;
    if !services
        .renewal_lane
        .permits_placement(&roster, LeaseBinding::Vm)
        || !roster.keys.contains_key(&authority.leader.node_id)
        || roster.id.index != authority.membership.index
        || roster.id.term != authority.membership.term
        || roster.id.leader != authority.membership.leader
    {
        return Err(unavailable());
    }
    if recorded(store, &command).await? {
        return Ok(());
    }
    let result = match current(
        store,
        stop.work,
        stop.execution,
        stop.report.stop_evidence == Some(StopEvidence::AbsenceConfirmed),
    )
    .await
    {
        Ok(true) => {
            propose(
                store,
                services.signal,
                command.actor,
                command.mutation.clone(),
                command.operation.clone(),
            )
            .await
        }
        Ok(false) => Err(Failure::Api(ErrorCode::PermanentReportAuthority)),
        Err(error) => Err(error),
    };
    // Two copies can race through admission and one can lose the current
    // permit before apply. Never infer success from a missing admission or
    // the domain's generic "already stopped" response.
    if recorded(store, &command).await? {
        return Ok(());
    }
    Err(result.err().unwrap_or_else(unavailable))
}

pub(super) async fn withdrawn(
    store: &SqliteStore,
    subject: SubjectId,
    stop: &placement::VmStop,
) -> Result<bool, Failure> {
    command(subject, stop)?;
    if stop.report.stop_evidence != Some(StopEvidence::AbsenceConfirmed) {
        return Ok(false);
    }
    let reply = read(
        store,
        Actor::Node(subject.actor()),
        QueryKind::ClusterVmWithdrawal { work: stop.work },
    )
    .await?;
    Ok(matches!(reply, View::ClusterVmWithdrawal(true)))
}

pub(super) async fn running(
    store: &SqliteStore,
    subject: SubjectId,
    work: PermanentWork,
    execution: ProtectedExecution,
) -> Result<(), Failure> {
    let report = ReplicaReport {
        permit_id: work.permit.id,
        replica: work.replica,
        generation: work.generation(),
        sequence: 1,
        exits: 0,
        restarts: 0,
        state: ReplicaState::Ready,
        stop_evidence: None,
    };
    if !exact_work(subject, work, execution)
        || work.permit.protection != PermanentProtection::FailoverProtected
        || !current(store, work, execution, false).await?
    {
        return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
    }
    let bytes = serde_json::to_vec(&("canaveral-vm-running-v1", work, execution, &report))
        .map_err(|_| crypto_error())?;
    let fingerprint = Fingerprint::of(&bytes);
    let id = uuid::Builder::from_custom_bytes(
        fingerprint.bytes()[..16].try_into().expect("digest prefix"),
    )
    .into_uuid();
    let (_, Outcome::V1(outcome)) = store
        .propose_local_with_index(Command::V2(CommandV2 {
            actor: Actor::Node(subject.actor()),
            at: 0,
            operation: Some(Operation { id, fingerprint }),
            if_match: None,
            mutation: Mutation::ReportPermanent {
                object: work.object,
                report,
            },
        }))
        .await
        .map_err(|_| Failure::Network)?;
    match outcome {
        Applied::Rejected(code) => Err(Failure::Api(code)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_enrolment::supervisor::sessions::{tests::fixture, State};

    #[test]
    fn protected_terminal_observation_preserves_the_exact_scope_evidence() {
        let session = fixture(1, Uuid::new_v4(), State::Prepared);
        let work = session.exact.key.work;
        let execution = session.exact.execution;
        let subject = SubjectId {
            installation_id: execution.installation_id,
            node_id: execution.node.node_id,
            incarnation: execution.node.incarnation,
        };
        let mut stop = placement::VmStop {
            work,
            execution,
            report: ReplicaReport {
                permit_id: work.permit.id,
                replica: work.replica,
                generation: work.generation(),
                sequence: 2,
                state: ReplicaState::Stopped,
                exits: 0,
                restarts: 0,
                stop_evidence: None,
            },
        };
        assert!(command(subject, &stop).is_err());
        stop.report.stop_evidence = Some(StopEvidence::AbsenceConfirmed);
        assert!(matches!(command(subject, &stop).unwrap().mutation,
            Mutation::UpdatePermanentRun { work: reported, update: PermanentRunUpdate::AbandonVmStart { execution: source, .. } }
            if reported == work && source == execution));
        stop.report.stop_evidence = Some(StopEvidence::ExitConfirmed);
        assert!(
            matches!(command(subject, &stop).unwrap().mutation, Mutation::ReportPermanent { object, report }
            if object == work.object && report == stop.report)
        );
        stop.execution.generation += 1;
        assert!(command(subject, &stop).is_err());
    }
}
