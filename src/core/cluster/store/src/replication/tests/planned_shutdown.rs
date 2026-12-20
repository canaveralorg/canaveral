use super::{
    maintenance::{collected, fixture},
    *,
};
use crate::replication::planned_shutdown::challenge_digest;
use canaveral_domain::{NodeActor, LEASE_DURATION_NS};
use MaintenanceConfirmationError as ConfirmError;
use PlannedShutdownBlock as Block;

type Change<'a> = &'a dyn Fn(&mut InstalledMaintenanceConfirmation);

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

fn applied() -> AppliedMaintenance {
    let offer = offer(30);
    let activation = activation(&offer, 31);
    AppliedMaintenance::for_test(
        marker(),
        Some(at(32)),
        Some(authority().membership),
        Some(offer),
        Some(activation),
        true,
    )
}

/// The confirmation the supervisor of `request` returns at `sampled`.
fn confirmation(host: NodeActor, request: Uuid, sampled: u64) -> InstalledMaintenanceConfirmation {
    let due = SENT + DURATION - SECOND;
    InstalledMaintenanceConfirmation {
        execution: ConfirmedExecution {
            installation: INSTALLATION,
            host: host.node_id,
            workload: Uuid::from_u128(request.as_u128() + 1_000),
            epoch: 4,
            incarnation: host.incarnation,
            placement_generation: 9,
            generation: Uuid::from_u128(request.as_u128() + 2_000),
        },
        origin: SupervisorOrigin {
            boot: Uuid::from_u128(host.node_id.as_u128() + 3_000),
            supervisor: 1,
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
        sampled,
    }
}

fn from_host(
    confirmation: InstalledMaintenanceConfirmation,
) -> AuthenticatedMaintenanceConfirmation {
    AuthenticatedMaintenanceConfirmation::from_authenticated(
        NodeActor {
            node_id: confirmation.execution.host,
            incarnation: confirmation.execution.incarnation,
        },
        confirmation,
    )
}

fn instant(elapsed_nanos: u64) -> RenewalInstant {
    RenewalInstant {
        origin: CLOCK,
        elapsed_nanos,
    }
}

fn unit_timing() -> PlannedShutdownTiming {
    PlannedShutdownTiming {
        fast_host_ppm: 1_000_000,
        slow_controller_ppm: 1_000_000,
        delivery_real_ns: 0,
        stop_tail_real_ns: 0,
    }
}

/// Every named request confirmed at host sample `SENT + SECOND`, received at
/// controller sample `received`.
fn complete(received: u64) -> PlannedShutdownConfirmations {
    let mut gate = PlannedShutdownConfirmations::new(authority(), &applied()).unwrap();
    for host in [wide_host(), narrow_host()] {
        for request in requests(host) {
            assert_eq!(
                gate.record(
                    from_host(confirmation(host, request, SENT + SECOND)),
                    instant(received)
                ),
                Ok(true)
            );
        }
    }
    gate
}

fn decide(
    gate: &PlannedShutdownConfirmations,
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
    let mut gate = PlannedShutdownConfirmations::new(authority(), &applied()).unwrap();
    let [first, second] = requests(wide_host())[..] else {
        unreachable!()
    };
    let exact = confirmation(wide_host(), first, SENT + SECOND);
    let refused = |gate: &PlannedShutdownConfirmations,
                   sender: NodeActor,
                   change: &dyn Fn(&mut InstalledMaintenanceConfirmation)| {
        let mut gate = gate.clone();
        let mut confirmation = exact;
        change(&mut confirmation);
        let outcome = gate.record(
            AuthenticatedMaintenanceConfirmation::from_authenticated(sender, confirmation),
            instant(0),
        );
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
    assert_eq!(gate.record(from_host(exact), instant(0)), Ok(true));
    assert_eq!(
        decide(&gate, unit_timing(), 1, 0),
        Err(Block::Missing(wide_host()))
    );
    let wide = confirmation(wide_host(), second, SENT + SECOND);
    assert_eq!(gate.record(from_host(wide), instant(0)), Ok(true));
    assert_eq!(
        decide(&gate, unit_timing(), 1, 0),
        Err(Block::Missing(narrow_host()))
    );
    let narrow = confirmation(narrow_host(), requests(narrow_host())[0], SENT + SECOND);
    assert_eq!(gate.record(from_host(narrow), instant(0)), Ok(true));
    let clearance = decide(&gate, unit_timing(), 1, 0).unwrap();
    assert_eq!(clearance.activation, at(31));
    assert_eq!(clearance.outage_real_ns, 1);
}

#[test]
fn planned_shutdown_charges_rates_age_delivery_stop_tail_and_outage() {
    // Each deadline leaves DURATION - 2s on the host clock at its sample.
    let host_left = DURATION - 2 * SECOND;
    let gate = complete(10 * SECOND);
    let now = 10 * SECOND;
    // At unit rates with nothing else charged, the outage must end strictly
    // before the due time.
    assert_eq!(
        decide(&gate, unit_timing(), host_left - 1, now)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, unit_timing(), host_left, now),
        Err(Block::Expired(wide_host()))
    );
    // A host clock up to 25% fast reaches its due time in 80% of the time.
    let fast = PlannedShutdownTiming {
        fast_host_ppm: 1_250_000,
        ..unit_timing()
    };
    let budget = host_left / 5 * 4;
    assert_eq!(
        decide(&gate, fast, budget - 1, now).unwrap().margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, fast, budget, now),
        Err(Block::Expired(wide_host()))
    );
    // Delivery delay and the stop tail come out of the same budget.
    let charged = PlannedShutdownTiming {
        delivery_real_ns: 3 * SECOND,
        stop_tail_real_ns: 4 * SECOND,
        ..fast
    };
    let budget = budget - 7 * SECOND;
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
    // Age since receipt counts on a controller clock that may run at half
    // speed: 5s of controller time is up to 10s of real time.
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
    // The receipt age rounds up: one controller nanosecond at a rate just
    // below nominal costs two real nanoseconds.
    let rounding = PlannedShutdownTiming {
        slow_controller_ppm: 999_999,
        ..unit_timing()
    };
    assert_eq!(
        decide(&gate, rounding, host_left - 3, now + 1)
            .unwrap()
            .margin_real_ns,
        1
    );
    assert_eq!(
        decide(&gate, rounding, host_left - 2, now + 1),
        Err(Block::Expired(wide_host()))
    );
    // Extreme bounds widen instead of wrapping.
    let extreme = PlannedShutdownTiming {
        fast_host_ppm: u32::MAX,
        slow_controller_ppm: 1,
        delivery_real_ns: u64::MAX,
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
fn planned_shutdown_blocks_conflicting_replayed_or_rebooted_confirmations() {
    let [first, second] = requests(wide_host())[..] else {
        unreachable!()
    };
    let narrow = requests(narrow_host())[0];
    let mut gate = complete(0);
    let base = confirmation(wide_host(), first, SENT + SECOND);
    // A fresher sample of the same installation refreshes it; a repeat or an
    // older sample delivered late changes nothing.
    let fresher = InstalledMaintenanceConfirmation {
        sampled: SENT + 2 * SECOND,
        ..base
    };
    assert_eq!(gate.record(from_host(fresher), instant(5)), Ok(true));
    assert_eq!(gate.record(from_host(fresher), instant(9)), Ok(false));
    assert_eq!(gate.record(from_host(base), instant(9)), Ok(false));
    assert!(decide(&gate, unit_timing(), 1, 9).is_ok());

    // A restarted supervisor, another driver generation, another placement
    // generation or another deadline for the same request is ambiguous, and
    // stays so even when the original is delivered again.
    let changes: [Change; 4] = [
        &|c| c.origin.supervisor = 2,
        &|c| c.execution.generation = Uuid::from_u128(64_001),
        &|c| c.execution.placement_generation = 10,
        &|c| {
            c.deadline.due -= SECOND;
            c.deadline.initiate_by -= SECOND;
            c.deadline.complete_by -= SECOND;
        },
    ];
    for change in changes {
        let mut gate = gate.clone();
        let mut other = InstalledMaintenanceConfirmation {
            sampled: SENT + 3 * SECOND,
            ..base
        };
        change(&mut other);
        assert_eq!(
            gate.record(from_host(other), instant(10)),
            Err(ConfirmError::Ambiguous)
        );
        assert_eq!(
            gate.record(
                from_host(InstalledMaintenanceConfirmation {
                    sampled: SENT + 4 * SECOND,
                    ..base
                }),
                instant(11)
            ),
            Err(ConfirmError::Ambiguous)
        );
        assert_eq!(
            decide(&gate, unit_timing(), 1, 11),
            Err(Block::Ambiguous(wide_host()))
        );
    }

    // Two requests cannot share one execution, and one host's requests
    // cannot come from different boots.
    let shared = {
        let mut gate = PlannedShutdownConfirmations::new(authority(), &applied()).unwrap();
        assert_eq!(gate.record(from_host(base), instant(0)), Ok(true));
        let mut twin = confirmation(wide_host(), second, SENT + SECOND);
        twin.execution.generation = base.execution.generation;
        assert_eq!(
            gate.record(from_host(twin), instant(0)),
            Err(ConfirmError::Ambiguous)
        );
        gate
    };
    let rebooted = {
        let mut gate = PlannedShutdownConfirmations::new(authority(), &applied()).unwrap();
        assert_eq!(gate.record(from_host(base), instant(0)), Ok(true));
        let mut other = confirmation(wide_host(), second, SENT + SECOND);
        other.origin.boot = Uuid::from_u128(64_002);
        assert_eq!(
            gate.record(from_host(other), instant(0)),
            Err(ConfirmError::Ambiguous)
        );
        gate
    };
    for mut gate in [shared, rebooted] {
        assert_eq!(
            gate.record(
                from_host(confirmation(narrow_host(), narrow, SENT + SECOND)),
                instant(0)
            ),
            Ok(true)
        );
        assert_eq!(
            decide(&gate, unit_timing(), 1, 0),
            Err(Block::Ambiguous(wide_host()))
        );
    }
    // A new collection re-establishes every confirmation.
    assert!(decide(&complete(0), unit_timing(), 1, 0).is_ok());
}

#[test]
fn planned_shutdown_needs_qualification_leadership_barrier_roster_and_current_evidence() {
    let gate = complete(0);
    let decide_with = |authority: LeaderCommandAuthority, applied: &AppliedMaintenance| {
        gate.decide(authority, applied, Some(unit_timing()), 1, instant(0))
    };
    assert!(decide_with(authority(), &applied()).is_ok());
    // No qualification, or bounds outside their ranges.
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
    assert!(PlannedShutdownConfirmations::new(next_term, &advanced).is_ok());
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
    assert_eq!(
        PlannedShutdownConfirmations::new(inherited, &applied()).err(),
        Some(Block::Barrier)
    );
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
    assert_eq!(
        PlannedShutdownConfirmations::new(moved, &roster).err(),
        Some(Block::Roster)
    );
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
        PlannedShutdownConfirmations::new(authority(), &replaced).err(),
        Some(Block::NoActivation)
    );
    let mut inert = applied();
    inert.set_evidence_for_test(Some(original), None);
    assert_eq!(
        PlannedShutdownConfirmations::new(authority(), &inert).err(),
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
    let mut again = PlannedShutdownConfirmations::new(authority(), &overwritten).unwrap();
    assert_eq!(
        again.record(
            from_host(confirmation(
                narrow_host(),
                requests(narrow_host())[0],
                SENT + SECOND
            )),
            instant(0)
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

/// Confirm every request the store's applied activation names.
fn confirm_all(
    gate: &mut PlannedShutdownConfirmations,
    marker: StoreMarker,
    offer: &CommittedMaintenanceOffer,
    received: RenewalInstant,
) {
    let activation = gate.activation().position;
    for requests in &offer.proposal.hosts {
        let host = requests.host;
        for (number, request) in requests.challenges.iter().enumerate() {
            let mut confirmation = confirmation(host, *request, SENT + SECOND);
            confirmation.execution.installation = marker.installation_id;
            confirmation.execution.epoch = marker.epoch;
            confirmation.execution.generation =
                Uuid::from_u128(host.node_id.as_u128() ^ (number as u128 + 1));
            confirmation.offer = offer.position;
            confirmation.activation = activation;
            confirmation.challenges = challenge_digest(&requests.challenges);
            confirmation.deadline.duration_ns = offer.proposal.duration_ns;
            confirmation.deadline.due = SENT + offer.proposal.duration_ns - SECOND;
            confirmation.deadline.initiate_by = confirmation.deadline.due + SECOND;
            confirmation.deadline.complete_by = confirmation.deadline.due + 2 * SECOND;
            assert_eq!(gate.record(from_host(confirmation), received), Ok(true));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn planned_shutdown_reads_the_applied_activation_and_recollects_under_a_new_leader() {
    let (mut group, authority, proposal, _) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let offer = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    // A committed offer alone is inert.
    let inert = leader.applied_maintenance().await.unwrap();
    assert_eq!(inert.offer(), Some(&offer));
    assert_eq!(
        PlannedShutdownConfirmations::new(authority, &inert).err(),
        Some(Block::NoActivation)
    );
    let activation = leader
        .commit_maintenance_activation(authority, &collected(&offer))
        .await
        .unwrap()
        .unwrap();
    let applied = leader.applied_maintenance().await.unwrap();
    assert_eq!(applied.activation(), Some(&activation));
    assert_eq!(leader.leader_command_authority().await.unwrap(), authority);
    let mut gate = PlannedShutdownConfirmations::new(authority, &applied).unwrap();
    let store_marker = leader.marker();
    let received = instant(0);
    confirm_all(&mut gate, store_marker, &offer, received);
    let timing = Some(unit_timing());
    let outage = proposal.duration_ns / 2;
    let clearance = gate
        .decide(authority, &applied, timing, outage, received)
        .unwrap();
    assert_eq!(clearance.activation, activation.position);

    // A successor offer overwrites the evidence; its activation replaces it.
    let successor = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    let replaced = leader.applied_maintenance().await.unwrap();
    assert_eq!(
        gate.decide(authority, &replaced, timing, outage, received),
        Err(Block::NoActivation)
    );
    let later = leader
        .commit_maintenance_activation(authority, &collected(&successor))
        .await
        .unwrap()
        .unwrap();
    let current = leader.applied_maintenance().await.unwrap();
    assert_eq!(current.activation(), Some(&later));
    assert_eq!(
        gate.decide(authority, &current, timing, outage, received),
        Err(Block::Overwritten)
    );
    let mut gate = PlannedShutdownConfirmations::new(authority, &current).unwrap();
    confirm_all(&mut gate, store_marker, &successor, received);
    assert!(gate
        .decide(authority, &current, timing, outage, received)
        .is_ok());

    // The new leader inherits the activation but none of the confirmations.
    group.applied(1, later.position.index).await;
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
    assert_eq!(inherited.activation(), Some(&later));
    assert_eq!(
        gate.decide(reelect, &inherited, timing, outage, received),
        Err(Block::Leadership)
    );
    let mut fresh = PlannedShutdownConfirmations::new(reelect, &inherited).unwrap();
    let first_host = successor.proposal.hosts[0].host;
    assert_eq!(
        fresh.decide(reelect, &inherited, timing, outage, received),
        Err(Block::Missing(first_host))
    );
    confirm_all(&mut fresh, successor_leader.marker(), &successor, received);
    assert_eq!(
        fresh
            .decide(reelect, &inherited, timing, outage, received)
            .unwrap()
            .activation,
        later.position
    );
    // The maintenance duration in the fixture is twice the lease.
    assert_eq!(successor.proposal.duration_ns, 2 * LEASE_DURATION_NS);
    group.close().await;
}
