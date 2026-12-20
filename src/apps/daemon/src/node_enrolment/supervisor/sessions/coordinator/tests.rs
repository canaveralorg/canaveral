//! The coordinator's pure checks: the pinned inventory, the verification of
//! a preparation and the challenge digest. The socket tests in
//! `live::tests::maintenance::coordinator` drive whole rounds.
use super::*;
use crate::node_enrolment::supervisor::sessions::tests::fixture;
use canaveral_supervisor::{Deadline, Instant};

const SECOND: u64 = 1_000_000_000;
const DURATION: u64 = 600 * SECOND;
/// A test-only bound. It is not a qualified host value.
const BOUND: MaintenanceClockBound = MaintenanceClockBound::qualified(SECOND, DURATION);
const POSITION: LogPosition = LogPosition {
    term: 3,
    leader: Uuid::from_u128(0x71),
    index: 10,
};

fn exact(permit: u64) -> Exact {
    let mut exact = fixture(permit, Uuid::from_u128(0xb007), State::Running).exact;
    exact.execution.execution_generation = Uuid::from_u128(0x6e00 + u128::from(permit));
    exact
}

#[test]
fn a_pin_names_distinct_executions_of_one_host_incarnation() {
    let (first, second) = (exact(6), exact(7));
    let host = first.execution.node;
    let pinned = Pinned::new(host, [second, first]).unwrap();
    assert_eq!(pinned.host(), host);
    assert_eq!(
        pinned.executions.keys().copied().collect::<Vec<_>>(),
        vec![first.key.slot(), second.key.slot()]
    );

    let other_incarnation = NodeActor {
        incarnation: host.incarnation + 1,
        ..host
    };
    let mut same_generation = second;
    same_generation.execution.execution_generation = first.execution.execution_generation;
    let refused: [(NodeActor, Vec<Exact>); 5] = [
        (host, vec![]),
        (other_incarnation, vec![first]),
        (host, vec![first, first]),
        (host, vec![first, same_generation]),
        (
            host,
            (1..=MAX_OFFER_CHALLENGES as u64 + 1).map(exact).collect(),
        ),
    ];
    for (host, executions) in refused {
        assert_eq!(
            Pinned::new(host, executions),
            Err(Failure::InvalidInventory)
        );
    }
}

fn view(exact: Exact, state: State) -> SessionView {
    SessionView {
        exact,
        state,
        stop_evidence: None,
    }
}

#[test]
fn a_vm_pin_requires_the_admitted_permit_and_a_vm_binding() {
    let a = exact(6);
    let work = a.key.work;
    let permit = work.permit.id;
    let pick = |id, binding| {
        pin(
            a.execution.node,
            a.key.installation,
            a.key.epoch,
            [(a.execution, id, binding)],
            &[],
            &[view(a, State::Running)],
        )
    };
    let unbound = Err(Failure::Inventory(Mismatch::Unbound(a.key.slot())));
    assert_eq!(pick(permit + 1, LeaseBinding::Vm), unbound);
    let container = LeaseBinding::Container {
        work,
        launch: canaveral_domain::Fingerprint::of(b"placement"),
    };
    assert_eq!(pick(permit, container), unbound);
    assert_eq!(
        pick(permit, LeaseBinding::Vm),
        Pinned::new(a.execution.node, [a])
    );
}

#[test]
fn a_derived_pin_maps_every_committed_execution_of_the_host_exactly() {
    use Failure::{Inventory, Snapshot};
    let (a, b, c) = (exact(6), exact(7), exact(8));
    let host = a.execution.node;
    let (installation, epoch) = (a.key.installation, a.key.epoch);
    let elsewhere = NodeActor {
        node_id: Uuid::from_u128(0xe15e),
        incarnation: 1,
    };
    let mut remote = c.execution;
    remote.node = elsewhere;
    remote.execution_generation = Uuid::from_u128(0x7e00);
    let committed = vec![a.execution, b.execution, remote];
    let running = vec![view(a, State::Running), view(b, State::Running)];
    let pinned = |committed: &[ProtectedExecution],
                  in_flight: &[NodeActor],
                  listed: &[SessionView]| {
        pin(
            host,
            installation,
            epoch,
            committed.iter().map(|execution| {
                let permit = if execution.execution_generation == a.execution.execution_generation {
                    a.key.work.permit.id
                } else {
                    b.key.work.permit.id
                };
                (*execution, permit, LeaseBinding::Vm)
            }),
            in_flight,
            listed,
        )
    };

    // Another node's execution and placement are not this host's, and an
    // uncommitted session that stopped holds no authority.
    let mut listed = running.clone();
    listed.push(view(c, State::Stopped));
    assert_eq!(
        pinned(&committed, &[elsewhere], &listed),
        Ok(Pinned::new(host, [a, b]).unwrap())
    );

    let other_incarnation = NodeActor {
        incarnation: host.incarnation + 1,
        ..host
    };
    let mut stale = committed.clone();
    stale[1].node = other_incarnation;
    let mut epoch_two = committed.clone();
    epoch_two[1].epoch += 1;
    let mut foreign = committed.clone();
    foreign[0].installation_id = Uuid::from_u128(0xf0);
    let refused: [(Vec<ProtectedExecution>, Vec<NodeActor>, Failure); 4] = [
        (
            committed.clone(),
            vec![other_incarnation],
            Snapshot(Unpinned::Pending),
        ),
        (
            stale,
            vec![],
            Snapshot(Unpinned::StaleHost(other_incarnation)),
        ),
        (
            epoch_two,
            vec![],
            Snapshot(Unpinned::OtherInstallation(
                b.execution.execution_generation,
            )),
        ),
        (
            foreign,
            vec![],
            Snapshot(Unpinned::OtherInstallation(
                a.execution.execution_generation,
            )),
        ),
    ];
    for (committed, in_flight, failure) in refused {
        assert_eq!(pinned(&committed, &in_flight, &running), Err(failure));
    }

    // Each listing that does not map the committed executions one to one
    // onto running sessions bound to them.
    let mut rebooted = b;
    rebooted.execution.boot_origin = Uuid::from_u128(0xb008);
    let mut moved = b;
    moved.key.work.permit.id += 10;
    let mut unbound = b;
    unbound.key.work.object.id = Uuid::from_u128(0x0b);
    let mut local = b;
    local.key.work.permit.protection = PermanentProtection::Local;
    let mut away = c;
    away.execution.node = other_incarnation;
    let listings: [(Vec<SessionView>, Failure); 10] = [
        (
            vec![view(a, State::Running)],
            Snapshot(Unpinned::Unlisted(b.execution.execution_generation)),
        ),
        (
            vec![view(a, State::Running), view(rebooted, State::Running)],
            Inventory(Mismatch::Changed(b.key.slot())),
        ),
        (
            vec![
                view(a, State::Running),
                view(b, State::Running),
                view(moved, State::Running),
            ],
            Inventory(Mismatch::Duplicate(moved.key.slot())),
        ),
        (
            vec![
                view(a, State::Running),
                view(b, State::Running),
                view(b, State::Running),
            ],
            Inventory(Mismatch::Duplicate(b.key.slot())),
        ),
        (
            vec![view(a, State::Running), view(unbound, State::Running)],
            Inventory(Mismatch::Unbound(b.key.slot())),
        ),
        (
            vec![view(a, State::Running), view(local, State::Running)],
            Inventory(Mismatch::Unbound(b.key.slot())),
        ),
        (
            vec![view(a, State::Running), view(b, State::Uncertain)],
            Inventory(Mismatch::Uncertain(b.key.slot())),
        ),
        (
            vec![view(a, State::Running), view(b, State::Prepared)],
            Inventory(Mismatch::NotRunning(b.key.slot())),
        ),
        (
            vec![
                view(a, State::Running),
                view(b, State::Running),
                view(c, State::Prepared),
            ],
            Inventory(Mismatch::Extra(c.key.slot())),
        ),
        (
            vec![
                view(a, State::Running),
                view(b, State::Running),
                view(away, State::Uncertain),
            ],
            Inventory(Mismatch::OtherHost(c.key.slot())),
        ),
    ];
    for (listed, failure) in listings {
        assert_eq!(pinned(&committed, &[], &listed), Err(failure), "{listed:?}");
    }
    let mut stopped = running.clone();
    stopped[1].state = State::Stopped;
    assert_eq!(
        pinned(&committed, &[], &stopped),
        Err(Inventory(Mismatch::NotRunning(b.key.slot())))
    );

    // A host without a committed execution has nothing to pin, and a
    // snapshot that repeats an execution is malformed.
    assert_eq!(pinned(&[remote], &[], &[]), Err(Failure::InvalidInventory));
    assert_eq!(
        pinned(&[a.execution, a.execution], &[], &running[..1]),
        Err(Failure::InvalidInventory)
    );
}

#[test]
fn a_preparation_verifies_only_for_its_own_offer_request_list_and_charge() {
    let request = MaintenanceRequest {
        id: Uuid::from_u128(0x5000),
        execution: fixture(6, Uuid::from_u128(0xb007), State::Running)
            .heartbeat
            .execution,
        origin: canaveral_supervisor::ClockOrigin {
            boot: Uuid::from_u128(0xb007),
            supervisor: 1,
        },
        sent: Instant(30),
    };
    let challenges = [Uuid::from_u128(0x10), request.id];
    let digest = challenge_digest(&challenges);
    let due = 30 + DURATION - SECOND;
    let prepared = PreparedMaintenance {
        position: log_id(POSITION),
        request,
        challenges: digest,
        deadline: Deadline {
            sent: request.sent,
            duration_ns: DURATION,
            due: Instant(due),
            initiate_by: Instant(due + SECOND),
            complete_by: Instant(due + 2 * SECOND),
        },
    };
    let check = |prepared: &PreparedMaintenance| {
        verified(prepared, request, POSITION, DURATION, BOUND, digest)
    };
    assert!(check(&prepared));

    type Change = fn(&mut PreparedMaintenance);
    let changes: [Change; 9] = [
        |p| p.position.index += 1,
        |p| p.request.id = Uuid::from_u128(0x10),
        |p| p.challenges[0] ^= 1,
        |p| p.deadline.sent = Instant(31),
        |p| p.deadline.duration_ns -= 1,
        // Charged with less than the bound's loss.
        |p| p.deadline.due = Instant(p.deadline.due.0 + 1),
        |p| p.deadline.due = p.deadline.sent,
        |p| p.deadline.initiate_by = Instant(p.deadline.due.0 - 1),
        |p| p.deadline.complete_by = p.deadline.initiate_by,
    ];
    for change in changes {
        let mut forged = prepared;
        change(&mut forged);
        assert!(!check(&forged), "{forged:?} verified");
    }
    // A bound that charges more than the preparation did.
    let wider = MaintenanceClockBound::qualified(2 * SECOND, DURATION);
    assert!(!verified(
        &prepared, request, POSITION, DURATION, wider, digest
    ));
    assert!(!verified(
        &prepared,
        request,
        POSITION,
        DURATION,
        BOUND,
        challenge_digest(&[request.id]),
    ));
}

#[test]
fn the_challenge_digest_binds_the_whole_ordered_list() {
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    assert_eq!(challenge_digest(&[a, b]), challenge_digest(&[a, b]));
    assert_ne!(challenge_digest(&[a, b]), challenge_digest(&[b, a]));
    assert_ne!(challenge_digest(&[a, b]), challenge_digest(&[a]));
    assert_ne!(challenge_digest(&[]), challenge_digest(&[a]));
}
