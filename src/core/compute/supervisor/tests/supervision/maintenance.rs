//! Maintenance preparation helpers and supervisor-side activation (D118).
use super::*;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// A test-only maintenance bound. It is not a qualified host value.
pub(super) const BOUND: MaintenanceClockBound =
    MaintenanceClockBound::qualified(SECOND, MAX_MAINTENANCE_DURATION_NS);
const DURATION: u64 = 60 * SECOND;
const OFFER: renewal::LogId = renewal::LogId {
    term: 3,
    index: 10,
    leader: Uuid::from_u128(0x71),
};
const ACTIVATION: renewal::LogId = renewal::LogId {
    term: 3,
    index: 12,
    leader: Uuid::from_u128(0x71),
};

/// An offer whose host entry lists only this request.
pub(super) fn offer(
    position: renewal::LogId,
    request: MaintenanceRequest,
    duration_ns: u64,
) -> VerifiedMaintenanceOffer {
    offer_listing(position, request, duration_ns, &[request.id])
}

pub(super) fn offer_listing(
    position: renewal::LogId,
    request: MaintenanceRequest,
    duration_ns: u64,
    challenges: &[Uuid],
) -> VerifiedMaintenanceOffer {
    let mut challenges = challenges.to_vec();
    challenges.sort();
    VerifiedMaintenanceOffer::from_verified(
        position,
        request.execution.target.host,
        request.execution.placement.incarnation,
        &challenges,
        request,
        duration_ns,
    )
    .unwrap()
}

fn activate(offer: VerifiedMaintenanceOffer) -> VerifiedMaintenanceActivation {
    VerifiedMaintenanceActivation::from_verified(ACTIVATION, offer)
}

struct Host {
    vm: TestVm,
    _directory: tempfile::TempDir,
    path: PathBuf,
    store: FileStore,
}

fn host() -> Host {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("authority");
    let mut store = FileStore::new(path.clone());
    store.provision(super::first_placement(TARGET)).unwrap();
    Host {
        vm: TestVm::new(),
        _directory: directory,
        path,
        store,
    }
}

fn running<'a>(
    vm: &TestVm,
    store: &'a mut FileStore,
    limits: TimingLimits,
) -> DriverBinding<'a, TestVm, FileStore> {
    let mut supervisor = open(
        vm,
        store,
        origin(8, 0).boot,
        limits,
        true,
        true,
        std::time::Duration::from_secs(2),
    );
    launch(&mut supervisor, 5 * SECOND);
    supervisor
}

/// Begin and prepare through a second handle, as the host daemon would.
fn prepare(
    path: &Path,
    origin: ClockOrigin,
    now: Instant,
    limits: TimingLimits,
    position: renewal::LogId,
) -> (VerifiedMaintenanceOffer, PreparedMaintenance) {
    let mut sidecar = FileStore::new(path.to_path_buf());
    let request = sidecar.begin_maintenance(origin, now).unwrap().unwrap();
    let offer = offer(position, request, DURATION);
    let prepared = sidecar
        .prepare_maintenance(
            offer,
            origin,
            now,
            Timing::new(limits).unwrap(),
            Some(BOUND),
        )
        .unwrap()
        .unwrap();
    (offer, prepared)
}

/// What a refusal must leave unchanged: the durable deadline and the armed run.
fn authority(
    path: &Path,
    supervisor: &DriverBinding<'_, TestVm, FileStore>,
) -> (Option<Deadline>, Report) {
    (
        FileStore::new(path.to_path_buf()).load().unwrap().deadline,
        supervisor.report(),
    )
}

fn assert_unchanged(
    path: &Path,
    supervisor: &DriverBinding<'_, TestVm, FileStore>,
    before: &(Option<Deadline>, Report),
) {
    let report = supervisor.report();
    assert_eq!(
        report.inventory.armed().map(|arm| arm.deadline),
        before.1.inventory.armed().map(|arm| arm.deadline)
    );
    assert_eq!(report.authority, before.1.authority);
    assert_eq!(
        FileStore::new(path.to_path_buf()).load().unwrap().deadline,
        before.0
    );
}

#[test]
fn maintenance_activation_installs_the_prepared_deadline_and_confirms_it() {
    let Host {
        vm,
        path,
        mut store,
        _directory,
    } = host();
    let mut supervisor = running(&vm, &mut store, limits());
    let origin = supervisor.report().origin;
    let ordinary = supervisor.report().authority.unwrap();
    vm.advance(SECOND);
    let (offer, prepared) = prepare(&path, origin, vm.now(), limits(), OFFER);
    assert_eq!(prepared.deadline.due, Instant(SECOND + DURATION - SECOND));

    vm.advance(SECOND);
    let confirmation = supervisor
        .install_maintenance(activate(offer), Some(BOUND))
        .unwrap();
    let installed = confirmation.installed;
    assert_eq!(installed.deadline, prepared.deadline);
    assert_eq!(installed.offer, OFFER);
    assert_eq!(installed.activation, ACTIVATION);
    assert_eq!(installed.request, prepared.request.id);
    assert_eq!(installed.challenges, prepared.challenges);
    assert_eq!(confirmation.origin, origin);
    assert_eq!(confirmation.execution, prepared.request.execution);
    assert_eq!(confirmation.sampled, vm.now());
    let report = supervisor.report();
    assert_eq!(report.authority, Some(prepared.deadline));
    assert_eq!(
        report.inventory.armed().map(|arm| arm.deadline),
        Some(prepared.deadline)
    );
    // The deadline and its source are durable together.
    let durable = FileStore::new(path.clone()).load().unwrap();
    assert_eq!(durable.deadline, Some(prepared.deadline));
    assert_eq!(
        durable.request.map(|r| r.sent),
        Some(prepared.deadline.sent)
    );

    // An idempotent retry confirms again on a fresh sample without moving
    // the arm or the record's deadline.
    vm.advance(SECOND);
    let retry = supervisor
        .install_maintenance(activate(offer), Some(BOUND))
        .unwrap();
    assert_eq!(retry.installed, installed);
    assert_eq!(retry.sampled, vm.now());
    assert_eq!(
        FileStore::new(path.clone()).load().unwrap().deadline,
        Some(prepared.deadline)
    );

    // A later request replaces the preparation journal. A retry of the
    // installed activation still confirms from the durable record.
    assert!(FileStore::new(path.clone())
        .begin_maintenance(origin, vm.now())
        .unwrap()
        .is_some());
    assert_eq!(
        supervisor
            .install_maintenance(activate(offer), Some(BOUND))
            .unwrap()
            .installed,
        installed
    );
    drop(supervisor);

    // The independent watchdog carries the installed deadline: it keeps the
    // run past the ordinary bound and stops it at the maintenance bound with
    // no supervisor present.
    vm.advance(ordinary.complete_by.0 + PAD - vm.now().0);
    assert_eq!(vm.physical().state, VmState::Running);
    vm.advance(prepared.deadline.complete_by.0 + PAD - vm.now().0);
    assert_eq!(vm.physical().state, VmState::Stopped);
}

#[test]
fn maintenance_activation_requires_a_qualified_bound_covering_the_offer() {
    let Host {
        vm,
        path,
        mut store,
        _directory,
    } = host();
    let ordinary_loss = SECOND / 4;
    let limits = TimingLimits {
        lost_host_ns: ordinary_loss,
        ..limits()
    };
    let mut supervisor = running(&vm, &mut store, limits);
    let origin = supervisor.report().origin;
    vm.advance(SECOND);
    let (offer, prepared) = prepare(&path, origin, vm.now(), limits, OFFER);
    let before = authority(&path, &supervisor);
    for (bound, refusal) in [
        (None, MaintenanceRefusal::NoQualifiedBound),
        (
            Some(MaintenanceClockBound::qualified(SECOND, DURATION - 1)),
            MaintenanceRefusal::BoundDoesNotCover,
        ),
        // A maintenance bound below the ordinary bound is not qualified.
        (
            Some(MaintenanceClockBound::qualified(
                ordinary_loss - 1,
                MAX_MAINTENANCE_DURATION_NS,
            )),
            MaintenanceRefusal::BoundDoesNotCover,
        ),
        (
            Some(MaintenanceClockBound::qualified(DURATION, DURATION)),
            MaintenanceRefusal::BoundDoesNotCover,
        ),
        // A different qualified bound would install another deadline than
        // the one acknowledged.
        (
            Some(MaintenanceClockBound::qualified(
                2 * SECOND,
                MAX_MAINTENANCE_DURATION_NS,
            )),
            MaintenanceRefusal::WrongOffer,
        ),
    ] {
        assert_eq!(
            supervisor.install_maintenance(activate(offer), bound),
            Err(refusal)
        );
        assert_unchanged(&path, &supervisor, &before);
    }
    let timing = Timing::new(limits).unwrap();
    assert_eq!(
        timing.maintenance_deadline(prepared.request.sent, DURATION, BOUND),
        Some(prepared.deadline)
    );
    assert_eq!(
        supervisor
            .install_maintenance(activate(offer), Some(BOUND))
            .unwrap()
            .installed
            .deadline,
        prepared.deadline
    );
}

#[test]
fn maintenance_activation_refuses_stale_replaced_and_partial_offers() {
    let Host {
        vm,
        path,
        mut store,
        _directory,
    } = host();
    let mut supervisor = running(&vm, &mut store, limits());
    let origin = supervisor.report().origin;
    let mut sidecar = FileStore::new(path.clone());
    vm.advance(SECOND);
    let request = sidecar
        .begin_maintenance(origin, vm.now())
        .unwrap()
        .unwrap();
    let first = offer(OFFER, request, DURATION);
    let before = authority(&path, &supervisor);

    // Partial preparation: the request exists but nothing was prepared.
    assert_eq!(
        supervisor.install_maintenance(activate(first), Some(BOUND)),
        Err(MaintenanceRefusal::NotPrepared)
    );
    assert_unchanged(&path, &supervisor, &before);

    let timing = Timing::new(limits()).unwrap();
    let prepare = |sidecar: &mut FileStore, offer| {
        sidecar
            .prepare_maintenance(offer, origin, vm.now(), timing, Some(BOUND))
            .unwrap()
            .unwrap()
    };
    prepare(&mut sidecar, first);
    let refusals = [
        // The activation must follow its offer in the log.
        (
            VerifiedMaintenanceActivation::from_verified(OFFER, first),
            MaintenanceRefusal::InvalidActivation,
        ),
        (
            VerifiedMaintenanceActivation::from_verified(
                renewal::LogId {
                    term: 2,
                    ..ACTIVATION
                },
                first,
            ),
            MaintenanceRefusal::InvalidActivation,
        ),
        // Another offer, list or duration than the one prepared.
        (
            activate(offer(
                renewal::LogId { index: 9, ..OFFER },
                request,
                DURATION,
            )),
            MaintenanceRefusal::WrongOffer,
        ),
        (
            activate(offer_listing(
                OFFER,
                request,
                DURATION,
                &[request.id, Uuid::max()],
            )),
            MaintenanceRefusal::WrongOffer,
        ),
        (
            activate(offer(OFFER, request, DURATION + SECOND)),
            MaintenanceRefusal::WrongOffer,
        ),
    ];
    for (activation, refusal) in refusals {
        assert_eq!(
            supervisor.install_maintenance(activation, Some(BOUND)),
            Err(refusal)
        );
        assert_unchanged(&path, &supervisor, &before);
    }

    // A successor offer replaces the preparation. The earlier offer's
    // activation cannot count for it.
    let successor_position = renewal::LogId { index: 11, ..OFFER };
    let successor = offer(successor_position, request, DURATION);
    let prepared = prepare(&mut sidecar, successor);
    assert_eq!(
        supervisor.install_maintenance(activate(first), Some(BOUND)),
        Err(MaintenanceRefusal::WrongOffer)
    );
    assert_unchanged(&path, &supervisor, &before);
    let installed = supervisor
        .install_maintenance(activate(successor), Some(BOUND))
        .unwrap()
        .installed;
    assert_eq!(installed.offer, successor_position);
    assert_eq!(installed.deadline, prepared.deadline);
    assert_eq!(
        supervisor.install_maintenance(activate(first), Some(BOUND)),
        Err(MaintenanceRefusal::WrongOffer)
    );
    assert_eq!(supervisor.report().authority, Some(prepared.deadline));
}

#[test]
fn maintenance_activation_refuses_another_host_incarnation_or_generation() {
    let Host {
        vm,
        path,
        mut store,
        _directory,
    } = host();
    let mut supervisor = running(&vm, &mut store, limits());
    let origin = supervisor.report().origin;
    vm.advance(SECOND);
    let (offer, prepared) = prepare(&path, origin, vm.now(), limits(), OFFER);
    let request = prepared.request;
    let MaintenanceRequest { id, execution, .. } = request;

    // The challenge list must be well formed and name the request.
    let from = |host, incarnation, challenges: &[Uuid], request| {
        VerifiedMaintenanceOffer::from_verified(
            OFFER,
            host,
            incarnation,
            challenges,
            request,
            DURATION,
        )
    };
    let host = execution.target.host;
    let incarnation = execution.placement.incarnation;
    assert!(from(host, incarnation, &[], request).is_none());
    assert!(from(host, incarnation, &[Uuid::max()], request).is_none());
    assert!(from(host, incarnation, &[Uuid::nil(), id], request).is_none());
    assert!(from(host, incarnation, &[id, id], request).is_none());
    let (low, high) = if id < Uuid::max() {
        (id, Uuid::max())
    } else {
        (Uuid::from_u128(1), id)
    };
    assert!(from(host, incarnation, &[high, low], request).is_none());
    assert!(from(host, incarnation, &[low, high], request).is_some());

    let before = authority(&path, &supervisor);
    let timing = Timing::new(limits()).unwrap();
    let mut sidecar = FileStore::new(path.clone());
    let wrong_generation = MaintenanceRequest {
        execution: renewal::Execution {
            generation: Uuid::from_u128(0x99),
            ..execution
        },
        ..request
    };
    let wrong_placement = MaintenanceRequest {
        execution: renewal::Execution {
            placement: Placement {
                generation: execution.placement.generation + 1,
                ..execution.placement
            },
            ..execution
        },
        ..request
    };
    for wrong in [
        from(Uuid::from_u128(0x98), incarnation, &[id], request).unwrap(),
        from(host, incarnation + 1, &[id], request).unwrap(),
        from(host, incarnation, &[id], wrong_generation).unwrap(),
        from(host, incarnation, &[id], wrong_placement).unwrap(),
    ] {
        assert_eq!(
            sidecar
                .prepare_maintenance(wrong, origin, vm.now(), timing, Some(BOUND))
                .unwrap(),
            None
        );
        assert_eq!(
            supervisor.install_maintenance(activate(wrong), Some(BOUND)),
            Err(MaintenanceRefusal::WrongExecution)
        );
        assert_unchanged(&path, &supervisor, &before);
    }
    assert!(supervisor
        .install_maintenance(activate(offer), Some(BOUND))
        .is_ok());
}

#[test]
fn maintenance_activation_refuses_lost_continuity_and_expired_leases() {
    // A restarted supervisor has a new clock origin and no ordinary
    // authority, so the retained preparation installs nothing.
    let Host {
        vm,
        path,
        mut store,
        _directory,
    } = host();
    let ordinary = {
        let supervisor = running(&vm, &mut store, limits());
        let origin = supervisor.report().origin;
        vm.advance(SECOND);
        let (offer, _) = prepare(&path, origin, vm.now(), limits(), OFFER);
        let ordinary = supervisor.report().authority.unwrap();
        drop(supervisor);
        let mut restarted = open(
            &vm,
            &mut store,
            origin.boot,
            limits(),
            true,
            true,
            std::time::Duration::from_secs(2),
        );
        assert_ne!(restarted.report().origin, origin);
        let before = authority(&path, &restarted);
        assert!(restarted
            .install_maintenance(activate(offer), Some(BOUND))
            .is_err());
        assert_unchanged(&path, &restarted, &before);
        ordinary
    };
    vm.advance(ordinary.complete_by.0 + PAD - vm.now().0);
    assert_eq!(vm.physical().state, VmState::Stopped);

    // An expired ordinary lease cannot be revived by its preparation.
    let Host {
        vm,
        path,
        mut store,
        _directory,
    } = host();
    let mut supervisor = running(&vm, &mut store, limits());
    let origin = supervisor.report().origin;
    vm.advance(SECOND);
    let (offer, _) = prepare(&path, origin, vm.now(), limits(), OFFER);
    let ordinary = supervisor.report().authority.unwrap();
    vm.advance(ordinary.due.0 - vm.now().0);
    assert!(supervisor
        .install_maintenance(activate(offer), Some(BOUND))
        .is_err());
    assert_eq!(
        FileStore::new(path.clone()).load().unwrap().deadline,
        Some(ordinary)
    );
    assert_ne!(
        supervisor
            .report()
            .inventory
            .armed()
            .map(|arm| arm.deadline.due),
        Some(Instant(SECOND + DURATION - SECOND))
    );
    vm.advance(ordinary.complete_by.0 + PAD - vm.now().0);
    supervisor.dispatch(Event::Tick);
    assert_eq!(vm.physical().state, VmState::Stopped);
}

#[test]
fn maintenance_installation_keeps_ordinary_renewal_open() {
    let vm = TestVm::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("authority");
    let mut store = FileStore::new(path.clone());
    let control = renewal_tests::ScriptedControl::new();
    let roster = control.configuration().roster;
    let duration = renewal::LeaseDuration(LEASE_DURATION_NS);
    let configuration = renewal::ConfigurationInput {
        roster,
        duration,
        authenticated_digest: roster.configuration_digest(duration),
    };
    store
        .provision(
            super::first_placement(TARGET)
                .with_renewal_configuration(configuration)
                .unwrap(),
        )
        .unwrap();
    let limits = TimingLimits {
        fast_rate_ppm: 1_001_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 500_000_000,
        completion_host_ns: 8 * SECOND,
        lost_host_ns: 250_000_000,
        timer_quantum_ns: 25_000_000,
    };
    let mut supervisor = open(
        &vm,
        &mut store,
        origin(8, 0).boot,
        limits,
        true,
        true,
        std::time::Duration::from_secs(2),
    );
    launch(&mut supervisor, LEASE_DURATION_NS);
    let origin = supervisor.report().origin;
    supervisor
        .apply_renewal_configuration(Some(configuration))
        .unwrap();
    let mut sidecar = FileStore::new(path.clone());
    let request = sidecar
        .begin_maintenance(origin, vm.now())
        .unwrap()
        .unwrap();
    let offer = offer(OFFER, request, 120 * SECOND);
    let prepared = sidecar
        .prepare_maintenance(
            offer,
            origin,
            vm.now(),
            Timing::new(limits).unwrap(),
            Some(BOUND),
        )
        .unwrap()
        .unwrap();
    vm.advance(SECOND);
    let installed = supervisor
        .install_maintenance(activate(offer), Some(BOUND))
        .unwrap()
        .installed;

    // A shorter renewal leaves the longer maintenance arm in force.
    let renew = |supervisor: &mut DriverBinding<'_, TestVm, FileStore>, term| {
        let heartbeat = supervisor.renewal_client().record_request(None).unwrap();
        supervisor
            .dispatch(Event::Renewal(&control.grant(heartbeat, term)))
            .outcome
    };
    assert_eq!(
        renew(&mut supervisor, 2),
        Some(Outcome::Replay(prepared.deadline))
    );
    assert_eq!(
        supervisor
            .install_maintenance(activate(offer), Some(BOUND))
            .map(|c| c.installed),
        Ok(installed)
    );

    // A later renewal moves the arm beyond it and retires the installation.
    vm.advance(60 * SECOND);
    let Some(Outcome::Accepted(later)) = renew(&mut supervisor, 2) else {
        panic!("expected a later ordinary deadline");
    };
    assert!(later.due > prepared.deadline.due);
    assert_eq!(
        supervisor.install_maintenance(activate(offer), Some(BOUND)),
        Err(MaintenanceRefusal::Supervisor(Outcome::NonForwardDeadline))
    );
    assert_eq!(supervisor.report().authority, Some(later));
    assert_eq!(FileStore::new(path).load().unwrap().deadline, Some(later));
}
