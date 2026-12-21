//! The maintenance bridge on a composed live session (D118): the real run
//! loop, supervisor binding, durable record and memory driver watchdog.
use super::super::maintenance::{Failure, Gate};
use super::*;
use canaveral_supervisor::{
    renewal::{LogId, RenewalGrant},
    MaintenanceClockBound, MaintenanceRefusal, MaintenanceRequest, SolicitationId, Store,
    VerifiedMaintenanceActivation, VerifiedMaintenanceOffer,
};
use canaverald::compute::protected::session_device::MemoryDriver;
use std::sync::atomic::Ordering;

mod coordinator;
mod planned_shutdown;
mod socket;

const SECOND: u64 = 1_000_000_000;
/// A test-only maintenance bound. It is not a qualified host value.
const BOUND: MaintenanceClockBound =
    MaintenanceClockBound::qualified(SECOND, canaveral_domain::MAX_MAINTENANCE_DURATION_NS);
/// Longer than the ordinary lease, so the prepared deadline extends it.
const DURATION: u64 = 600 * SECOND;
const OFFER: LogId = LogId {
    term: 3,
    index: 10,
    leader: Uuid::from_u128(0x71),
};
const ACTIVATION: LogId = LogId {
    term: 3,
    index: 12,
    leader: Uuid::from_u128(0x71),
};

fn running(gate: Gate) -> (Lifecycle, MemoryDriver, Exact) {
    let driver = MemoryDriver::new(Uuid::nil());
    let mut trial = Lifecycle::with_peer(None, Some(driver.clone()));
    trial.live.maintenance = gate;
    let (exact, heartbeat) = trial.prepare(None);
    let start = trial.start(exact, heartbeat, 5, 1_000);
    trial.live.apply(start).unwrap();
    trial.observe_until(exact, State::Running);
    (trial, driver, exact)
}

fn offer(request: MaintenanceRequest, challenges: &[Uuid]) -> VerifiedMaintenanceOffer {
    let mut challenges = challenges.to_vec();
    challenges.sort();
    VerifiedMaintenanceOffer::from_verified(
        OFFER,
        request.execution.target.host,
        request.execution.placement.incarnation,
        &challenges,
        request,
        DURATION,
    )
    .unwrap()
}

fn activate(offer: VerifiedMaintenanceOffer) -> VerifiedMaintenanceActivation {
    VerifiedMaintenanceActivation::from_verified(ACTIVATION, offer)
}

/// A new controller solicitation ID for each install call.
fn solicitation() -> SolicitationId {
    SolicitationId::new(Uuid::new_v4()).unwrap()
}

fn live_deadline(trial: &mut Lifecycle, exact: Exact) -> Deadline {
    match trial.live.apply(Operation::Observe { exact }).unwrap() {
        Reply::Live {
            deadline: Some(deadline),
            ..
        } => deadline,
        reply => panic!("expected a live deadline: {reply:?}"),
    }
}

/// The run loop publishes the arm it observes on its next tick.
fn wait_deadline(trial: &mut Lifecycle, exact: Exact, wanted: Deadline) {
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while live_deadline(trial, exact) != wanted {
        assert!(
            std::time::Instant::now() < until,
            "the live arm never showed {wanted:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn authority_path(trial: &Lifecycle, exact: Exact) -> PathBuf {
    directories::prepare(&trial.live.directory, exact.key.slot())
        .unwrap()
        .join("authority")
}

fn authority(trial: &Lifecycle, exact: Exact) -> canaveral_supervisor::FileStore {
    canaveral_supervisor::FileStore::new(authority_path(trial, exact))
}

fn durable_deadline(trial: &Lifecycle, exact: Exact) -> Option<Deadline> {
    authority(trial, exact).load().unwrap().deadline
}

/// An ordinary grant for `heartbeat`, signed with the fixture's key. It is
/// the roster's signing path with a test key, not a control node's.
fn signed_grant(signer: &rcgen::KeyPair, heartbeat: Heartbeat, renewal: u64) -> SignedRenewal {
    use rcgen::SigningKey;
    let log = heartbeat.policy.roster;
    let envelope = Message::Grant(RenewalGrant {
        heartbeat,
        required_revocation: 5,
        issuer: log.leader,
        renewal: LogId {
            index: log.index + renewal,
            ..log
        },
    })
    .encode()
    .unwrap();
    let signature = signer.sign(&Message::signing_bytes(&envelope)).unwrap();
    SignedRenewal {
        envelope,
        signature,
    }
}

/// Record the outstanding heartbeat and deliver an ordinary signed grant.
fn renew(trial: &mut Lifecycle, exact: Exact, renewal: u64) -> Heartbeat {
    let Reply::Heartbeat(heartbeat) = trial
        .live
        .apply(Operation::Record { exact, retry: None })
        .unwrap()
    else {
        panic!("expected an outstanding heartbeat");
    };
    let heartbeat = *heartbeat;
    let signed = signed_grant(&trial.signer, heartbeat, renewal);
    assert!(matches!(
        trial.live.apply(Operation::Deliver { exact, signed }),
        Ok(Reply::Delivered)
    ));
    heartbeat
}

#[test]
fn a_closed_gate_collects_prepares_and_installs_nothing() {
    let (mut trial, driver, exact) = running(Gate::default());
    let ordinary = live_deadline(&mut trial, exact);
    driver.advance(Duration::from_secs(1));
    assert_eq!(trial.live.maintenance_request(exact), Err(Failure::Closed));
    // An offer and activation naming the exact execution prepare and install
    // nothing either.
    let execution = exact.execution;
    let request = MaintenanceRequest {
        id: Uuid::new_v4(),
        execution: canaveral_supervisor::renewal::Execution {
            target: canaveral_supervisor::Target {
                installation: execution.installation_id,
                host: execution.node.node_id,
                workload: execution.workload_id,
            },
            placement: canaveral_supervisor::Placement {
                epoch: execution.epoch,
                incarnation: execution.node.incarnation,
                generation: execution.generation,
            },
            generation: execution.execution_generation,
        },
        origin: canaveral_supervisor::ClockOrigin {
            boot: execution.boot_origin,
            supervisor: execution.supervisor_origin,
        },
        sent: canaveral_supervisor::Instant(1),
    };
    let offer = offer(request, &[request.id]);
    assert_eq!(
        trial.live.prepare_maintenance(exact, offer),
        Err(Failure::Closed)
    );
    assert_eq!(
        trial
            .live
            .install_maintenance(exact, activate(offer), solicitation()),
        Err(Failure::Closed)
    );
    assert!(!authority_path(&trial, exact)
        .with_extension("maintenance")
        .exists());
    assert_eq!(live_deadline(&mut trial, exact), ordinary);
    assert_eq!(durable_deadline(&trial, exact), Some(ordinary));
}

#[test]
fn the_bridge_installs_a_prepared_activation_and_confirms_it_through_the_watchdog() {
    let (mut trial, driver, exact) = running(Gate::qualified_for_test(Some(BOUND)));
    let ordinary = live_deadline(&mut trial, exact);
    driver.advance(Duration::from_secs(1));
    let request = trial.live.maintenance_request(exact).unwrap();
    assert_eq!(
        request.execution.generation,
        exact.execution.execution_generation
    );
    let offer = offer(request, &[request.id]);
    let prepared = trial.live.prepare_maintenance(exact, offer).unwrap();
    assert_eq!(prepared.request, request);
    assert!(prepared.deadline.due > ordinary.due);
    // Preparation moves neither the live arm nor the durable deadline, and
    // keeps its request while it can still extend authority.
    assert_eq!(live_deadline(&mut trial, exact), ordinary);
    assert_eq!(durable_deadline(&trial, exact), Some(ordinary));
    assert_eq!(
        trial.live.maintenance_request(exact),
        Err(Failure::Declined)
    );
    assert_eq!(trial.live.prepare_maintenance(exact, offer), Ok(prepared));

    // An ordinary grant between preparation and activation renews as usual.
    driver.advance(Duration::from_secs(1));
    let heartbeat = renew(&mut trial, exact, 3);
    let renewed = live_deadline(&mut trial, exact);
    let until = std::time::Instant::now() + Duration::from_secs(2);
    let renewed = if renewed.sent == heartbeat.request.sent {
        renewed
    } else {
        loop {
            let observed = live_deadline(&mut trial, exact);
            if observed.sent == heartbeat.request.sent {
                break observed;
            }
            assert!(std::time::Instant::now() < until, "renewal never armed");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert!(renewed.due > ordinary.due && renewed.due < prepared.deadline.due);

    driver.advance(Duration::from_secs(1));
    let first = solicitation();
    let confirmation = trial
        .live
        .install_maintenance(exact, activate(offer), first)
        .unwrap();
    assert_eq!(confirmation.solicitation, first);
    assert_eq!(confirmation.execution, request.execution);
    assert_eq!(confirmation.origin, request.origin);
    assert_eq!(confirmation.installed.offer, OFFER);
    assert_eq!(confirmation.installed.activation, ACTIVATION);
    assert_eq!(confirmation.installed.request, request.id);
    assert_eq!(confirmation.installed.deadline, prepared.deadline);
    assert_eq!(durable_deadline(&trial, exact), Some(prepared.deadline));
    wait_deadline(&mut trial, exact, prepared.deadline);

    // A retry for a new solicitation confirms the same installation on a
    // fresh sample bound to that solicitation, without moving the deadline.
    driver.advance(Duration::from_secs(1));
    let second = solicitation();
    let retry = trial
        .live
        .install_maintenance(exact, activate(offer), second)
        .unwrap();
    assert_eq!(retry.installed, confirmation.installed);
    assert_eq!(retry.solicitation, second);
    assert!(retry.sampled > confirmation.sampled);
    assert_eq!(durable_deadline(&trial, exact), Some(prepared.deadline));
    assert_eq!(live_deadline(&mut trial, exact), prepared.deadline);

    // A later ordinary grant cannot shorten the installed deadline.
    renew(&mut trial, exact, 4);
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(live_deadline(&mut trial, exact), prepared.deadline);
    assert_eq!(durable_deadline(&trial, exact), Some(prepared.deadline));

    // The driver's watchdog keeps the run past every ordinary deadline and
    // stops it at the installed one.
    // The retry sampled the driver clock, which has not moved since.
    let past_ordinary = renewed.complete_by.0 + 90 * SECOND;
    driver.advance(Duration::from_nanos(past_ordinary - retry.sampled.0));
    trial.observe_until(exact, State::Running);
    assert_eq!(live_deadline(&mut trial, exact), prepared.deadline);
    driver.advance(Duration::from_nanos(
        prepared.deadline.complete_by.0 + SECOND - past_ordinary,
    ));
    trial.scope.store(2, Ordering::Release);
    trial.observe_until(exact, State::Stopped);
}

#[test]
fn refusals_partial_offers_and_stop_leave_the_ordinary_arm() {
    let (mut trial, driver, exact) = running(Gate::qualified_for_test(Some(BOUND)));
    let ordinary = live_deadline(&mut trial, exact);
    driver.advance(Duration::from_secs(1));

    // Another execution in the same slot holds no run here.
    let mut stale = exact;
    stale.execution.execution_generation = Uuid::new_v4();
    assert_eq!(trial.live.maintenance_request(stale), Err(Failure::NoRun));
    let request = trial.live.maintenance_request(exact).unwrap();
    let offer = offer(request, &[request.id]);
    assert_eq!(
        trial.live.prepare_maintenance(stale, offer),
        Err(Failure::WrongExecution)
    );
    // An offer for another incarnation of this host prepares nothing.
    let changed = VerifiedMaintenanceOffer::from_verified(
        OFFER,
        request.execution.target.host,
        request.execution.placement.incarnation + 1,
        &[request.id],
        request,
        DURATION,
    )
    .unwrap();
    assert_eq!(
        trial.live.prepare_maintenance(exact, changed),
        Err(Failure::Declined)
    );
    // An activation before any preparation installs nothing.
    assert_eq!(
        trial
            .live
            .install_maintenance(exact, activate(offer), solicitation()),
        Err(Failure::Refused(MaintenanceRefusal::NotPrepared))
    );

    let prepared = trial.live.prepare_maintenance(exact, offer).unwrap();
    let other_host = Uuid::from_u128(u128::MAX - 1);
    for (activation, failure) in [
        // It must follow its offer in the log.
        (
            VerifiedMaintenanceActivation::from_verified(OFFER, offer),
            Failure::Refused(MaintenanceRefusal::InvalidActivation),
        ),
        // A list naming another host's challenge is another offer than the
        // one this host acknowledged.
        (
            activate(self::offer(request, &[request.id, other_host])),
            Failure::Refused(MaintenanceRefusal::WrongOffer),
        ),
        (
            activate(changed),
            Failure::Refused(MaintenanceRefusal::WrongExecution),
        ),
    ] {
        assert_eq!(
            trial
                .live
                .install_maintenance(exact, activation, solicitation()),
            Err(failure)
        );
    }
    // A missing bound, or another bound than the one prepared, installs
    // nothing.
    trial.live.maintenance = Gate::qualified_for_test(None);
    assert_eq!(
        trial
            .live
            .install_maintenance(exact, activate(offer), solicitation()),
        Err(Failure::Closed)
    );
    trial.live.maintenance = Gate::qualified_for_test(Some(MaintenanceClockBound::qualified(
        2 * SECOND,
        canaveral_domain::MAX_MAINTENANCE_DURATION_NS,
    )));
    assert_eq!(
        trial
            .live
            .install_maintenance(exact, activate(offer), solicitation()),
        Err(Failure::Refused(MaintenanceRefusal::WrongOffer))
    );
    assert_eq!(live_deadline(&mut trial, exact), ordinary);
    assert_eq!(durable_deadline(&trial, exact), Some(ordinary));

    // After Stop, the prepared activation cannot reach the run.
    trial.live.maintenance = Gate::qualified_for_test(Some(BOUND));
    assert!(matches!(
        trial.live.apply(Operation::Stop { exact }),
        Ok(Reply::Uncertain)
    ));
    trial.observe_until(exact, State::Uncertain);
    assert_eq!(
        trial
            .live
            .install_maintenance(exact, activate(offer), solicitation()),
        Err(Failure::NotRunning)
    );
    assert_eq!(durable_deadline(&trial, exact), Some(ordinary));
    assert_ne!(Some(prepared.deadline), durable_deadline(&trial, exact));
}

#[test]
fn a_crash_after_preparation_leaves_the_ordinary_lease() {
    let (mut trial, driver, exact) = running(Gate::qualified_for_test(Some(BOUND)));
    let ordinary = live_deadline(&mut trial, exact);
    driver.advance(Duration::from_secs(1));
    let request = trial.live.maintenance_request(exact).unwrap();
    let offer = offer(request, &[request.id]);
    let prepared = trial.live.prepare_maintenance(exact, offer).unwrap();
    let store = authority(&trial, exact);

    // The worker ends before the activation arrives. Its run is released and
    // stopped, and the recovered worker holds no live run to install on.
    trial.scope.store(2, Ordering::Release);
    drop(trial.live);
    let journal =
        Journal::recover(&trial.root.path().join("sessions"), FencedSlice::fixture()).unwrap();
    let mut recovered = Live::open(trial.root.path(), journal).unwrap();
    recovered.maintenance = Gate::qualified_for_test(Some(BOUND));
    assert_eq!(
        recovered.install_maintenance(exact, activate(offer), solicitation()),
        Err(Failure::NoRun)
    );
    let record = store.load().unwrap();
    assert_eq!(record.deadline, Some(ordinary));
    assert_ne!(record.deadline, Some(prepared.deadline));
}
