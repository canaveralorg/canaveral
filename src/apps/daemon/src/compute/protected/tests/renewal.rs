use super::{control::Control, *};
use crate::control_renewal::{HostHeartbeats, HostRenewalTrust};
use canaveral_domain::LEASE_DURATION_NS;

fn pinned(control: &Control) -> Rig {
    let mut rig = rig();
    let config = control.trust.configuration();
    rig.admission.voter_keys_digest = config.roster.policy(config.duration).voter_keys_digest;
    rig
}

impl Rig {
    fn prepare_renewable(&self, control: &Control) -> Result<(), ProtectedRefusal> {
        self.host
            .prepare_for_renewal(&self.memory, self.work, &spec(), &control.trust)
    }

    fn launch_renewable(
        &self,
        binding: &mut DriverBinding<'_, MemoryDriver, FileStore>,
        control: &Control,
    ) -> LeaseAdmission {
        let (run, live) = self
            .host
            .launch_with_renewal(binding, self.work, &control.trust, |heartbeat| {
                let mut live = self.admission;
                live.execution.execution_generation = heartbeat.execution.generation;
                live.execution.supervisor_origin = heartbeat.request.origin.supervisor;
                Some((live, control.grant(heartbeat)))
            })
            .unwrap();
        assert_eq!(live.execution.execution_generation, run.generation);
        live
    }
}

#[test]
fn interrupted_prepare_cannot_change_or_drop_the_renewal_pin() {
    let control = Control::new();
    let other = Control::new();
    let rig = pinned(&control);
    let refused = DriverError::Refused(ErrorCode::UnsupportedOrInvalidVmSpec);
    rig.memory
        .inject(Operation::Prepare, Injection::Before, refused);
    assert_eq!(
        rig.host.prepare_for_renewal(
            &rig.memory,
            PermanentWork {
                replica: 1,
                ..rig.work
            },
            &spec(),
            &control.trust
        ),
        Err(ProtectedRefusal::AdmissionMismatch)
    );
    assert!(!rig.directory.path().join("compute").exists());
    assert_eq!(
        rig.prepare_renewable(&control),
        Err(ProtectedRefusal::Driver(refused))
    );
    let owner = rig.token();
    assert_eq!(
        rig.host
            .place(&rig.memory, &rig.admission, rig.work, &spec()),
        Err(ProtectedRefusal::AdmissionMismatch)
    );
    assert_eq!(
        rig.prepare_renewable(&other),
        Err(ProtectedRefusal::AdmissionMismatch)
    );
    assert!(rig.memory.list().unwrap().is_empty());
    rig.prepare_renewable(&control).unwrap();
    assert_eq!(rig.token(), owner);
}

#[test]
fn a_pinned_start_requires_control_to_sign_the_reserved_generation_and_challenge() {
    let control = Control::new();
    for attempt in 0..3 {
        let rig = pinned(&control);
        rig.prepare_renewable(&control).unwrap();
        let mut reserved = None;
        rig.supervise(|binding| {
            assert_eq!(
                rig.host.launch(binding, rig.work, |_| panic!(
                    "legacy launch reached control"
                )),
                Err(ProtectedRefusal::AdmissionMismatch)
            );
            let refused =
                rig.host
                    .launch_with_renewal(binding, rig.work, &control.trust, |heartbeat| {
                        reserved = Some(heartbeat);
                        assert_eq!(
                            rig.host.abandoned_start(rig.work),
                            Err(ProtectedRefusal::Storage)
                        );
                        let mut live = rig.admission;
                        live.execution.execution_generation = heartbeat.execution.generation;
                        live.execution.supervisor_origin = heartbeat.request.origin.supervisor;
                        let mut signed = heartbeat;
                        match attempt {
                            0 => return None,
                            1 => signed.request.challenge += 1,
                            _ => signed.execution.generation = Uuid::new_v4(),
                        }
                        Some((live, control.grant(signed)))
                    });
            assert_eq!(
                refused,
                Err(if attempt == 0 {
                    ProtectedRefusal::Supervisor(None)
                } else {
                    ProtectedRefusal::AdmissionMismatch
                })
            );
            assert_eq!(
                binding.dispatch(Event::Start).outcome,
                Some(Outcome::StartRefused)
            );
            assert_eq!(binding.report().inventory.state(), VmState::Stopped);
        });
        assert_eq!(rig.host.abandoned_start(rig.work), Ok(reserved));
        assert!(rig.host.runs(rig.work).unwrap().is_empty());
        rig.supervise(|binding| {
            assert_eq!(
                rig.host
                    .launch_with_renewal(binding, rig.work, &control.trust, |_| panic!(
                        "recovered an abandoned reservation"
                    )),
                Err(ProtectedRefusal::AlreadyPlaced)
            );
        });
    }

    let rig = pinned(&control);
    rig.prepare_renewable(&control).unwrap();
    rig.supervise(|binding| {
        let live = rig.launch_renewable(binding, &control);
        assert_eq!(rig.host.abandoned_start(rig.work), Ok(None));
        let next = binding.renewal_client().record_request(None).unwrap();
        assert_eq!(
            next.execution.generation,
            live.execution.execution_generation
        );
        assert!(next.term_floor > live.admission.term);
        rig.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));
        assert_eq!(
            binding.dispatch(Event::Tick).report.inventory.state(),
            VmState::Stopped
        );
    });
}

#[test]
fn only_the_admitted_live_generation_can_open_the_mailbox() {
    let control = Control::new();
    let rig = pinned(&control);
    rig.prepare_renewable(&control).unwrap();
    rig.supervise(|binding| {
        let live = rig.launch_renewable(binding, &control);
        let mut wrong_origin = live;
        wrong_origin.execution.supervisor_origin += 1;
        let mut wrong_pin = live;
        wrong_pin.voter_keys_digest[0] ^= 1;
        let mut wrong_roster = live;
        wrong_roster.roster.term += 1;
        let mut missing = live;
        missing.required_revocation = 1;
        for admission in [
            rig.admission,
            wrong_origin,
            wrong_pin,
            wrong_roster,
            missing,
        ] {
            let expected = if admission == missing {
                ProtectedRefusal::Supervisor(Some(Outcome::RevocationsMissing))
            } else {
                ProtectedRefusal::AdmissionMismatch
            };
            assert_eq!(
                rig.host
                    .attach_renewals(binding, rig.work, &admission, &control.trust),
                Err(expected)
            );
        }
        let other = Control::new();
        let mut changed = live;
        changed.voter_keys_digest = pinned(&other).admission.voter_keys_digest;
        assert_eq!(
            binding.renewal_client().record_request(None),
            Err(Outcome::WrongRenewalPolicy)
        );
        rig.host
            .attach_renewals(binding, rig.work, &live, &control.trust)
            .unwrap();
        assert_eq!(
            rig.host
                .attach_renewals(binding, rig.work, &changed, &other.trust),
            Err(ProtectedRefusal::Supervisor(Some(
                Outcome::WrongRenewalPolicy
            )))
        );
        rig.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));
        assert_eq!(
            binding.dispatch(Event::Tick).report.inventory.state(),
            VmState::Stopped
        );
    });
}

#[test]
fn the_binding_and_journal_must_name_the_same_instance_and_permit() {
    let control = Control::new();
    let rig = pinned(&control);
    rig.prepare_renewable(&control).unwrap();
    let second = work(2, 8);
    let driver = MemoryDriver::new(INSTALLATION);
    rig.host
        .prepare_for_renewal(&driver, second, &spec(), &control.trust)
        .unwrap();
    rig.supervise(|binding| {
        assert_eq!(
            rig.host.launch(binding, second, |_| panic!(
                "foreign binding reached control"
            )),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        let live = rig.launch_renewable(binding, &control);
        let mut launches = rig.host.launches(rig.work).unwrap();
        // Even a copy of the exact live handle and generation cannot
        // substitute for a different permit's authority store.
        journal::save(&rig.host.launches_path(second), &launches).unwrap();
        assert_eq!(
            rig.host.attach_renewals(
                binding,
                second,
                &LeaseAdmission {
                    permit_id: second.permit.id,
                    ..live
                },
                &control.trust
            ),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        let instance = launches.handle.clone().unwrap();
        launches.runs.last_mut().unwrap().instance =
            InstanceHandle::issue(INSTALLATION, instance.id);
        journal::save(&rig.host.launches_path(rig.work), &launches).unwrap();
        assert_eq!(
            rig.host
                .attach_renewals(binding, rig.work, &live, &control.trust),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        rig.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));
        assert_eq!(
            binding.dispatch(Event::Tick).report.inventory.state(),
            VmState::Stopped
        );
    });
}

const TIMEOUT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn attaching_older_trust_preserves_the_active_pin_and_mailbox() {
    let control = Control::new();
    let handoff = control.handoff().await;
    let verified = handoff
        .verify(crate::control_renewal::AuthorityEpoch::BOOTSTRAP)
        .unwrap();
    let rig = pinned(&control);
    rig.prepare_renewable(&control).unwrap();
    rig.supervise(|binding| {
        let live = rig.launch_renewable(binding, &control);
        // The policy pin has no epoch: a host in another epoch still refuses.
        let pin = binding.pinned_renewal_policy();
        let other = crate::control_renewal::AuthorityEpoch::new(2).unwrap();
        assert_eq!(
            ProtectedVmHost::activate_roster(binding, &verified, None, other),
            Err(Outcome::WrongRenewalPolicy)
        );
        assert_eq!(binding.pinned_renewal_policy(), pin);
        ProtectedVmHost::activate_roster(
            binding,
            &verified,
            None,
            crate::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let before = binding.pinned_renewal_policy().unwrap();
        let arm = binding.report().inventory.armed().unwrap();
        assert_eq!(
            rig.host
                .attach_renewals(binding, rig.work, &live, &control.trust),
            Err(ProtectedRefusal::Supervisor(Some(
                Outcome::WrongRenewalPolicy
            )))
        );
        assert_eq!(binding.pinned_renewal_policy(), Some(before));
        assert_eq!(
            binding
                .renewal_client()
                .record_request(None)
                .unwrap()
                .policy,
            before
        );
        assert_eq!(binding.report().inventory.armed(), Some(arm));
    });
}

#[tokio::test]
async fn restarted_transport_can_activate_newer_trust_without_disabling_renewal() {
    let control = Arc::new(Control::new());
    let handoff = control.handoff().await;
    let latest = HostRenewalTrust::from_verified_checkpoint(
        &handoff.steps[1].checkpoint,
        crate::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let config = latest.configuration();
    let policy = config.roster.policy(config.duration);
    let rig = Arc::new(pinned(&control));
    rig.prepare_renewable(&control).unwrap();
    let (transport, receiver) = HostHeartbeats::channel();
    let (host, signer) = (rig.clone(), control.clone());
    let (done, completion) = tokio::sync::oneshot::channel();
    let runner = rig
        .host
        .spawn(
            Arc::new(rig.memory.clone()),
            rig.work,
            move |mut binding| {
                let live = host.launch_renewable(&mut binding, &signer);
                let due = binding.report().inventory.armed().unwrap().deadline.due;
                let exit =
                    host.host
                        .drive_renewals(&mut binding, host.work, &live, &latest, receiver);
                let _ = done.send((due, exit));
            },
        )
        .unwrap();
    let observation = tokio::time::timeout(TIMEOUT, async {
        assert_eq!(
            transport.record_request(None).await,
            Some(Err(Outcome::WrongRenewalPolicy))
        );
        let mut incomplete = handoff.clone();
        incomplete.steps.truncate(1);
        assert_eq!(
            transport
                .activate_roster(
                    &incomplete,
                    crate::control_renewal::AuthorityEpoch::BOOTSTRAP
                )
                .await,
            Some(Err(Outcome::WrongRenewalPolicy))
        );
        assert_eq!(
            transport.record_request(None).await,
            Some(Err(Outcome::WrongRenewalPolicy))
        );
        // The first refusal leaves the final roster required on retry.
        assert_eq!(
            transport
                .activate_roster(
                    &incomplete,
                    crate::control_renewal::AuthorityEpoch::BOOTSTRAP
                )
                .await,
            Some(Err(Outcome::WrongRenewalPolicy))
        );
        assert_eq!(
            transport
                .activate_roster(&handoff, crate::control_renewal::AuthorityEpoch::BOOTSTRAP)
                .await,
            Some(Ok(()))
        );
        let heartbeat = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(heartbeat.policy, policy);
        drop(transport);
        rig.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));
        completion.await.unwrap()
    })
    .await;
    if observation.is_err() {
        rig.memory
            .advance(Duration::from_nanos(2 * LEASE_DURATION_NS));
    }
    let (due, exit) =
        observation.expect("restarted transport reached the handoff and original expiry");
    runner.join().unwrap().unwrap();
    assert_eq!(exit.attachment, Ok(()));
    assert_eq!(exit.report.inventory.state(), VmState::Stopped);
    assert_eq!(exit.report.protected_lease_expired.unwrap().due, due);
}

#[tokio::test]
async fn authenticated_mailbox_handoff_activates_joint_then_final_at_the_existing_deadline() {
    let control = Arc::new(Control::new());
    let handoff = control.handoff().await;
    let rig = Arc::new(pinned(&control));
    rig.prepare_renewable(&control).unwrap();
    let (transport, receiver) = HostHeartbeats::channel();
    let (host, signer) = (rig.clone(), control.clone());
    let (done, completion) = tokio::sync::oneshot::channel();
    let runner = rig
        .host
        .spawn(
            Arc::new(rig.memory.clone()),
            rig.work,
            move |mut binding| {
                let live = host.launch_renewable(&mut binding, &signer);
                let deadline = binding.report().inventory.armed().unwrap().deadline;
                let exit = host.host.drive_renewals(
                    &mut binding,
                    host.work,
                    &live,
                    &signer.trust,
                    receiver,
                );
                let _ = done.send((deadline, exit));
            },
        )
        .unwrap();
    let observation = tokio::time::timeout(TIMEOUT, async {
        let initial = transport.record_request(None).await.unwrap().unwrap();
        let mut forged = handoff.clone();
        forged.steps[1].signatures.clear();
        assert_eq!(
            transport
                .activate_roster(&forged, crate::control_renewal::AuthorityEpoch::BOOTSTRAP)
                .await,
            Some(Err(Outcome::WrongRenewalPolicy))
        );
        assert_eq!(
            transport
                .record_request(Some(initial.request.challenge))
                .await,
            Some(Ok(initial))
        );
        let mut joint = handoff.clone();
        joint.steps.truncate(1);
        assert_eq!(
            transport
                .activate_roster(&joint, crate::control_renewal::AuthorityEpoch::BOOTSTRAP)
                .await,
            Some(Ok(()))
        );
        assert_eq!(
            transport
                .record_request(Some(initial.request.challenge))
                .await,
            Some(Err(Outcome::NoOutstandingRequest))
        );
        let current = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(current.policy.roster.index, 3);
        assert_eq!(current.term_floor, 3);
        assert_eq!(
            transport
                .activate_roster(&handoff, crate::control_renewal::AuthorityEpoch::BOOTSTRAP)
                .await,
            Some(Ok(()))
        );
        assert_eq!(
            transport
                .activate_roster(&joint, crate::control_renewal::AuthorityEpoch::BOOTSTRAP)
                .await,
            Some(Err(Outcome::WrongRenewalPolicy))
        );
        let current = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(current.policy.roster.index, 5);
        assert_eq!(current.term_floor, 4);
        drop(transport);
        rig.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));
        completion.await.unwrap()
    })
    .await;
    if observation.is_err() {
        rig.memory
            .advance(Duration::from_nanos(2 * LEASE_DURATION_NS));
    }
    let (deadline, exit) = observation.expect("activation and expiry reached their boundaries");
    runner.join().unwrap().unwrap();
    exit.attachment.unwrap();
    assert_eq!(exit.report.inventory.state(), VmState::Stopped);
    assert_eq!(
        exit.report.protected_lease_expired.unwrap().due,
        deadline.due
    );
}

#[tokio::test]
async fn signed_mailbox_renewal_extends_the_watchdog_from_the_original_send() {
    let control = Arc::new(Control::new());
    let rig = Arc::new(pinned(&control));
    rig.prepare_renewable(&control).unwrap();
    let (transport, receiver) = HostHeartbeats::channel();
    let host = rig.clone();
    let signer = control.clone();
    let (done, completion) = tokio::sync::oneshot::channel();
    let runner = rig
        .host
        .spawn(
            Arc::new(rig.memory.clone()),
            rig.work,
            move |mut binding| {
                let live = host.launch_renewable(&mut binding, &signer);
                let exit = host.host.drive_renewals(
                    &mut binding,
                    host.work,
                    &live,
                    &signer.trust,
                    receiver,
                );
                let _ = done.send(exit);
            },
        )
        .unwrap();
    let observation = tokio::time::timeout(TIMEOUT, async {
        let initial = transport.record_request(None).await.unwrap().unwrap();
        let run = rig.host.runs(rig.work).unwrap().pop().unwrap();
        assert_eq!(initial.execution.generation, run.generation);
        rig.memory.advance(Duration::from_secs(10));
        let request = transport.record_request(None).await.unwrap().unwrap();
        rig.memory.advance(Duration::from_secs(5));
        assert_eq!(
            transport
                .record_request(Some(request.request.challenge))
                .await,
            Some(Ok(request))
        );
        let mut foreign = request;
        foreign.execution.generation = Uuid::new_v4();
        transport.deliver(control.grant(foreign)).await;
        let rejected = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(rejected.term_floor, initial.term_floor);
        transport.deliver(control.grant(request)).await;
        // The following record is a FIFO barrier after the verified reply.
        let later = transport.record_request(None).await.unwrap().unwrap();
        assert_eq!(initial.term_floor, 2);
        assert_eq!(later.term_floor, 3);
        rig.memory
            .advance(Duration::from_nanos(LEASE_DURATION_NS - 15 * SECOND));
        assert_eq!(
            transport
                .record_request(None)
                .await
                .unwrap()
                .unwrap()
                .term_floor,
            3
        );
        assert_eq!(rig.physical(&run).state, VmState::Running);
        drop(transport);
        rig.memory.advance(Duration::from_secs(10));
        (completion.await.unwrap(), run, request)
    })
    .await;
    if observation.is_err() {
        rig.memory
            .advance(Duration::from_nanos(2 * LEASE_DURATION_NS));
    }
    let (exit, run, request) = observation.expect("no expiry at send-time deadline");
    runner.join().unwrap().unwrap();
    exit.attachment.unwrap();
    let report = exit.report;
    assert_eq!(report.inventory.state(), VmState::Stopped);
    let expiry = report.protected_lease_expired.unwrap();
    assert_eq!(expiry.execution, run.generation);
    assert_eq!(expiry.due.0, request.request.sent.0 + LEASE_DURATION_NS);
    assert_eq!(rig.physical(&run).state, VmState::Stopped);
}

#[tokio::test]
async fn expiry_preempts_a_queued_request_and_does_not_wait_for_transport() {
    for queued in [true, false] {
        let control = Control::new();
        let rig = Arc::new(pinned(&control));
        rig.prepare_renewable(&control).unwrap();
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let (reply, result) = tokio::sync::oneshot::channel();
        sender
            .try_send(SupervisorHeartbeat::Record { retry: None, reply })
            .unwrap();
        let host = rig.clone();
        let (finished, completion) = tokio::sync::oneshot::channel();
        let runner = rig
            .host
            .spawn(
                Arc::new(rig.memory.clone()),
                rig.work,
                move |mut binding| {
                    let live = host.launch_renewable(&mut binding, &control);
                    if queued {
                        host.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));
                    }
                    let exit = host.host.drive_renewals(
                        &mut binding,
                        host.work,
                        &live,
                        &control.trust,
                        receiver,
                    );
                    let _ = finished.send((exit, live));
                },
            )
            .unwrap();
        let received = tokio::time::timeout(TIMEOUT, result).await.unwrap();
        if queued {
            assert!(received.is_err());
        } else {
            // The first request proves the loop is active. Leave the inbox
            // open and empty for the rest of the run.
            received.unwrap().unwrap();
            rig.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));
        }
        let (exit, live) = tokio::time::timeout(TIMEOUT, completion)
            .await
            .unwrap()
            .unwrap();
        runner.join().unwrap().unwrap();
        exit.attachment.unwrap();
        assert_eq!(exit.report.inventory.state(), VmState::Stopped);
        assert_eq!(
            exit.report.protected_lease_expired.unwrap().execution,
            live.execution.execution_generation
        );
        assert!(sender.is_closed());
    }
}

#[tokio::test]
async fn refused_mailbox_keeps_ticking_and_reports_unconfirmed_stop() {
    let control = Control::new();
    let rig = Arc::new(pinned(&control));
    rig.prepare_renewable(&control).unwrap();
    let (transport, receiver) = HostHeartbeats::channel();
    let host = rig.clone();
    let (done, completion) = tokio::sync::oneshot::channel();
    // The injected refusal belongs to the tick's stop, not the storage
    // watchdog. Keep saves on the fixture clock while we cross the deadline.
    // A real storage stall is covered separately in the supervisor suite.
    struct PromptSaves;
    impl canaveral_supervisor::DriverWaitClock for PromptSaves {
        fn wait(&self, completed: &std::sync::mpsc::Receiver<()>, budget: Duration) -> bool {
            completed.recv_timeout(budget) != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        }
        fn wait_for_save(&self, completed: &std::sync::mpsc::Receiver<()>, _: Duration) -> bool {
            self.wait(completed, TIMEOUT)
        }
    }
    let runner = std::thread::spawn(move || {
        let instance = host.host.launches(host.work).unwrap().handle.unwrap();
        let mut store = host.host.store(host.work);
        let mut binding = DriverBinding::recover_with_wait_clock(
            Arc::new(host.memory.clone()),
            &mut store,
            instance,
            host.host.config(host.work),
            host.host.timeout,
            Arc::new(PromptSaves),
        )
        .unwrap();
        let mut live = host.launch_renewable(&mut binding, &control);
        let correct = live;
        assert_eq!(
            host.host
                .confirmed_stop(&binding, host.work, &correct, None),
            Ok(None)
        );
        live.execution.supervisor_origin += 1;
        assert_eq!(
            host.host.confirmed_stop(&binding, host.work, &live, None),
            Err(ProtectedRefusal::AdmissionMismatch)
        );
        // Cross the deadline before the first tick. Otherwise an
        // in-flight observation can confirm the driver's own halt
        // before the supervisor attempts the injected stop.
        host.memory.inject(
            Operation::ForceStop,
            Injection::Before,
            DriverError::OutcomeUnknown(ErrorCode::CannotVerifyWorkloadStop),
        );
        host.memory.advance(Duration::from_nanos(LEASE_DURATION_NS));

        let exit =
            host.host
                .drive_renewals(&mut binding, host.work, &live, &control.trust, receiver);
        assert_eq!(
            host.host
                .confirmed_stop(&binding, host.work, &correct, None),
            Ok(None)
        );
        let _ = done.send(exit);
        binding.dispatch(Event::Tick).report.inventory.state()
    });
    assert_eq!(
        tokio::time::timeout(TIMEOUT, transport.record_request(None))
            .await
            .unwrap(),
        None
    );
    let exit = tokio::time::timeout(TIMEOUT, completion)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(exit.attachment, Err(ProtectedRefusal::AdmissionMismatch));
    assert_eq!(
        exit.report.condition,
        Some(canaveral_supervisor::Condition::StopUnconfirmed)
    );
    assert_eq!(exit.report.inventory.state(), VmState::Unknown);
    assert!(exit.report.protected_lease_expired.is_some());
    assert_eq!(runner.join().unwrap(), VmState::Stopped);
}
