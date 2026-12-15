//! Compute-owned pieces of a local run: the virtual machine restart after a
//! committed exit. The domain owns the restart back-off and publishes whether
//! the restart is due; this host never reads the clock to decide it.

use super::owner::ExecutionOwner;
use crate::workload_host::DriverStep;
use canaveral_domain::{PermanentObservationState, PermanentRun};

/// The next effect for a runnable, observed run. `restart_due` is the
/// domain's verdict for the current permit's committed exit.
pub(super) fn next_running_effect(
    run: Option<PermanentRun>,
    restart_due: bool,
    owner: Option<ExecutionOwner>,
    state: PermanentObservationState,
    exits: u32,
    uncertain: bool,
) -> Option<(DriverStep, Option<u16>)> {
    match state {
        PermanentObservationState::Absent if !uncertain => Some((DriverStep::Create, None)),
        PermanentObservationState::Stopped if !uncertain => Some((DriverStep::Start, None)),
        PermanentObservationState::Exited { container, .. } => {
            // A service restarts through a fresh permit after its run retires.
            if owner == Some(ExecutionOwner::Container) {
                return None;
            }
            restart_effect(run, restart_due, exits, container)
        }
        _ => None,
    }
}

/// The restart of an exited run, once control committed the exit with a
/// restart and the domain reports its back-off as passed. `container`
/// restarts one component; `None` restarts the whole machine.
fn restart_effect(
    run: Option<PermanentRun>,
    restart_due: bool,
    exits: u32,
    container: Option<u16>,
) -> Option<(DriverStep, Option<u16>)> {
    run.and_then(|run| run.exit)
        .filter(|exit| exit.count == exits && exit.restart && restart_due)
        .map(|_| (DriverStep::Start, container))
}

#[cfg(test)]
mod tests {
    use super::restart_effect;
    use crate::workload_host::DriverStep;
    use canaveral_domain::{
        Collection, NodeActor, Object, PermanentExit, PermanentKind, PermanentProtection,
        PermanentRun, PermanentWork, ProjectScope, ReportPermit,
    };
    use uuid::Uuid;

    fn run(exit: Option<PermanentExit>) -> PermanentRun {
        PermanentRun {
            work: PermanentWork {
                object: Object {
                    collection: Collection::Permanent {
                        project: ProjectScope {
                            organisation_id: Uuid::from_u128(1),
                            project_id: Uuid::from_u128(2),
                        },
                        resource_kind: PermanentKind::Vm,
                    },
                    id: Uuid::from_u128(3),
                },
                replica: 0,
                permit: ReportPermit {
                    id: 5,
                    reservation_revision: Some(4),
                    protection: PermanentProtection::Local,
                    node: NodeActor {
                        node_id: Uuid::from_u128(6),
                        incarnation: 1,
                    },
                    generation: 3,
                },
            },
            retiring: false,
            first_dispatch: None,
            hold: None,
            resolution: None,
            sample: None,
            exit,
        }
    }

    #[test]
    fn an_exit_restarts_in_place_only_when_the_domain_reports_it_due() {
        let exit = |restart| PermanentExit {
            count: 2,
            observed_at: 10,
            restart,
        };
        let start = Some((DriverStep::Start, None));
        assert_eq!(
            restart_effect(Some(run(Some(exit(true)))), true, 2, None),
            start
        );
        // The back-off has not passed at the committed clock.
        assert_eq!(
            restart_effect(Some(run(Some(exit(true)))), false, 2, None),
            None
        );
        // The exit does not ask for a restart.
        assert_eq!(
            restart_effect(Some(run(Some(exit(false)))), true, 2, None),
            None
        );
        // The observed exits are newer than the committed exit.
        assert_eq!(
            restart_effect(Some(run(Some(exit(true)))), true, 3, None),
            None
        );
        assert_eq!(restart_effect(Some(run(None)), true, 2, None), None);
        assert_eq!(restart_effect(None, true, 2, None), None);
        assert_eq!(
            restart_effect(Some(run(Some(exit(true)))), true, 2, Some(1)),
            Some((DriverStep::Start, Some(1)))
        );
    }
}
