//! A supervisor's maintenance confirmation, taken through the live session
//! bridge, counted by the controller's planned shutdown gate in a real
//! replicated store (D118, phase 1 item 10). The store holds the placed
//! failover-protected cluster VM and the exact protected execution the live
//! session runs, commits the offer and activation, and issues every
//! solicitation. The test relays each message, unchanged except where a case
//! forges one, and stands in for the authenticated channels, which do not
//! exist yet. It charges no timing: no qualified shutdown timing exists, so
//! the gate never clears.
use super::*;
use crate::node_enrolment::control::renewal_tests::{admit_heartbeat, placed_cluster_vm_store};
use canaveral_store::replication::{
    AuthenticatedMaintenanceAcknowledgement, AuthenticatedMaintenanceConfirmation,
    ConfirmationSolicitation, InstalledMaintenanceConfirmation, LogPosition,
    MaintenanceAcknowledgement, MaintenanceAcknowledgements, MaintenanceConfirmationError,
    MaintenanceHostRequests, MaintenanceProposal, PlannedShutdownBlock,
    PlannedShutdownConfirmations, RenewalInstant,
};

/// A test-only controller clock origin. The samples taken on it are fixture
/// values, not a qualified controller clock.
const CONTROLLER: Uuid = Uuid::from_u128(0x5e1f);

fn controller(elapsed_nanos: u64) -> RenewalInstant {
    RenewalInstant {
        origin: CONTROLLER,
        elapsed_nanos,
    }
}

fn log_id(position: LogPosition) -> LogId {
    LogId {
        term: position.term,
        index: position.index,
        leader: position.leader,
    }
}

fn authenticated(
    sender: NodeActor,
    (solicitation, confirmation): (ConfirmationSolicitation, InstalledMaintenanceConfirmation),
) -> AuthenticatedMaintenanceConfirmation {
    AuthenticatedMaintenanceConfirmation::from_authenticated(sender, solicitation, confirmation)
}

#[test]
fn the_store_gate_counts_a_live_confirmation_only_for_its_own_solicitation() {
    use MaintenanceConfirmationError as Refused;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (_directory, store, subject, work) = runtime.block_on(placed_cluster_vm_store());
    assert_eq!(store.marker().epoch, 1);

    // The live session runs the store's placed work, and the store admits
    // the exact execution the session prepared.
    let driver = MemoryDriver::new(Uuid::nil());
    let key = Key {
        installation: subject.installation_id,
        epoch: 1,
        work,
    };
    let mut trial = Lifecycle::with_key(None, Some(driver.clone()), Some(key));
    trial.live.maintenance = Gate::qualified_for_test(Some(BOUND));
    let (exact, heartbeat) = trial.prepare(None);
    runtime.block_on(admit_heartbeat(&store, subject, heartbeat));
    let start = trial.start(exact, heartbeat, 5, 1_000);
    trial.live.apply(start).unwrap();
    trial.observe_until(exact, State::Running);
    let host = exact.execution.node;
    assert_eq!(host, subject.actor());
    let ordinary = live_deadline(&mut trial, exact);

    // The store commits an offer naming the supervisor's request.
    driver.advance(Duration::from_secs(1));
    let request = trial.live.maintenance_request(exact).unwrap();
    let authority = runtime.block_on(store.leader_command_authority()).unwrap();
    let offer = runtime
        .block_on(store.commit_maintenance_offer(
            authority,
            MaintenanceProposal {
                hosts: vec![MaintenanceHostRequests {
                    host,
                    challenges: vec![request.id],
                }],
                duration_ns: DURATION,
            },
        ))
        .unwrap()
        .unwrap();

    // The host prepares that committed offer, and its acknowledgement
    // activates it.
    let entry = &offer.proposal.hosts[0];
    let verified = VerifiedMaintenanceOffer::from_verified(
        log_id(offer.position),
        entry.host.node_id,
        entry.host.incarnation,
        &entry.challenges,
        request,
        offer.proposal.duration_ns,
    )
    .unwrap();
    let prepared = trial.live.prepare_maintenance(exact, verified).unwrap();
    assert_eq!(prepared.position, log_id(offer.position));
    let mut acknowledgements = MaintenanceAcknowledgements::new(offer.clone());
    assert_eq!(
        acknowledgements.record(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
            host,
            MaintenanceAcknowledgement {
                host,
                offer: offer.position,
                challenges: vec![prepared.request.id],
            },
        )),
        Ok(true)
    );
    let activation = runtime
        .block_on(store.commit_maintenance_activation(authority, &acknowledgements))
        .unwrap()
        .unwrap();
    let activate =
        VerifiedMaintenanceActivation::from_verified(log_id(activation.position), verified);
    assert_eq!(live_deadline(&mut trial, exact), ordinary);

    // The gate reads the store's applied state: the activation and the one
    // protected execution, which is the live session's.
    let applied = runtime.block_on(store.applied_maintenance()).unwrap();
    assert_eq!(applied.activation(), Some(&activation));
    assert_eq!(
        applied.protected_executions().copied().collect::<Vec<_>>(),
        [exact.execution]
    );
    let mut gate = PlannedShutdownConfirmations::new(authority, &applied).unwrap();

    // A closed supervisor gate answers no solicitation.
    let first = gate.solicit(host, request.id, controller(10)).unwrap();
    trial.live.maintenance = Gate::default();
    assert_eq!(
        trial.live.answer_solicitation(exact, activate, first),
        Err(Failure::Closed)
    );
    trial.live.maintenance = Gate::qualified_for_test(Some(BOUND));

    // A solicitation for another host incarnation or request installs
    // nothing.
    for wrong in [
        ConfirmationSolicitation {
            host: NodeActor {
                incarnation: host.incarnation + 1,
                ..host
            },
            ..first
        },
        ConfirmationSolicitation {
            request: Uuid::new_v4(),
            ..first
        },
    ] {
        assert_eq!(
            trial.live.answer_solicitation(exact, activate, wrong),
            Err(Failure::SolicitationMismatch)
        );
    }
    assert_eq!(durable_deadline(&trial, exact), Some(ordinary));

    // The answer to the store-issued solicitation installs the deadline
    // through the confirmed watchdog arm, and the store counts it: every
    // field passes the gate's own checks.
    driver.advance(Duration::from_secs(1));
    let answered = trial
        .live
        .answer_solicitation(exact, activate, first)
        .unwrap();
    let (echoed, confirmation) = answered;
    assert_eq!(echoed, first);
    assert_eq!(confirmation.solicitation, first.id);
    assert_eq!(confirmation.offer, offer.position);
    assert_eq!(confirmation.activation, activation.position);
    assert_eq!(confirmation.request, request.id);
    assert_eq!(confirmation.deadline.due, prepared.deadline.due.0);
    assert_eq!(confirmation.deadline.sent, prepared.deadline.sent.0);
    assert_eq!(durable_deadline(&trial, exact), Some(prepared.deadline));
    wait_deadline(&mut trial, exact, prepared.deadline);
    assert_eq!(
        gate.record(authenticated(host, answered), controller(20)),
        Ok(true)
    );
    // The same reply again is unsolicited: its solicitation is used up.
    assert_eq!(
        gate.record(authenticated(host, answered), controller(21)),
        Err(Refused::Unsolicited)
    );

    // A reply relayed under another host incarnation or node is refused and
    // leaves its solicitation outstanding.
    let second = gate.solicit(host, request.id, controller(30)).unwrap();
    driver.advance(Duration::from_secs(1));
    let reply = trial
        .live
        .answer_solicitation(exact, activate, second)
        .unwrap();
    for sender in [
        NodeActor {
            incarnation: host.incarnation + 1,
            ..host
        },
        NodeActor {
            node_id: Uuid::new_v4(),
            ..host
        },
    ] {
        assert_eq!(
            gate.record(authenticated(sender, reply), controller(31)),
            Err(Refused::OtherSender)
        );
    }

    // A cached reply bound to an earlier solicitation does not answer a
    // later one, and uses that later solicitation up.
    let third = gate.solicit(host, request.id, controller(40)).unwrap();
    assert_eq!(
        gate.record(authenticated(host, (third, reply.1)), controller(41)),
        Err(Refused::OtherSolicitation)
    );
    assert_eq!(
        gate.record(authenticated(host, (third, reply.1)), controller(42)),
        Err(Refused::Unsolicited)
    );

    // A reply to a solicitation this collection never issued is unbound
    // here, though the collection that issued it counts it.
    let mut other = PlannedShutdownConfirmations::new(authority, &applied).unwrap();
    let foreign = other.solicit(host, request.id, controller(50)).unwrap();
    driver.advance(Duration::from_secs(1));
    let unbound = trial
        .live
        .answer_solicitation(exact, activate, foreign)
        .unwrap();
    assert_eq!(
        gate.record(authenticated(host, unbound), controller(51)),
        Err(Refused::Unsolicited)
    );
    assert_eq!(
        other.record(authenticated(host, unbound), controller(51)),
        Ok(true)
    );

    // Another execution's confirmation, standing in for a second execution
    // on this host, is not the applied protected execution.
    let mut stranger = reply.1;
    stranger.execution.generation = Uuid::new_v4();
    assert_eq!(
        gate.record(authenticated(host, (second, stranger)), controller(52)),
        Err(Refused::NotProtected)
    );
    // The bridge refuses a solicitation it cannot match to the installation
    // it confirmed, although the verified activation was confirmed again.
    let moved = ConfirmationSolicitation {
        activation: LogPosition {
            index: activation.position.index + 1,
            ..activation.position
        },
        ..gate.solicit(host, request.id, controller(53)).unwrap()
    };
    driver.advance(Duration::from_secs(1));
    assert_eq!(
        trial.live.answer_solicitation(exact, activate, moved),
        Err(Failure::SolicitationMismatch)
    );

    // The genuine sender's reply to the second solicitation still counts.
    assert_eq!(
        gate.record(authenticated(host, reply), controller(60)),
        Ok(true)
    );

    // A solicitation issued after that reply arrived, answered without a
    // later host sample, is stale and blocks the request in this collection.
    // The driver clock has not moved since the last answer.
    let fourth = gate.solicit(host, request.id, controller(70)).unwrap();
    let counted = trial
        .live
        .answer_solicitation(exact, activate, fourth)
        .unwrap();
    assert!(counted.1.sampled > reply.1.sampled);
    assert_eq!(
        gate.record(authenticated(host, counted), controller(75)),
        Ok(true)
    );
    let fifth = gate.solicit(host, request.id, controller(80)).unwrap();
    let stale = trial
        .live
        .answer_solicitation(exact, activate, fifth)
        .unwrap();
    assert_eq!(stale.1.sampled, counted.1.sampled);
    assert_eq!(
        gate.record(authenticated(host, stale), controller(85)),
        Err(Refused::Stale)
    );
    driver.advance(Duration::from_secs(1));
    let sixth = gate.solicit(host, request.id, controller(90)).unwrap();
    let fresh = trial
        .live
        .answer_solicitation(exact, activate, sixth)
        .unwrap();
    assert!(fresh.1.sampled > stale.1.sampled);
    assert_eq!(
        gate.record(authenticated(host, fresh), controller(95)),
        Err(Refused::Ambiguous)
    );

    // No qualified shutdown timing exists, so the gate never clears.
    assert_eq!(
        other.decide(authority, &applied, None, SECOND, controller(100)),
        Err(PlannedShutdownBlock::NoQualifiedTiming)
    );
    assert_eq!(durable_deadline(&trial, exact), Some(prepared.deadline));
    assert_eq!(live_deadline(&mut trial, exact), prepared.deadline);

    drop(trial);
    runtime.block_on(async {
        std::sync::Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    });
}
