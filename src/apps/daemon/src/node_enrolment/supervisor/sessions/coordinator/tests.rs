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
