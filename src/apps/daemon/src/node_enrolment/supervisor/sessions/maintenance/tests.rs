//! The maintenance session wire: its bounds, identity, position and
//! solicitation checks, and the unchanged encoding of the existing
//! operations.
use super::*;
use crate::node_enrolment::supervisor::sessions::{tests::fixture, Exact, Operation, Reply, State};
use canaveral_domain::MAX_MAINTENANCE_DURATION_NS;
use canaveral_supervisor::{
    renewal::Execution, ClockOrigin, Deadline, InstalledMaintenance, Instant,
    MaintenanceConfirmation,
};
use serde_json::json;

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

fn exact() -> Exact {
    fixture(6, Uuid::from_u128(0xb007), State::Running).exact
}

fn request(exact: Exact) -> MaintenanceRequest {
    let heartbeat = fixture(6, exact.execution.boot_origin, State::Running).heartbeat;
    MaintenanceRequest {
        id: Uuid::from_u128(0x5000),
        execution: heartbeat.execution,
        origin: heartbeat.request.origin,
        sent: Instant(30),
    }
}

fn offer(exact: Exact) -> Offer {
    let request = request(exact);
    Offer {
        position: OFFER,
        host: exact.execution.node,
        challenges: vec![Uuid::from_u128(0x10), request.id, Uuid::from_u128(0x9000)],
        request,
        duration_ns: 600_000_000_000,
    }
}

fn activation(exact: Exact) -> Activation {
    Activation {
        position: ACTIVATION,
        offer: offer(exact),
    }
}

fn solicitation(exact: Exact) -> Solicitation {
    let request = request(exact);
    Solicitation {
        id: SolicitationId::new(Uuid::from_u128(0x501)).unwrap(),
        host: exact.execution.node,
        request: request.id,
        offer: OFFER,
        activation: ACTIVATION,
    }
}

#[test]
fn existing_session_operations_keep_their_encoding() {
    let list = serde_json::to_value(Operation::List { after: None }).unwrap();
    assert_eq!(list, json!({"type": "list", "after": null}));
    let exact = exact();
    let observe = serde_json::to_value(Operation::Observe { exact }).unwrap();
    assert_eq!(
        observe,
        json!({"type": "observe", "exact": serde_json::to_value(exact).unwrap()})
    );
    assert_eq!(
        serde_json::to_value(Reply::Uncertain).unwrap(),
        json!({"type": "uncertain"})
    );
    assert_eq!(
        serde_json::to_value(Reply::Refused(
            crate::node_enrolment::supervisor::sessions::Refusal::Conflict
        ))
        .unwrap(),
        json!({"type": "refused", "body": "conflict"})
    );
    assert_eq!(
        serde_json::to_value(Reply::Retired(exact)).unwrap(),
        json!({"type": "retired", "body": serde_json::to_value(exact).unwrap()})
    );
}

#[test]
fn maintenance_operations_have_strict_tagged_encodings() {
    let exact = exact();
    let call = serde_json::to_value(Operation::InstallMaintenance {
        exact,
        activation: Box::new(activation(exact)),
        solicitation: solicitation(exact),
    })
    .unwrap();
    assert_eq!(call["type"], "install_maintenance");
    assert_eq!(call["solicitation"]["id"], json!(Uuid::from_u128(0x501)));
    assert!(serde_json::from_value::<Operation>(call.clone()).is_ok());
    // An unknown field anywhere, or a nil solicitation ID, is refused.
    let mut extra = call.clone();
    extra["activation"]["offer"]["window"] = json!(1);
    assert!(serde_json::from_value::<Operation>(extra).is_err());
    let mut nil = call;
    nil["solicitation"]["id"] = json!(Uuid::nil());
    assert!(serde_json::from_value::<Operation>(nil).is_err());
    assert_eq!(
        serde_json::to_value(Operation::MaintenanceRequest { exact }).unwrap()["type"],
        "maintenance_request"
    );
    assert_eq!(
        serde_json::to_value(Reply::MaintenanceDeclined(Decline::SolicitationMismatch)).unwrap(),
        json!({"type": "maintenance_declined", "body": "solicitation_mismatch"})
    );
}

#[test]
fn an_offer_must_be_bounded_and_name_the_exact_execution() {
    let exact = exact();
    assert!(offer(exact).verify(exact).is_ok());
    let mut other = exact;
    other.execution.execution_generation = Uuid::from_u128(0xdead);
    assert_eq!(offer(exact).verify(other), Err(Decline::WrongExecution));
    let mut origin = offer(exact);
    origin.request.origin.supervisor += 1;
    assert_eq!(origin.verify(exact), Err(Decline::WrongExecution));

    let request = request(exact);
    let mut full: Vec<_> = (1..=MAX_OFFER_CHALLENGES as u128)
        .map(Uuid::from_u128)
        .collect();
    full[0] = request.id;
    full.sort();
    let bounded = Offer {
        challenges: full.clone(),
        ..offer(exact)
    };
    assert!(bounded.verify(exact).is_ok());
    full.push(Uuid::from_u128(u128::MAX));
    let cases: [fn(&mut Offer); 10] = [
        |offer| offer.challenges.push(offer.request.id),
        |offer| offer.challenges.reverse(),
        |offer| offer.challenges.insert(0, Uuid::nil()),
        |offer| offer.challenges.retain(|id| *id != offer.request.id),
        |offer| offer.duration_ns = 0,
        |offer| offer.duration_ns = MAX_MAINTENANCE_DURATION_NS + 1,
        |offer| offer.host.incarnation += 1,
        |offer| offer.position.term = 0,
        |offer| offer.position.index = 0,
        |offer| offer.position.leader = Uuid::nil(),
    ];
    for (case, change) in cases.into_iter().enumerate() {
        let mut changed = offer(exact);
        change(&mut changed);
        assert_eq!(
            changed.verify(exact),
            Err(Decline::InvalidOffer),
            "case {case}"
        );
    }
    let too_many = Offer {
        challenges: full,
        ..offer(exact)
    };
    assert_eq!(too_many.verify(exact), Err(Decline::InvalidOffer));
}

#[test]
fn an_activation_must_follow_its_offer() {
    let exact = exact();
    assert!(activation(exact).verify(exact).is_ok());
    for position in [
        OFFER,
        LogId {
            term: 2,
            index: 12,
            ..ACTIVATION
        },
        LogId {
            leader: Uuid::nil(),
            ..ACTIVATION
        },
    ] {
        let changed = Activation {
            position,
            ..activation(exact)
        };
        assert_eq!(changed.verify(exact), Err(Decline::InvalidActivation));
    }
    let mut offer = activation(exact);
    offer.offer.duration_ns = 0;
    assert_eq!(offer.verify(exact), Err(Decline::InvalidOffer));
}

#[test]
fn a_solicitation_must_name_exactly_the_call() {
    let exact = exact();
    let activation = activation(exact);
    assert!(solicitation(exact).matches(exact, &activation));
    let cases: [fn(&mut Solicitation); 5] = [
        |s| s.host.incarnation += 1,
        |s| s.host.node_id = Uuid::from_u128(0xfeed),
        |s| s.request = Uuid::from_u128(0x10),
        |s| s.offer.index += 1,
        |s| s.activation.term += 1,
    ];
    for change in cases {
        let mut changed = solicitation(exact);
        change(&mut changed);
        assert!(!changed.matches(exact, &activation));
    }
}

#[test]
fn a_confirmation_counts_only_for_its_own_call() {
    let exact = exact();
    let activation = activation(exact);
    let sent = solicitation(exact);
    let request = activation.offer.request;
    let deadline = Deadline {
        sent: request.sent,
        duration_ns: activation.offer.duration_ns,
        due: Instant(request.sent.0 + 100),
        initiate_by: Instant(request.sent.0 + 200),
        complete_by: Instant(request.sent.0 + 300),
    };
    let genuine = MaintenanceConfirmation {
        execution: request.execution,
        origin: request.origin,
        installed: InstalledMaintenance {
            offer: OFFER,
            activation: ACTIVATION,
            request: request.id,
            challenges: [7; 32],
            deadline,
        },
        solicitation: sent.id,
        sampled: Instant(90),
    };
    let converted = confirmed(exact, &activation, sent, genuine).unwrap();
    assert_eq!(converted.solicitation.get(), sent.id.get());
    assert_eq!(log_id(converted.offer), OFFER);
    assert_eq!(log_id(converted.activation), ACTIVATION);
    assert_eq!(converted.request, request.id);
    assert_eq!(converted.challenges, [7; 32]);
    assert_eq!(converted.deadline.complete_by, deadline.complete_by.0);
    assert_eq!(converted.sampled, 90);
    let execution = |change: fn(&mut Execution)| {
        let mut changed = genuine;
        change(&mut changed.execution);
        changed
    };
    for forged in [
        MaintenanceConfirmation {
            solicitation: SolicitationId::new(Uuid::from_u128(0x502)).unwrap(),
            ..genuine
        },
        MaintenanceConfirmation {
            origin: ClockOrigin {
                supervisor: 2,
                ..genuine.origin
            },
            ..genuine
        },
        MaintenanceConfirmation {
            installed: InstalledMaintenance {
                activation: OFFER,
                ..genuine.installed
            },
            ..genuine
        },
        MaintenanceConfirmation {
            installed: InstalledMaintenance {
                request: Uuid::from_u128(0x10),
                ..genuine.installed
            },
            ..genuine
        },
        execution(|execution| execution.generation = Uuid::from_u128(0xdead)),
        execution(|execution| execution.placement.incarnation += 1),
    ] {
        assert_eq!(confirmed(exact, &activation, sent, forged), None);
    }
}
