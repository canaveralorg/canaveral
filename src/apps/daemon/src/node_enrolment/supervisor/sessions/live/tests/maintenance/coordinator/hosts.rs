//! D118 across two hosts (phase 1 item 10). One maintenance offer names two
//! distinct enrolled host identities, each with its own credential in the
//! store and its own live session behind its own session worker, private
//! socket, proxy, supervisor record and memory driver watchdog. A real
//! replicated store holds both hosts' protected placements and admissions,
//! commits the offer and the activation and issues every solicitation. Each
//! host daemon's coordinator derives its pin from the same applied snapshot
//! and runs `Round::collect`, `Round::prepare` and `Round::answer` over its
//! own socket.
//!
//! What stands in: the test relays every acknowledgement, solicitation and
//! reply between the hosts and the store, for the authenticated
//! host-controller channel that does not exist yet, and names each sender as
//! the authenticated identity. The maintenance bound is the test-only one.
//! Each live session's ordinary grant comes from its own fixture roster and
//! signer, not the store's. Host samples come from the fixture clocks,
//! controller samples from a test origin, and the shutdown timing from
//! [`UNIT`], which no host or controller is qualified for.
use super::*;
use crate::node_enrolment::control::renewal_tests::placed_cluster_vm_hosts;
use canaveral_store::replication::{
    AuthenticatedMaintenanceConfirmation, InstalledMaintenanceConfirmation,
    MaintenanceAcknowledgementError, MaintenanceConfirmationError, PlannedShutdownBlock,
    PlannedShutdownTiming, RenewalInstant,
};

/// A test-only controller clock origin.
const CONTROLLER: Uuid = Uuid::from_u128(0x5e1f_0002);

/// Unit rates and a 1 ns stop tail: a synthetic timing that lets the gate
/// reach its count of confirmations. It is not a qualified value, and no
/// shipping build supplies any timing.
const UNIT: PlannedShutdownTiming = PlannedShutdownTiming {
    fast_host_ppm: 1_000_000,
    slow_controller_ppm: 1_000_000,
    stop_tail_real_ns: 1,
};

fn controller(elapsed_nanos: u64) -> RenewalInstant {
    RenewalInstant {
        origin: CONTROLLER,
        elapsed_nanos,
    }
}

fn relayed(
    sender: NodeActor,
    (solicitation, confirmation): (ConfirmationSolicitation, InstalledMaintenanceConfirmation),
) -> AuthenticatedMaintenanceConfirmation {
    AuthenticatedMaintenanceConfirmation::from_authenticated(sender, solicitation, confirmation)
}

#[test]
fn two_hosts_activate_only_after_both_acknowledge_and_clear_only_when_both_confirm() {
    use coordinator::Failure::{Call, Inventory, Offer};
    use MaintenanceAcknowledgementError as Unacknowledged;
    use MaintenanceConfirmationError as Refused;
    use PlannedShutdownBlock as Block;
    let runtime = runtime();
    let (_directory, store, placed) = runtime.block_on(placed_cluster_vm_hosts(2));
    let [(first, first_work), (second, second_work)] = <[_; 2]>::try_from(placed).unwrap();
    assert_ne!(first.node_id, second.node_id);
    assert_eq!(first.installation_id, second.installation_id);
    let installation = first.installation_id;
    let (first_actor, second_actor) = (first.actor(), second.actor());

    // Each host runs its own placed work under its own supervisor, and the
    // store admits the exact execution each session prepared.
    let gate = || Gate::qualified_for_test(Some(BOUND));
    let key = |work| Key {
        installation,
        epoch: 1,
        work,
    };
    let a_host = host(&runtime, gate(), [key(first_work)]);
    let b_host = host(&runtime, gate(), [key(second_work)]);
    let ([a], [b]) = (a_host.exacts, b_host.exacts);
    assert_eq!(a.execution.node, first_actor);
    assert_eq!(b.execution.node, second_actor);
    runtime.block_on(admit_heartbeat(&store, first, a_host.heartbeats[0]));
    runtime.block_on(admit_heartbeat(&store, second, b_host.heartbeats[0]));
    let applied = || runtime.block_on(store.applied_maintenance()).unwrap();
    let admitted = applied();
    let mut protected = admitted.protected_executions().copied().collect::<Vec<_>>();
    protected.sort_by_key(|execution| execution.node.node_id);
    assert_eq!(protected, [a.execution, b.execution]);
    assert!(admitted.in_flight_placements().is_empty());
    assert!(admitted.offer().is_none());

    // Each host daemon pins exactly its own committed execution from the
    // same snapshot. A host cannot pin the other host's execution: its own
    // live session names another host.
    let derive = |host: &Host<1>, actor| {
        runtime.block_on(Pinned::derive(
            &host.client,
            actor,
            installation,
            1,
            &admitted,
        ))
    };
    assert_eq!(
        derive(&a_host, second_actor),
        Err(Inventory(Mismatch::OtherHost(a.key.slot())))
    );
    let a_pin = derive(&a_host, first_actor).unwrap();
    let b_pin = derive(&b_host, second_actor).unwrap();
    assert_eq!(a_pin, Pinned::new(first_actor, [a]).unwrap());
    assert_eq!(b_pin, Pinned::new(second_actor, [b]).unwrap());

    // Each host collects its own request, and one committed offer names both
    // host entries.
    a_host.driver.advance(Duration::from_secs(1));
    b_host.driver.advance(Duration::from_secs(1));
    let mut a_round = runtime
        .block_on(Round::collect(&a_host.client, a_pin))
        .unwrap();
    let mut b_round = runtime
        .block_on(Round::collect(&b_host.client, b_pin))
        .unwrap();
    let a_request = a_round.request(a.key.slot()).unwrap().id;
    let b_request = b_round.request(b.key.slot()).unwrap().id;
    assert_ne!(a_request, b_request);
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();
    let offer = runtime
        .block_on(store.commit_maintenance_offer(
            authority,
            MaintenanceProposal {
                hosts: vec![b_round.requests(), a_round.requests()],
                duration_ns: DURATION,
            },
        ))
        .unwrap()
        .unwrap();
    assert_eq!(
        offer.proposal.hosts,
        [a_round.requests(), b_round.requests()]
    );
    let collected = (a_host.journals(), b_host.journals());
    assert!(collected.0[0].is_some() && collected.1[0].is_some());

    // Host A prepares and acknowledges. Host B's supervisor durably prepares
    // the same offer, but the bridge loses its reply, so B's round returns
    // no acknowledgement.
    let prepare = |round: &mut Round, host: &Host<1>, offer| {
        runtime.block_on(round.prepare(&host.client, offer, Some(BOUND)))
    };
    let a_ack = prepare(&mut a_round, &a_host, &offer).unwrap();
    assert_eq!(
        a_ack,
        MaintenanceAcknowledgement {
            host: first_actor,
            offer: offer.position,
            challenges: vec![a_request],
        }
    );
    b_host.faults.add(preparing(b), 0, Action::Lose);
    assert_eq!(
        prepare(&mut b_round, &b_host, &offer),
        Err(Call(b.key.slot(), CallError::Uncertain))
    );
    let prepared = (a_host.journals(), b_host.journals());
    assert_ne!(prepared.0, collected.0);
    assert_ne!(prepared.1, collected.1);

    // The controller counts host A once. Neither A's acknowledgement relayed
    // as host B's nor one in B's name with A's challenges stands in for B.
    let mut acknowledgements = MaintenanceAcknowledgements::new(offer.clone());
    let from = |sender, acknowledgement: &MaintenanceAcknowledgement| {
        AuthenticatedMaintenanceAcknowledgement::from_authenticated(sender, acknowledgement.clone())
    };
    assert_eq!(acknowledgements.record(from(first_actor, &a_ack)), Ok(true));
    assert_eq!(
        acknowledgements.record(from(first_actor, &a_ack)),
        Ok(false)
    );
    assert_eq!(
        acknowledgements.record(from(second_actor, &a_ack)),
        Err(Unacknowledged::OtherSender)
    );
    let in_b_name = MaintenanceAcknowledgement {
        host: second_actor,
        ..a_ack.clone()
    };
    assert_eq!(
        acknowledgements.record(from(second_actor, &in_b_name)),
        Err(Unacknowledged::Challenges)
    );

    // Before the last acknowledgement nothing activates, no gate collection
    // can begin, and both hosts keep their ordinary durable deadline and
    // armed watchdog.
    let assert_unactivated = |acknowledgements: &MaintenanceAcknowledgements| {
        assert_eq!(acknowledgements.missing(), [second_actor]);
        assert!(!acknowledgements.complete());
        assert_eq!(
            runtime
                .block_on(store.commit_maintenance_activation(authority, acknowledgements))
                .unwrap(),
            None
        );
        let unactivated = applied();
        assert_eq!(unactivated.offer(), Some(&offer));
        assert!(unactivated.activation().is_none());
        assert!(runtime
            .block_on(store.applied_maintenance_activations())
            .unwrap()
            .is_empty());
        assert_eq!(
            PlannedShutdownConfirmations::new(authority, &unactivated).err(),
            Some(Block::NoActivation)
        );
        a_host.assert_ordinary(&runtime);
        b_host.assert_ordinary(&runtime);
    };
    assert_unactivated(&acknowledgements);

    // A deliberate retry with the same committed offer re-confirms B's
    // durable preparation unchanged and returns B's acknowledgement. The
    // relay then loses that final acknowledgement: still nothing activates.
    let b_ack = prepare(&mut b_round, &b_host, &offer).unwrap();
    assert_eq!(
        b_ack,
        MaintenanceAcknowledgement {
            host: second_actor,
            offer: offer.position,
            challenges: vec![b_request],
        }
    );
    assert_eq!(b_host.journals(), prepared.1);
    assert_unactivated(&acknowledgements);

    // The controller restarts and its in-memory collection is gone. It
    // collects again for the applied offer. Each round repeats its
    // acknowledgement without sending anything: the loss each host's proxy
    // holds for a preparation stays unused.
    drop(acknowledgements);
    let reread = runtime
        .block_on(store.applied_maintenance_offer())
        .unwrap()
        .unwrap();
    assert_eq!(reread, offer);
    let mut acknowledgements = MaintenanceAcknowledgements::new(reread.clone());
    assert_eq!(acknowledgements.record(from(first_actor, &a_ack)), Ok(true));
    assert_unactivated(&acknowledgements);
    a_host.faults.add(preparing(a), 0, Action::Lose);
    b_host.faults.add(preparing(b), 0, Action::Lose);
    assert_eq!(prepare(&mut a_round, &a_host, &reread), Ok(a_ack.clone()));
    assert_eq!(prepare(&mut b_round, &b_host, &reread), Ok(b_ack.clone()));
    assert_eq!((a_host.faults.pending(), b_host.faults.pending()), (1, 1));
    a_host.faults.clear();
    b_host.faults.clear();
    assert_eq!((a_host.journals(), b_host.journals()), prepared);

    // Both acknowledgements complete the collection and the store activates
    // the offer. The activation alone moves neither host's deadline.
    assert_eq!(
        acknowledgements.record(from(second_actor, &b_ack)),
        Ok(true)
    );
    assert_eq!(
        acknowledgements.record(from(first_actor, &a_ack)),
        Ok(false)
    );
    assert!(acknowledgements.complete());
    let activation = runtime
        .block_on(store.commit_maintenance_activation(authority, &acknowledgements))
        .unwrap()
        .unwrap();
    assert_eq!(activation.offer, offer.position);
    assert_eq!(activation.acknowledgements, [a_ack, b_ack]);
    a_host.assert_ordinary(&runtime);
    b_host.assert_ordinary(&runtime);

    // The gate collects for the applied activation over both hosts'
    // protected executions and counts no host yet.
    let activated = applied();
    assert_eq!(activated.activation(), Some(&activation));
    let mut confirmations = PlannedShutdownConfirmations::new(authority, &activated).unwrap();
    let decide = |confirmations: &PlannedShutdownConfirmations, timing, now| {
        confirmations.decide(authority, &activated, timing, SECOND, controller(now))
    };
    assert_eq!(
        decide(&confirmations, Some(UNIT), 1),
        Err(Block::Missing(first_actor))
    );

    // A request is solicited only from the host whose entry names it, and a
    // round answers only a solicitation for its own host.
    assert_eq!(
        confirmations.solicit(second_actor, a_request, controller(2)),
        Err(Refused::Challenge)
    );
    let answer = |round: &Round, host: &Host<1>, solicitation| {
        runtime.block_on(round.answer(&host.client, &offer, &activation, solicitation))
    };
    let to_a = confirmations
        .solicit(first_actor, a_request, controller(10))
        .unwrap();
    assert_eq!(
        answer(&b_round, &b_host, to_a),
        Err(Offer(OfferMismatch::Solicitation))
    );
    b_host.assert_ordinary(&runtime);

    // Host A installs for its own execution. Relayed under host B's identity
    // its reply is refused and its solicitation stays outstanding. From A it
    // counts, but one host is partial coverage: no clearance, and host B
    // keeps its ordinary deadline and arm.
    a_host.driver.advance(Duration::from_secs(1));
    let from_a = answer(&a_round, &a_host, to_a).unwrap();
    assert_eq!(from_a.0, to_a);
    assert_eq!(
        confirmations.record(relayed(second_actor, from_a), controller(11)),
        Err(Refused::OtherSender)
    );
    assert_eq!(
        confirmations.record(relayed(first_actor, from_a), controller(12)),
        Ok(true)
    );
    assert_eq!(
        decide(&confirmations, Some(UNIT), 13),
        Err(Block::Missing(second_actor))
    );
    b_host.assert_ordinary(&runtime);

    // Host B installs for its own execution, and A's round does not answer
    // B's solicitation.
    let to_b = confirmations
        .solicit(second_actor, b_request, controller(20))
        .unwrap();
    assert_eq!(
        answer(&a_round, &a_host, to_b),
        Err(Offer(OfferMismatch::Solicitation))
    );
    b_host.driver.advance(Duration::from_secs(1));
    let from_b = answer(&b_round, &b_host, to_b).unwrap();
    assert_eq!(from_b.0, to_b);
    assert_eq!(
        confirmations.record(relayed(second_actor, from_b), controller(21)),
        Ok(true)
    );

    // Exactly full coverage: one confirmation for each applied protected
    // execution. Without a qualified timing, as in every build, the gate
    // still refuses. Only the synthetic timing reaches the count, which
    // clears for this activation.
    assert_eq!(
        decide(&confirmations, None, 30),
        Err(Block::NoQualifiedTiming)
    );
    let clearance = decide(&confirmations, Some(UNIT), 30).unwrap();
    assert_eq!(clearance.activation, activation.position);
    assert_eq!(clearance.outage_real_ns, SECOND);
    assert!(clearance.margin_real_ns > 0);

    // Each host's durable record and live arm hold the deadline it confirmed
    // for its own execution, later than its ordinary deadline.
    for (host, exact, request, (_, confirmation)) in [
        (&a_host, a, a_request, from_a),
        (&b_host, b, b_request, from_b),
    ] {
        assert_eq!(confirmation.request, request);
        assert_eq!(confirmation.offer, offer.position);
        assert_eq!(confirmation.activation, activation.position);
        assert_eq!(confirmation.execution.host, exact.execution.node.node_id);
        assert_eq!(
            confirmation.execution.generation,
            exact.execution.execution_generation
        );
        let durable = host.durable()[0].unwrap();
        assert_eq!(
            (durable.sent.0, durable.due.0),
            (confirmation.deadline.sent, confirmation.deadline.due)
        );
        assert!(durable.due > host.ordinary[0].due);
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while host.deadline(&runtime, exact) != durable {
            assert!(
                std::time::Instant::now() < until,
                "the live arm never showed {durable:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    drop((a_host, b_host));
    shutdown(&runtime, store);
}
