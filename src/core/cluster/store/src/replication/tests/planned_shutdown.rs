use super::{loss_inventory::placed_group, maintenance::collected, *};
use crate::replication::planned_shutdown::challenge_digest;
use canaveral_domain::{
    permanent_assignment, testing::compute::VmExecutionFixture, testing::ProtectedSequence,
    Applied, NodeActor, ProtectedExecution, LEASE_DURATION_NS,
};
use std::collections::BTreeMap;
use MaintenanceConfirmationError as ConfirmError;
use PlannedShutdownBlock as Block;

type Change<'a> = &'a dyn Fn(&mut InstalledMaintenanceConfirmation);
type Gate = PlannedShutdownConfirmations;

const SECOND: u64 = 1_000_000_000;
const DURATION: u64 = 600 * SECOND;
const SENT: u64 = 1_000 * SECOND;
const INSTALLATION: Uuid = Uuid::from_u128(62_001);
const LEADER: Uuid = Uuid::from_u128(62_002);
const CLOCK: Uuid = Uuid::from_u128(62_003);

fn marker() -> StoreMarker {
    StoreMarker {
        installation_id: INSTALLATION,
        node_id: LEADER,
        epoch: 4,
    }
}

fn authority() -> LeaderCommandAuthority {
    LeaderCommandAuthority {
        leader: PeerIdentity::from_marker(marker(), 2),
        term: 7,
        membership: Revision {
            term: 6,
            leader: LEADER,
            index: 20,
        },
    }
}

fn at(index: u64) -> LogPosition {
    LogPosition {
        term: 7,
        leader: LEADER,
        index,
    }
}

fn wide_host() -> NodeActor {
    NodeActor {
        node_id: Uuid::from_u128(62_101),
        incarnation: 3,
    }
}

fn narrow_host() -> NodeActor {
    NodeActor {
        node_id: Uuid::from_u128(62_102),
        incarnation: 5,
    }
}

fn requests(host: NodeActor) -> Vec<Uuid> {
    if host == wide_host() {
        vec![Uuid::from_u128(63_001), Uuid::from_u128(63_002)]
    } else {
        vec![Uuid::from_u128(63_003)]
    }
}

fn offer(index: u64) -> CommittedMaintenanceOffer {
    CommittedMaintenanceOffer {
        authority: authority(),
        position: at(index),
        proposal: MaintenanceProposal {
            hosts: [wide_host(), narrow_host()]
                .into_iter()
                .map(|host| MaintenanceHostRequests {
                    host,
                    challenges: requests(host),
                })
                .collect(),
            duration_ns: DURATION,
        },
    }
}

fn activation(offer: &CommittedMaintenanceOffer, index: u64) -> CommittedMaintenanceActivation {
    CommittedMaintenanceActivation {
        authority: authority(),
        position: at(index),
        offer: offer.position,
        acknowledgements: offer
            .proposal
            .hosts
            .iter()
            .map(|requests| MaintenanceAcknowledgement {
                host: requests.host,
                offer: offer.position,
                challenges: requests.challenges.clone(),
            })
            .collect(),
    }
}

/// The applied protected execution whose supervisor confirms `request`.
fn protected(host: NodeActor, request: Uuid) -> ProtectedExecution {
    ProtectedExecution {
        installation_id: INSTALLATION,
        workload_id: Uuid::from_u128(request.as_u128() + 1_000),
        node: host,
        generation: 9,
        execution_generation: Uuid::from_u128(request.as_u128() + 2_000),
        epoch: 4,
        boot_origin: Uuid::from_u128(host.node_id.as_u128() + 3_000),
        supervisor_origin: 1,
    }
}

fn all_protected() -> Vec<ProtectedExecution> {
    [wide_host(), narrow_host()]
        .into_iter()
        .flat_map(|host| {
            requests(host)
                .into_iter()
                .map(move |request| protected(host, request))
        })
        .collect()
}

fn applied() -> AppliedMaintenance {
    let offer = offer(30);
    let activation = activation(&offer, 31);
    let mut applied = AppliedMaintenance::for_test(
        marker(),
        Some(at(32)),
        Some(authority().membership),
        Some(offer),
        Some(activation),
        true,
    );
    applied.set_protected_for_test(all_protected());
    applied
}

/// A solicitation ID this controller never issued.
fn unissued() -> SolicitationId {
    SolicitationId::new(Uuid::from_u128(65_999)).unwrap()
}

/// The confirmation the supervisor of `request` returns at `sampled`, bound
/// to a solicitation this controller never issued. `reply` binds the one it
/// answers.
fn confirmation(host: NodeActor, request: Uuid, sampled: u64) -> InstalledMaintenanceConfirmation {
    let execution = protected(host, request);
    let due = SENT + DURATION - SECOND;
    InstalledMaintenanceConfirmation {
        execution: ConfirmedExecution {
            installation: execution.installation_id,
            host: host.node_id,
            workload: execution.workload_id,
            epoch: execution.epoch,
            incarnation: host.incarnation,
            placement_generation: execution.generation,
            generation: execution.execution_generation,
        },
        origin: SupervisorOrigin {
            boot: execution.boot_origin,
            supervisor: execution.supervisor_origin,
        },
        offer: at(30),
        activation: at(31),
        request,
        challenges: challenge_digest(&requests(host)),
        deadline: HostDeadline {
            sent: SENT,
            duration_ns: DURATION,
            due,
            initiate_by: due + SECOND,
            complete_by: due + 2 * SECOND,
        },
        solicitation: unissued(),
        sampled,
    }
}

fn actor(confirmation: &InstalledMaintenanceConfirmation) -> NodeActor {
    NodeActor {
        node_id: confirmation.execution.host,
        incarnation: confirmation.execution.incarnation,
    }
}

fn instant(elapsed_nanos: u64) -> RenewalInstant {
    RenewalInstant {
        origin: CLOCK,
        elapsed_nanos,
    }
}

fn solicit(
    gate: &mut Gate,
    host: NodeActor,
    request: Uuid,
    issued: u64,
) -> ConfirmationSolicitation {
    gate.solicit(host, request, instant(issued)).unwrap()
}

/// Deliver `confirmation` from `sender` as the reply to `solicitation`, as
/// the supervisor bound it to that solicitation's ID.
fn reply(
    gate: &mut Gate,
    sender: NodeActor,
    solicitation: ConfirmationSolicitation,
    confirmation: InstalledMaintenanceConfirmation,
    received: u64,
) -> Result<bool, ConfirmError> {
    let confirmation = InstalledMaintenanceConfirmation {
        solicitation: solicitation.id,
        ..confirmation
    };
    relay(gate, sender, solicitation, confirmation, received)
}

/// Deliver `confirmation` from `sender` with the echo `solicitation`, keeping
/// whatever solicitation the confirmation is bound to.
fn relay(
    gate: &mut Gate,
    sender: NodeActor,
    solicitation: ConfirmationSolicitation,
    confirmation: InstalledMaintenanceConfirmation,
    received: u64,
) -> Result<bool, ConfirmError> {
    gate.record(
        AuthenticatedMaintenanceConfirmation::from_authenticated(
            sender,
            solicitation,
            confirmation,
        ),
        instant(received),
    )
}

/// Solicit `confirmation`'s request at `issued` and deliver the reply from
/// its host at `received`.
fn answer(
    gate: &mut Gate,
    confirmation: InstalledMaintenanceConfirmation,
    issued: u64,
    received: u64,
) -> Result<bool, ConfirmError> {
    let host = actor(&confirmation);
    let solicitation = solicit(gate, host, confirmation.request, issued);
    reply(gate, host, solicitation, confirmation, received)
}

fn unit_timing() -> PlannedShutdownTiming {
    PlannedShutdownTiming {
        fast_host_ppm: 1_000_000,
        slow_controller_ppm: 1_000_000,
        stop_tail_real_ns: 1,
    }
}

/// Every named request solicited at controller sample `issued`, confirmed at
/// host sample `SENT + SECOND` and received at controller sample `received`.
fn solicited(issued: u64, received: u64) -> Gate {
    let mut gate = Gate::new(authority(), &applied()).unwrap();
    for host in [wide_host(), narrow_host()] {
        for request in requests(host) {
            assert_eq!(
                answer(
                    &mut gate,
                    confirmation(host, request, SENT + SECOND),
                    issued,
                    received
                ),
                Ok(true)
            );
        }
    }
    gate
}

fn complete(received: u64) -> Gate {
    solicited(received, received)
}

fn decide(
    gate: &Gate,
    timing: PlannedShutdownTiming,
    outage: u64,
    now: u64,
) -> Result<PlannedShutdownClearance, PlannedShutdownBlock> {
    gate.decide(authority(), &applied(), Some(timing), outage, instant(now))
}

#[test]
fn planned_shutdown_binds_the_supervisor_challenge_digest() {
    // SHA-256 of the supervisor's context and both IDs' bytes, computed
    // outside Rust with shasum.
    let expected = "020a08f682287320764cca03dec452bb378bf4735feed7650bf892b5f7893828";
    let digest = challenge_digest(&[Uuid::from_u128(61_001), Uuid::from_u128(61_002)]);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(hex, expected);
}

#[test]
fn planned_shutdown_counts_only_exact_authenticated_live_confirmations() {
    let mut gate = Gate::new(authority(), &applied()).unwrap();
    let [first, second] = requests(wide_host())[..] else {
        unreachable!()
    };
    let exact = confirmation(wide_host(), first, SENT + SECOND);
    let refused = |gate: &Gate, sender: NodeActor, change: Change| {
        let mut gate = gate.clone();
        let solicitation = solicit(&mut gate, wide_host(), first, 0);
        let mut confirmation = exact;
        change(&mut confirmation);
        let outcome = reply(&mut gate, sender, solicitation, confirmation, 0);
        assert_eq!(
            gate.decide(authority(), &applied(), Some(unit_timing()), 1, instant(0)),
            Err(Block::Missing(wide_host()))
        );
        outcome
    };
    let stale = NodeActor {
        incarnation: wide_host().incarnation + 1,
        ..wide_host()
    };
    // Another host, or another incarnation of the named host, cannot speak
    // for it, and an incarnation the activation does not name cannot count.
    assert_eq!(
        refused(&gate, narrow_host(), &|_| {}),
        Err(ConfirmError::OtherSender)
    );
    assert_eq!(
        refused(&gate, stale, &|_| {}),
        Err(ConfirmError::OtherSender)
    );
    assert_eq!(
        refused(&gate, stale, &|c| c.execution.incarnation =
            stale.incarnation),
        Err(ConfirmError::NotNamed)
    );
    // The exact offer and activation positions, not a replaced or
    // same-index entry from another term.
    let changes: [Change; 4] = [
        &|c| c.offer.index = 29,
        &|c| c.offer.term = 6,
        &|c| c.activation.index = 33,
        &|c| c.activation.leader = Uuid::from_u128(62_999),
    ];
    for change in changes {
        assert_eq!(
            refused(&gate, wide_host(), change),
            Err(ConfirmError::OtherActivation)
        );
    }
    // The request must be named for this host under the digest of its
    // whole challenge list.
    let changes: [Change; 4] = [
        &|c| c.request = Uuid::from_u128(63_003),
        &|c| c.request = Uuid::from_u128(63_999),
        &|c| c.challenges = challenge_digest(&[first]),
        &|c| c.challenges = challenge_digest(&[first, second, Uuid::from_u128(63_003)]),
    ];
    for change in changes {
        assert_eq!(
            refused(&gate, wide_host(), change),
            Err(ConfirmError::Challenge)
        );
    }
    assert_eq!(
        refused(&gate, wide_host(), &|c| c.execution.installation =
            Uuid::nil()),
        Err(ConfirmError::OtherInstallation)
    );
    assert_eq!(
        refused(&gate, wide_host(), &|c| c.execution.epoch = 3),
        Err(ConfirmError::OtherInstallation)
    );
    // The execution must be exactly a live protected execution of the
    // applied inventory: workload, placement and driver generations and the
    // supervisor clock origin all match.
    let changes: [Change; 6] = [
        &|c| c.execution.workload = Uuid::from_u128(64_101),
        &|c| c.execution.placement_generation = 10,
        &|c| c.execution.generation = Uuid::from_u128(64_102),
        &|c| {
            c.execution.generation =
                protected(narrow_host(), Uuid::from_u128(63_003)).execution_generation
        },
        &|c| c.origin.supervisor = 2,
        &|c| c.origin.boot = Uuid::from_u128(64_103),
    ];
    for change in changes {
        assert_eq!(
            refused(&gate, wide_host(), change),
            Err(ConfirmError::NotProtected)
        );
    }
    // The deadline follows the original request for the offered duration.
    let changes: [Change; 5] = [
        &|c| c.deadline.duration_ns = DURATION + 1,
        &|c| c.deadline.due = SENT + DURATION + 1,
        &|c| c.deadline.sent = c.deadline.due,
        &|c| c.deadline.initiate_by = c.deadline.due - 1,
        &|c| c.deadline.complete_by = c.deadline.initiate_by,
    ];
    for change in changes {
        assert_eq!(
            refused(&gate, wide_host(), change),
            Err(ConfirmError::Deadline)
        );
    }
    // A sample outside the live installation is not a confirmation.
    let changes: [Change; 2] = [&|c| c.sampled = c.deadline.due, &|c| c.sampled = SENT - 1];
    for change in changes {
        assert_eq!(
            refused(&gate, wide_host(), change),
            Err(ConfirmError::NotLive)
        );
    }

    // Every request of every named host must confirm.
    assert_eq!(answer(&mut gate, exact, 0, 0), Ok(true));
    assert_eq!(
        decide(&gate, unit_timing(), 1, 0),
        Err(Block::Missing(wide_host()))
    );
    let wide = confirmation(wide_host(), second, SENT + SECOND);
    assert_eq!(answer(&mut gate, wide, 0, 0), Ok(true));
    assert_eq!(
        decide(&gate, unit_timing(), 1, 0),
        Err(Block::Missing(narrow_host()))
    );
    let narrow = confirmation(narrow_host(), requests(narrow_host())[0], SENT + SECOND);
    assert_eq!(answer(&mut gate, narrow, 0, 0), Ok(true));
    let clearance = decide(&gate, unit_timing(), 1, 0).unwrap();
    assert_eq!(clearance.activation, at(31));
    assert_eq!(clearance.outage_real_ns, 1);
}

#[test]
fn planned_shutdown_accepts_only_solicited_correlated_replies() {
    let [first, second] = requests(wide_host())[..] else {
        unreachable!()
    };
    let narrow = requests(narrow_host())[0];
    let exact = confirmation(wide_host(), first, SENT + SECOND);
    let fresh = || Gate::new(authority(), &applied()).unwrap();

    // Solicitations name a host and request of the activation's offer.
    let mut gate = fresh();
    let stranger = NodeActor {
        incarnation: 4,
        ..wide_host()
    };
    assert_eq!(
        gate.solicit(stranger, first, instant(0)),
        Err(ConfirmError::NotNamed)
    );
    assert_eq!(
        gate.solicit(wide_host(), narrow, instant(0)),
        Err(ConfirmError::Challenge)
    );
    let issued = solicit(&mut gate, wide_host(), first, 0);
    assert_eq!(issued.authority, authority());
    assert_eq!((issued.host, issued.request), (wide_host(), first));
    assert_eq!((issued.offer, issued.activation), (at(30), at(31)));

    // An unsolicited confirmation never counts, even when it is exact.
    let forged = ConfirmationSolicitation {
        id: SolicitationId::new(Uuid::from_u128(65_001)).unwrap(),
        ..issued
    };
    assert_eq!(
        reply(&mut gate, wide_host(), forged, exact, 1),
        Err(ConfirmError::Unsolicited)
    );
    // Another host's solicitation is not this host's, and the attempt does
    // not use it up.
    let theirs = solicit(&mut gate, narrow_host(), narrow, 0);
    assert_eq!(
        reply(&mut gate, wide_host(), theirs, exact, 1),
        Err(ConfirmError::Unsolicited)
    );
    // A crossed term, another position or another request in the echo is a
    // mismatch, and uses the solicitation up.
    let crossed = ConfirmationSolicitation {
        authority: LeaderCommandAuthority {
            term: 8,
            ..authority()
        },
        ..issued
    };
    assert_eq!(
        reply(&mut gate, wide_host(), crossed, exact, 1),
        Err(ConfirmError::SolicitationMismatch)
    );
    assert_eq!(
        reply(&mut gate, wide_host(), issued, exact, 1),
        Err(ConfirmError::Unsolicited)
    );
    let echoes: [&dyn Fn(&mut ConfirmationSolicitation); 3] =
        [&|s| s.offer.index = 29, &|s| s.activation.term = 6, &|s| {
            s.request = second
        }];
    for change in echoes {
        let mut echo = solicit(&mut gate, wide_host(), first, 0);
        change(&mut echo);
        assert_eq!(
            reply(&mut gate, wide_host(), echo, exact, 1),
            Err(ConfirmError::SolicitationMismatch)
        );
    }
    let other_request = solicit(&mut gate, wide_host(), second, 0);
    assert_eq!(
        reply(&mut gate, wide_host(), other_request, exact, 1),
        Err(ConfirmError::SolicitationMismatch)
    );
    // Each solicitation is answered once.
    let once = solicit(&mut gate, wide_host(), first, 0);
    assert_eq!(reply(&mut gate, wide_host(), once, exact, 1), Ok(true));
    assert_eq!(
        reply(&mut gate, wide_host(), once, exact, 2),
        Err(ConfirmError::Unsolicited)
    );
    // The narrow host's solicitation is still outstanding.
    let narrow_reply = confirmation(narrow_host(), narrow, SENT + SECOND);
    assert_eq!(
        reply(&mut gate, narrow_host(), theirs, narrow_reply, 1),
        Ok(true)
    );

    // A solicitation from an earlier collection, as under an earlier term,
    // does not count in a later one.
    let mut earlier = fresh();
    let old = solicit(&mut earlier, wide_host(), first, 0);
    let mut later = fresh();
    assert_eq!(
        reply(&mut later, wide_host(), old, exact, 1),
        Err(ConfirmError::Unsolicited)
    );
    // Only the latest four solicitations per request stay outstanding.
    let mut gate = fresh();
    let dropped = solicit(&mut gate, wide_host(), first, 0);
    let kept: Vec<_> = (1..=4)
        .map(|issued| solicit(&mut gate, wide_host(), first, issued))
        .collect();
    assert_eq!(
        reply(&mut gate, wide_host(), dropped, exact, 5),
        Err(ConfirmError::Unsolicited)
    );
    assert_eq!(reply(&mut gate, wide_host(), kept[0], exact, 5), Ok(true));

    // The receipt must follow the solicitation on one controller clock.
    let mut gate = fresh();
    let early = solicit(&mut gate, wide_host(), first, 10);
    assert_eq!(
        reply(&mut gate, wide_host(), early, exact, 9),
        Err(ConfirmError::ClockBreak)
    );
    let restarted = solicit(&mut gate, wide_host(), first, 10);
    assert_eq!(
        gate.record(
            AuthenticatedMaintenanceConfirmation::from_authenticated(
                wide_host(),
                restarted,
                InstalledMaintenanceConfirmation {
                    solicitation: restarted.id,
                    ..exact
                },
            ),
            RenewalInstant {
                origin: Uuid::from_u128(62_004),
                elapsed_nanos: 20,
            },
        ),
        Err(ConfirmError::ClockBreak)
    );
    assert_eq!(
        decide(&gate, unit_timing(), 1, 20),
        Err(Block::Missing(wide_host()))
    );

    // A host that answers a solicitation issued after its earlier reply
    // arrived with no later sample did not sample after the solicitation.
    // Both requests block for the rest of the collection.
    let mut gate = complete(0);
    let replayed = confirmation(wide_host(), second, SENT + SECOND);
    assert_eq!(answer(&mut gate, replayed, 1, 2), Err(ConfirmError::Stale));
    assert_eq!(
        decide(&gate, unit_timing(), 1, 2),
        Err(Block::Ambiguous(wide_host()))
    );
    let later_sample = confirmation(wide_host(), second, SENT + 2 * SECOND);
    assert_eq!(
        answer(&mut gate, later_sample, 3, 4),
        Err(ConfirmError::Ambiguous)
    );
    // Overlapping solicitations may be answered in either order: a reply to
    // a solicitation issued before the other reply arrived is not stale.
    let mut gate = complete(0);
    let a = solicit(&mut gate, wide_host(), first, 10);
    let b = solicit(&mut gate, wide_host(), first, 11);
    let newer = InstalledMaintenanceConfirmation {
        sampled: SENT + 3 * SECOND,
        ..exact
    };
    let older = InstalledMaintenanceConfirmation {
        sampled: SENT + 2 * SECOND,
        ..exact
    };
    assert_eq!(reply(&mut gate, wide_host(), b, newer, 12), Ok(true));
    assert_eq!(reply(&mut gate, wide_host(), a, older, 13), Ok(false));
    assert!(decide(&gate, unit_timing(), 1, 13).is_ok());
}

#[test]
fn planned_shutdown_charges_rates_solicitation_age_stop_tail_and_outage() {
    // Each deadline leaves DURATION - 2s on the host clock at its sample.
    let host_left = DURATION - 2 * SECOND;
    let gate = complete(10 * SECOND);
    let now = 10 * SECOND;
    // At unit rates with a one-nanosecond stop tail, the outage must end
    // strictly before the due time.
    assert_eq!(
        decide(&gate, unit_timing(), host_left - 2, now)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, unit_timing(), host_left - 1, now),
        Err(Block::Expired(wide_host()))
    );
    // A host clock up to 25% fast reaches its due time in 80% of the time.
    let fast = PlannedShutdownTiming {
        fast_host_ppm: 1_250_000,
        ..unit_timing()
    };
    let budget = host_left / 5 * 4;
    assert_eq!(
        decide(&gate, fast, budget - 2, now).unwrap().margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, fast, budget - 1, now),
        Err(Block::Expired(wide_host()))
    );
    // The stop tail comes out of the same budget.
    let charged = PlannedShutdownTiming {
        stop_tail_real_ns: 4 * SECOND,
        ..fast
    };
    let budget = budget - 4 * SECOND;
    assert_eq!(
        decide(&gate, charged, budget - 1, now)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, charged, budget, now),
        Err(Block::Expired(wide_host()))
    );
    // Age since the solicitation counts on a controller clock that may run
    // at half speed: 5s of controller time is up to 10s of real time.
    let slow = PlannedShutdownTiming {
        slow_controller_ppm: 500_000,
        ..charged
    };
    let later = now + 5 * SECOND;
    let budget = budget - 10 * SECOND;
    assert_eq!(
        decide(&gate, slow, budget - 1, later)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, slow, budget, later),
        Err(Block::Expired(wide_host()))
    );
    // A cached confirmation expires.
    assert_eq!(
        decide(&gate, slow, SECOND, now + host_left),
        Err(Block::Expired(wide_host()))
    );
    // The age rounds up: one controller nanosecond at a rate just below
    // nominal costs two real nanoseconds.
    let rounding = PlannedShutdownTiming {
        slow_controller_ppm: 999_999,
        ..unit_timing()
    };
    assert_eq!(
        decide(&gate, rounding, host_left - 4, now + 1)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, rounding, host_left - 3, now + 1),
        Err(Block::Expired(wide_host()))
    );
    // Extreme bounds widen instead of wrapping.
    let extreme = PlannedShutdownTiming {
        fast_host_ppm: u32::MAX,
        slow_controller_ppm: 1,
        stop_tail_real_ns: u64::MAX,
    };
    assert_eq!(
        decide(&gate, extreme, u64::MAX, u64::MAX),
        Err(Block::Expired(wide_host()))
    );
    // The controller clock must be continuous since every receipt.
    assert_eq!(
        decide(&gate, unit_timing(), 1, now - 1),
        Err(Block::ClockBreak(wide_host()))
    );
    let rebooted = RenewalInstant {
        origin: Uuid::from_u128(62_004),
        elapsed_nanos: now,
    };
    assert_eq!(
        gate.decide(authority(), &applied(), Some(unit_timing()), 1, rebooted),
        Err(Block::ClockBreak(wide_host()))
    );
}

#[test]
fn planned_shutdown_charges_a_delayed_first_reply_from_its_solicitation() {
    let host_left = DURATION - 2 * SECOND;
    let delay = 500 * SECOND;
    // Each first reply carries a fresh-looking host sample but arrives 500s
    // after its solicitation. Its age runs from the solicitation, so those
    // 500s are charged even though the receipt is new.
    let delayed = solicited(0, delay);
    assert_eq!(
        decide(&delayed, unit_timing(), host_left - delay - 2, delay)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&delayed, unit_timing(), host_left - delay - 1, delay),
        Err(Block::Expired(wide_host()))
    );
    // Charging only from receipt would have cleared the full interval.
    assert!(decide(&complete(delay), unit_timing(), host_left - 2, delay).is_ok());
    // A reply to a later solicitation with a later sample refreshes the
    // anchor; one solicited later but sampled no later than the counted
    // reply from before that solicitation is stale.
    let mut refreshed = delayed.clone();
    for host in [wide_host(), narrow_host()] {
        for request in requests(host) {
            let fresher = confirmation(host, request, SENT + 2 * SECOND);
            assert_eq!(answer(&mut refreshed, fresher, delay, delay), Ok(true));
        }
    }
    // The fresher sample leaves 1s less host time, and nothing is aged.
    assert_eq!(
        decide(&refreshed, unit_timing(), host_left - SECOND - 2, delay)
            .unwrap()
            .margin_real_ns,
        1
    );
    let [first, _] = requests(wide_host())[..] else {
        unreachable!()
    };
    let mut stale = delayed;
    let cached = confirmation(wide_host(), first, SENT + SECOND);
    assert_eq!(
        answer(&mut stale, cached, delay + 1, delay + 1),
        Err(ConfirmError::Stale)
    );
    assert_eq!(
        decide(&stale, unit_timing(), 1, delay + 1),
        Err(Block::Ambiguous(wide_host()))
    );
}

#[test]
fn planned_shutdown_counts_only_replies_bound_to_their_solicitation() {
    let [first, second] = requests(wide_host())[..] else {
        unreachable!()
    };
    let host_left = DURATION - 2 * SECOND;
    let fresh = || Gate::new(authority(), &applied()).unwrap();
    let exact = confirmation(wide_host(), first, SENT + SECOND);
    let bound =
        |solicitation: ConfirmationSolicitation, sampled: u64| InstalledMaintenanceConfirmation {
            solicitation: solicitation.id,
            sampled,
            ..exact
        };

    // An ID is never nil, and every issued one is distinct.
    assert_eq!(SolicitationId::new(Uuid::nil()), None);
    let id = Uuid::from_u128(65_002);
    assert_eq!(SolicitationId::new(id).map(SolicitationId::get), Some(id));
    let mut gate = fresh();
    let a = solicit(&mut gate, wide_host(), first, 0);
    let b = solicit(&mut gate, wide_host(), first, 0);
    assert_ne!(a.id, b.id);

    // Missing: a confirmation bound to no solicitation of this collection is
    // no reply to the one echoed, which it uses up.
    assert_eq!(
        relay(&mut gate, wide_host(), a, exact, 1),
        Err(ConfirmError::OtherSolicitation)
    );
    assert_eq!(
        relay(&mut gate, wide_host(), a, bound(a, SENT + SECOND), 1),
        Err(ConfirmError::Unsolicited)
    );
    // Wrong: one bound to another outstanding solicitation is no reply to
    // the echoed one, and leaves the other outstanding.
    let c = solicit(&mut gate, wide_host(), first, 0);
    assert_eq!(
        relay(&mut gate, wide_host(), c, bound(b, SENT + SECOND), 1),
        Err(ConfirmError::OtherSolicitation)
    );
    assert_eq!(
        relay(&mut gate, wide_host(), b, bound(b, SENT + SECOND), 1),
        Ok(true)
    );
    assert_eq!(
        decide(&gate, unit_timing(), 1, 1),
        Err(Block::Missing(wide_host()))
    );

    // First delayed: the supervisor sampled the first reply right after its
    // solicitation at 0, and the host daemon held it back. Relabelled as
    // the reply to a solicitation issued at 500s, it does not count, so it
    // cannot shed the 500s it waited.
    let delay = 500 * SECOND;
    let mut gate = fresh();
    let early = solicit(&mut gate, wide_host(), first, 0);
    let cached = bound(early, SENT + SECOND);
    let late = solicit(&mut gate, wide_host(), first, delay);
    assert_eq!(
        relay(&mut gate, wide_host(), late, cached, delay),
        Err(ConfirmError::OtherSolicitation)
    );
    // Delivered as the reply it is, it counts with its age charged from 0.
    assert_eq!(
        relay(&mut gate, wide_host(), early, cached, delay),
        Ok(true)
    );
    for (host, request) in [
        (wide_host(), second),
        (narrow_host(), requests(narrow_host())[0]),
    ] {
        let confirmation = confirmation(host, request, SENT + SECOND);
        assert_eq!(answer(&mut gate, confirmation, delay, delay), Ok(true));
    }
    assert_eq!(
        decide(&gate, unit_timing(), host_left - delay - 2, delay)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, unit_timing(), host_left - delay - 1, delay),
        Err(Block::Expired(wide_host()))
    );

    // Re-used: the counted reply cannot answer its solicitation again, nor
    // a new one, and the attempts leave the counted reply as it was.
    let counted = gate.clone();
    assert_eq!(
        relay(&mut gate, wide_host(), early, cached, delay + 1),
        Err(ConfirmError::Unsolicited)
    );
    let replay = solicit(&mut gate, wide_host(), first, delay + 1);
    assert_eq!(
        relay(&mut gate, wide_host(), replay, cached, delay + 1),
        Err(ConfirmError::OtherSolicitation)
    );
    for outage in [host_left - delay - 2, host_left - delay - 1] {
        assert_eq!(
            decide(&gate, unit_timing(), outage, delay + 1),
            decide(&counted, unit_timing(), outage, delay + 1)
        );
    }

    // New solicitation: a confirmation of the same installation, sampled
    // for a new solicitation, replaces the counted one without moving the
    // installed deadline, and its age runs from the new solicitation.
    let renewed = solicit(&mut gate, wide_host(), first, delay + 1);
    let fresher = bound(renewed, SENT + 2 * SECOND);
    assert_eq!(fresher.deadline, cached.deadline);
    assert_eq!(
        relay(&mut gate, wide_host(), renewed, fresher, delay + 1),
        Ok(true)
    );
    // Its later sample leaves 1s less host time, but none of the 500s.
    assert_eq!(
        decide(&gate, unit_timing(), host_left - SECOND - 2, delay + 1)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, unit_timing(), host_left - SECOND - 1, delay + 1),
        Err(Block::Expired(wide_host()))
    );
}

#[test]
fn planned_shutdown_blocks_conflicting_replayed_or_rebooted_confirmations() {
    let [first, second] = requests(wide_host())[..] else {
        unreachable!()
    };
    let narrow = requests(narrow_host())[0];
    let mut gate = complete(0);
    let base = confirmation(wide_host(), first, SENT + SECOND);
    // A fresher sample of the same installation, solicited later, refreshes
    // it; a repeat or an older sample changes nothing.
    let fresher = InstalledMaintenanceConfirmation {
        sampled: SENT + 2 * SECOND,
        ..base
    };
    assert_eq!(answer(&mut gate, fresher, 5, 5), Ok(true));
    let early = solicit(&mut gate, wide_host(), first, 4);
    assert_eq!(reply(&mut gate, wide_host(), early, fresher, 9), Ok(false));
    assert!(decide(&gate, unit_timing(), 1, 9).is_ok());

    // Another deadline for the same request is ambiguous, and stays so even
    // when the original is delivered again. A restarted supervisor or
    // another driver or placement generation is no applied execution.
    let mut ambiguous = gate.clone();
    let mut other = InstalledMaintenanceConfirmation {
        sampled: SENT + 3 * SECOND,
        ..base
    };
    other.deadline.due -= SECOND;
    other.deadline.initiate_by -= SECOND;
    other.deadline.complete_by -= SECOND;
    assert_eq!(
        answer(&mut ambiguous, other, 10, 10),
        Err(ConfirmError::Ambiguous)
    );
    let again = InstalledMaintenanceConfirmation {
        sampled: SENT + 4 * SECOND,
        ..base
    };
    assert_eq!(
        answer(&mut ambiguous, again, 11, 11),
        Err(ConfirmError::Ambiguous)
    );
    assert_eq!(
        decide(&ambiguous, unit_timing(), 1, 11),
        Err(Block::Ambiguous(wide_host()))
    );
    let changes: [Change; 3] = [
        &|c| c.origin.supervisor = 2,
        &|c| c.execution.generation = Uuid::from_u128(64_001),
        &|c| c.execution.placement_generation = 10,
    ];
    for change in changes {
        let mut gate = gate.clone();
        let mut other = InstalledMaintenanceConfirmation {
            sampled: SENT + 3 * SECOND,
            ..base
        };
        change(&mut other);
        assert_eq!(
            answer(&mut gate, other, 10, 10),
            Err(ConfirmError::NotProtected)
        );
        assert!(decide(&gate, unit_timing(), 1, 10).is_ok());
    }

    // Two requests cannot share one execution, and one host's requests
    // cannot come from different boots.
    let fresh = || Gate::new(authority(), &applied()).unwrap();
    let shared = {
        let mut gate = fresh();
        assert_eq!(answer(&mut gate, base, 0, 0), Ok(true));
        let mut twin = confirmation(wide_host(), second, SENT + SECOND);
        twin.execution = base.execution;
        assert_eq!(answer(&mut gate, twin, 0, 0), Err(ConfirmError::Ambiguous));
        gate
    };
    let rebooted = {
        let mut gate = fresh();
        assert_eq!(answer(&mut gate, base, 0, 0), Ok(true));
        let mut other = confirmation(wide_host(), second, SENT + SECOND);
        other.origin.boot = Uuid::from_u128(64_002);
        assert_eq!(
            answer(&mut gate, other, 0, 0),
            Err(ConfirmError::NotProtected)
        );
        gate
    };
    let narrow = confirmation(narrow_host(), narrow, SENT + SECOND);
    let mut shared = shared;
    assert_eq!(answer(&mut shared, narrow, 0, 0), Ok(true));
    assert_eq!(
        decide(&shared, unit_timing(), 1, 0),
        Err(Block::Ambiguous(wide_host()))
    );
    let mut rebooted = rebooted;
    assert_eq!(answer(&mut rebooted, narrow, 0, 0), Ok(true));
    assert_eq!(
        decide(&rebooted, unit_timing(), 1, 0),
        Err(Block::Missing(wide_host()))
    );
    // A new collection re-establishes every confirmation.
    assert!(decide(&complete(0), unit_timing(), 1, 0).is_ok());
}

#[test]
fn planned_shutdown_requires_the_exact_applied_protected_set() {
    let gate = complete(0);
    let decide_with = |applied: &AppliedMaintenance| {
        gate.decide(authority(), applied, Some(unit_timing()), 1, instant(0))
    };
    assert!(decide_with(&applied()).is_ok());
    let third = NodeActor {
        node_id: Uuid::from_u128(62_103),
        incarnation: 1,
    };
    let later = protected(third, Uuid::from_u128(63_004));

    // A placement that may still be admitted blocks the collection and the
    // decision until it is admitted and covered, or released.
    let mut in_flight = applied();
    in_flight.set_in_flight_for_test(vec![third]);
    assert_eq!(
        Gate::new(authority(), &in_flight).err(),
        Some(Block::InFlightPlacement(third))
    );
    assert_eq!(
        decide_with(&in_flight),
        Err(Block::InFlightPlacement(third))
    );
    // An execution admitted later on a host the offer omits, or a second one
    // on a named host, is not covered.
    let mut uncovered = applied();
    uncovered.set_protected_for_test(all_protected().into_iter().chain([later]));
    assert_eq!(
        Gate::new(authority(), &uncovered).err(),
        Some(Block::Uncovered(third))
    );
    assert_eq!(decide_with(&uncovered), Err(Block::Uncovered(third)));
    let mut crowded = applied();
    crowded.set_protected_for_test(
        all_protected()
            .into_iter()
            .chain([protected(narrow_host(), Uuid::from_u128(63_005))]),
    );
    assert_eq!(decide_with(&crowded), Err(Block::Uncovered(narrow_host())));
    // A host named with no live protected execution, or under another
    // incarnation, is not covered either.
    let mut retired = applied();
    retired.set_protected_for_test(
        all_protected()
            .into_iter()
            .filter(|execution| execution.node != narrow_host()),
    );
    assert_eq!(
        Gate::new(authority(), &retired).err(),
        Some(Block::Uncovered(narrow_host()))
    );
    assert_eq!(decide_with(&retired), Err(Block::Uncovered(narrow_host())));
    let mut moved = applied();
    let next = NodeActor {
        incarnation: 6,
        ..narrow_host()
    };
    moved.set_protected_for_test(all_protected().into_iter().map(|mut execution| {
        if execution.node == narrow_host() {
            execution.node = next;
        }
        execution
    }));
    assert_eq!(decide_with(&moved), Err(Block::Uncovered(narrow_host())));
    // The same count with a replaced execution is a changed set: the
    // collection's confirmations name the replaced one.
    let mut replaced = applied();
    replaced.set_protected_for_test(all_protected().into_iter().map(|mut execution| {
        if execution.node == narrow_host() {
            execution.execution_generation = Uuid::from_u128(64_201);
        }
        execution
    }));
    assert_eq!(decide_with(&replaced), Err(Block::CoverageChanged));
    let mut regenerated = applied();
    regenerated.set_protected_for_test(all_protected().into_iter().map(|mut execution| {
        execution.generation += 1;
        execution
    }));
    assert_eq!(decide_with(&regenerated), Err(Block::CoverageChanged));
    // A collection that began on the replaced set cannot count the earlier
    // execution's confirmation.
    let mut current = Gate::new(authority(), &replaced).unwrap();
    let narrow = confirmation(narrow_host(), requests(narrow_host())[0], SENT + SECOND);
    assert_eq!(
        answer(&mut current, narrow, 0, 0),
        Err(ConfirmError::NotProtected)
    );
}

#[test]
fn planned_shutdown_needs_qualification_leadership_barrier_roster_and_current_evidence() {
    let gate = complete(0);
    let decide_with = |authority: LeaderCommandAuthority, applied: &AppliedMaintenance| {
        gate.decide(authority, applied, Some(unit_timing()), 1, instant(0))
    };
    assert!(decide_with(authority(), &applied()).is_ok());
    // No qualification, bounds outside their ranges or no stop tail.
    assert_eq!(
        gate.decide(authority(), &applied(), None, 1, instant(0)),
        Err(Block::NoQualifiedTiming)
    );
    for timing in [
        PlannedShutdownTiming {
            fast_host_ppm: 999_999,
            ..unit_timing()
        },
        PlannedShutdownTiming {
            slow_controller_ppm: 0,
            ..unit_timing()
        },
        PlannedShutdownTiming {
            slow_controller_ppm: 1_000_001,
            ..unit_timing()
        },
        PlannedShutdownTiming {
            stop_tail_real_ns: 0,
            ..unit_timing()
        },
    ] {
        assert_eq!(decide(&gate, timing, 1, 0), Err(Block::InvalidTiming));
    }
    assert_eq!(
        decide(&gate, unit_timing(), 0, 0),
        Err(Block::InvalidOutage)
    );

    // A new leader or a new term, even with the same roster, collects again.
    let next_term = LeaderCommandAuthority {
        term: 8,
        ..authority()
    };
    let mut advanced = applied();
    advanced.set_applied_for_test(LogPosition { term: 8, ..at(40) });
    assert_eq!(decide_with(next_term, &advanced), Err(Block::Leadership));
    assert!(Gate::new(next_term, &advanced).is_ok());
    let restarted = LeaderCommandAuthority {
        leader: PeerIdentity::from_marker(marker(), 3),
        ..authority()
    };
    assert_eq!(decide_with(restarted, &applied()), Err(Block::Leadership));
    // Until the leader applies an entry of its own term, an inherited
    // activation is not yet known to be committed.
    let inherited = LeaderCommandAuthority {
        term: 8,
        ..authority()
    };
    assert_eq!(Gate::new(inherited, &applied()).err(), Some(Block::Barrier));
    let mut lagging = applied();
    lagging.set_applied_for_test(LogPosition { term: 6, ..at(31) });
    assert_eq!(decide_with(authority(), &lagging), Err(Block::Barrier));
    // The applied roster and the activation's roster must be the leader's.
    let mut roster = applied();
    roster.set_membership_for_test(Revision {
        index: 21,
        ..authority().membership
    });
    assert_eq!(decide_with(authority(), &roster), Err(Block::Roster));
    let moved = LeaderCommandAuthority {
        membership: Revision {
            index: 21,
            ..authority().membership
        },
        ..authority()
    };
    assert_eq!(Gate::new(moved, &roster).err(), Some(Block::Roster));
    // A named host that is no longer active blocks.
    let mut retired = applied();
    retired.set_hosts_live_for_test(false);
    assert_eq!(
        decide_with(authority(), &retired),
        Err(Block::HostNotActive)
    );

    // Without an applied activation of the current offer there is nothing
    // to rely on: a successor offer overwrites the evidence.
    let original = offer(30);
    let successor = offer(40);
    let mut replaced = applied();
    replaced.set_evidence_for_test(Some(successor.clone()), Some(activation(&original, 31)));
    replaced.set_applied_for_test(at(40));
    assert_eq!(
        decide_with(authority(), &replaced),
        Err(Block::NoActivation)
    );
    assert_eq!(
        Gate::new(authority(), &replaced).err(),
        Some(Block::NoActivation)
    );
    let mut inert = applied();
    inert.set_evidence_for_test(Some(original), None);
    assert_eq!(
        Gate::new(authority(), &inert).err(),
        Some(Block::NoActivation)
    );
    // The successor's own activation replaces the collection's.
    let mut overwritten = applied();
    overwritten.set_evidence_for_test(Some(successor.clone()), Some(activation(&successor, 41)));
    overwritten.set_applied_for_test(at(41));
    assert_eq!(
        decide_with(authority(), &overwritten),
        Err(Block::Overwritten)
    );
    // Confirmations for the earlier activation cannot count for it.
    let mut again = Gate::new(authority(), &overwritten).unwrap();
    assert_eq!(
        answer(
            &mut again,
            confirmation(narrow_host(), requests(narrow_host())[0], SENT + SECOND),
            0,
            0
        ),
        Err(ConfirmError::OtherActivation)
    );
    // Another replica's applied state is not the leader's.
    let other = AppliedMaintenance::for_test(
        StoreMarker {
            node_id: Uuid::from_u128(62_005),
            ..marker()
        },
        Some(at(32)),
        Some(authority().membership),
        Some(offer(30)),
        Some(activation(&offer(30), 31)),
        true,
    );
    assert_eq!(decide_with(authority(), &other), Err(Block::Leadership));
}

/// One request per live protected execution, grouped by host in node ID
/// order and numbered in execution generation order, so that request `n` of
/// a host belongs to its `n`th execution.
fn covering(applied: &AppliedMaintenance, first_request: u128) -> MaintenanceProposal {
    let mut hosts: BTreeMap<Uuid, MaintenanceHostRequests> = BTreeMap::new();
    for (execution, request) in applied.protected_executions().zip(first_request..) {
        let entry = hosts
            .entry(execution.node.node_id)
            .or_insert(MaintenanceHostRequests {
                host: execution.node,
                challenges: Vec::new(),
            });
        entry.challenges.push(Uuid::from_u128(request));
    }
    MaintenanceProposal {
        hosts: hosts.into_values().collect(),
        duration_ns: 2 * LEASE_DURATION_NS,
    }
}

/// Solicit and confirm every request of the collection's activation from
/// the execution `covering` assigned it.
fn confirm_all(
    gate: &mut Gate,
    applied: &AppliedMaintenance,
    offer: &CommittedMaintenanceOffer,
    issued: u64,
    received: u64,
) {
    let activation = gate.activation().position;
    for requests in &offer.proposal.hosts {
        let executions = applied
            .protected_executions()
            .filter(|execution| execution.node == requests.host);
        for (request, execution) in requests.challenges.iter().zip(executions) {
            let due = SENT + offer.proposal.duration_ns - SECOND;
            let confirmation = InstalledMaintenanceConfirmation {
                execution: ConfirmedExecution {
                    installation: execution.installation_id,
                    host: execution.node.node_id,
                    workload: execution.workload_id,
                    epoch: execution.epoch,
                    incarnation: execution.node.incarnation,
                    placement_generation: execution.generation,
                    generation: execution.execution_generation,
                },
                origin: SupervisorOrigin {
                    boot: execution.boot_origin,
                    supervisor: execution.supervisor_origin,
                },
                offer: offer.position,
                activation,
                request: *request,
                challenges: challenge_digest(&requests.challenges),
                deadline: HostDeadline {
                    sent: SENT,
                    duration_ns: offer.proposal.duration_ns,
                    due,
                    initiate_by: due + SECOND,
                    complete_by: due + 2 * SECOND,
                },
                solicitation: unissued(),
                sampled: SENT + SECOND,
            };
            assert_eq!(answer(gate, confirmation, issued, received), Ok(true));
        }
    }
}

/// The placed fixture of `work`, to admit it as a protected execution.
fn placed(work: canaveral_domain::PermanentWork) -> VmExecutionFixture {
    VmExecutionFixture {
        object: work.object,
        replica: work.replica,
        workload_id: permanent_assignment(work.object, work.replica),
        permit: work.permit,
        generation: work.permit.generation,
        node: work.permit.node,
    }
}

async fn activate_covering(
    leader: &SqliteStore,
    authority: LeaderCommandAuthority,
    applied: &AppliedMaintenance,
    first_request: u128,
) -> (CommittedMaintenanceOffer, CommittedMaintenanceActivation) {
    let offer = leader
        .commit_maintenance_offer(authority, covering(applied, first_request))
        .await
        .unwrap()
        .unwrap();
    let activation = leader
        .commit_maintenance_activation(authority, &collected(&offer))
        .await
        .unwrap()
        .unwrap();
    (offer, activation)
}

#[tokio::test(start_paused = true)]
async fn planned_shutdown_reads_applied_coverage_and_recollects_under_a_new_leader() {
    let (mut group, authority, short, long, ordinary) = placed_group().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let host = short.admission.execution.node;
    // The store reads both admitted executions, and the third placement on
    // the same host, which nothing has admitted yet, as in flight.
    let before = leader.applied_maintenance().await.unwrap();
    assert_eq!(
        before.protected_executions().copied().collect::<Vec<_>>(),
        {
            let mut both = vec![short.admission.execution, long.admission.execution];
            both.sort_by_key(|execution| execution.execution_generation);
            both
        }
    );
    assert_eq!(before.in_flight_placements(), [host]);
    // A committed offer alone is inert.
    let inert = leader
        .commit_maintenance_offer(authority, covering(&before, 61_001))
        .await
        .unwrap()
        .unwrap();
    let applied = leader.applied_maintenance().await.unwrap();
    assert_eq!(applied.offer(), Some(&inert));
    assert_eq!(
        Gate::new(authority, &applied).err(),
        Some(Block::NoActivation)
    );
    let activation = leader
        .commit_maintenance_activation(authority, &collected(&inert))
        .await
        .unwrap()
        .unwrap();
    let applied = leader.applied_maintenance().await.unwrap();
    assert_eq!(applied.activation(), Some(&activation));
    assert_eq!(
        Gate::new(authority, &applied).err(),
        Some(Block::InFlightPlacement(host))
    );

    // Once admitted, the third execution is protected and the two-request
    // offer no longer covers its host.
    let third = ProtectedSequence::new(
        leader.identity().installation_id,
        &placed(ordinary),
        Uuid::from_u128(60_003),
        short.admission.roster,
    );
    assert_eq!(
        leader
            .propose(third.admit(10, Uuid::from_u128(60_013)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let admitted = leader.applied_maintenance().await.unwrap();
    assert!(admitted.in_flight_placements().is_empty());
    assert_eq!(admitted.protected_executions().count(), 3);
    assert_eq!(
        Gate::new(authority, &admitted).err(),
        Some(Block::Uncovered(host))
    );
    let (offer, activation) = activate_covering(leader, authority, &admitted, 61_011).await;
    let applied = leader.applied_maintenance().await.unwrap();
    let mut gate = Gate::new(authority, &applied).unwrap();
    confirm_all(&mut gate, &applied, &offer, 0, 0);
    let timing = Some(unit_timing());
    let outage = offer.proposal.duration_ns / 2;
    let now = instant(0);
    assert_eq!(
        gate.decide(authority, &applied, timing, outage, now)
            .unwrap()
            .activation,
        activation.position
    );

    // A later placement on another host blocks while in flight, and once
    // admitted it is an uncovered execution.
    let vm = crate::tests::placed_vm(leader, 41).await;
    assert_ne!(vm.node, host);
    let placing = leader.applied_maintenance().await.unwrap();
    assert_eq!(placing.in_flight_placements(), [vm.node]);
    assert_eq!(
        gate.decide(authority, &placing, timing, outage, now),
        Err(Block::InFlightPlacement(vm.node))
    );
    let other = ProtectedSequence::new(
        leader.identity().installation_id,
        &vm,
        Uuid::from_u128(60_005),
        short.admission.roster,
    );
    assert_eq!(
        leader
            .propose(other.admit(10, Uuid::from_u128(60_015)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let later = leader.applied_maintenance().await.unwrap();
    assert_eq!(
        gate.decide(authority, &later, timing, outage, now),
        Err(Block::Uncovered(vm.node))
    );
    assert_eq!(
        Gate::new(authority, &later).err(),
        Some(Block::Uncovered(vm.node))
    );

    // A successor offer covering both hosts overwrites the evidence until
    // its activation; then a new collection clears.
    let successor = leader
        .commit_maintenance_offer(authority, covering(&later, 61_021))
        .await
        .unwrap()
        .unwrap();
    let replaced = leader.applied_maintenance().await.unwrap();
    assert_eq!(
        gate.decide(authority, &replaced, timing, outage, now),
        Err(Block::NoActivation)
    );
    let next = leader
        .commit_maintenance_activation(authority, &collected(&successor))
        .await
        .unwrap()
        .unwrap();
    let current = leader.applied_maintenance().await.unwrap();
    assert_eq!(current.activation(), Some(&next));
    assert_eq!(
        gate.decide(authority, &current, timing, outage, now),
        Err(Block::Overwritten)
    );
    let mut gate = Gate::new(authority, &current).unwrap();
    confirm_all(&mut gate, &current, &successor, 0, 0);
    assert!(gate
        .decide(authority, &current, timing, outage, now)
        .is_ok());

    // The new leader inherits the activation but none of the confirmations
    // or solicitations.
    group.applied(1, next.position.index).await;
    group.stop(0).await;
    group.gates[1]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(0).await, 1);
    let successor_leader = group.node(1);
    let reelect = successor_leader.leader_command_authority().await.unwrap();
    assert!(reelect.term > authority.term);
    group
        .applied(
            1,
            successor_leader
                .raft
                .metrics()
                .borrow_watched()
                .last_log_index
                .unwrap(),
        )
        .await;
    let inherited = successor_leader.applied_maintenance().await.unwrap();
    assert_eq!(inherited.activation(), Some(&next));
    assert_eq!(
        inherited.protected_executions().collect::<Vec<_>>(),
        current.protected_executions().collect::<Vec<_>>()
    );
    assert_eq!(
        gate.decide(reelect, &inherited, timing, outage, now),
        Err(Block::Leadership)
    );
    let mut fresh = Gate::new(reelect, &inherited).unwrap();
    let first_host = successor.proposal.hosts[0].host;
    assert_eq!(
        fresh.decide(reelect, &inherited, timing, outage, now),
        Err(Block::Missing(first_host))
    );
    confirm_all(&mut fresh, &inherited, &successor, 0, 0);
    assert_eq!(
        fresh
            .decide(reelect, &inherited, timing, outage, now)
            .unwrap()
            .activation,
        next.position
    );
    group.close().await;
}
