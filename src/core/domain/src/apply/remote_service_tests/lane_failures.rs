//! Failure behaviour of the remote service lane. Decision 12 makes remote
//! placement the only service lane, so each service behaviour that the local
//! lane's failure tests proved, before that lane became virtual machine only,
//! has an equivalent here, or is proved by a named test elsewhere in
//! `remote_service_tests`:
//!
//! | local test | remote equivalent |
//! | --- | --- |
//! | `observed_container_exit_applies_restart_policy_and_backoff` | `remote_exit_evidence_and_no_executor_refusals_are_durable`, `remote_natural_exit_reoffers_only_after_policy_backoff`, `a_policy_suppressed_slot_releases_its_reservation` |
//! | `service_restart_backoff_caps_across_new_permits_on_the_same_allocation` | `remote_restart_backoff_caps_at_64_seconds_across_permits` |
//! | `confirmed_service_absence_honours_the_exited_containers_policy` | `remote_natural_exit_reoffers_only_after_policy_backoff` and `a_policy_suppressed_slot_releases_its_reservation` run every case of the local test (always, on failure with a failed and a clean exit, never) through a lost observation, the exit and the confirmed absence |
//! | `service_probes_withdraw_endpoints_without_lifecycle_effects` | `remote_probe_failures_withdraw_endpoints_without_a_new_offer` |
//! | `resumed_service_evidence_advances_endpoint_revision_at_the_same_clock` | `remote_resumed_evidence_advances_the_endpoint_revision_at_the_same_clock` |
//! | `service_endpoint_projection_never_publishes_an_ineligible_permit` | `remote_endpoint_page_never_lists_an_ineligible_permit`, `project_endpoint_snapshot_reads_ready_remote_replicas_and_withdraws_only_the_fenced_member` |
//! | `service_scales_in_order_across_committed_process_crashes` | `remote_scale_down_releases_only_after_cleanup_and_finishes_deletion`, `remote_scale_down_retires_from_the_highest_ordinal_after_replayed_commands` |
//! | `volume_first_create_waits_for_the_whole_replica_attachment` (service part) | `remote_endpoint_page_withholds_a_replica_without_ready_volume_access` |
//!
//! Remote acceptance matrix, by existing test: stale grants
//! (`rejects_stale_and_foreign_dispatch_before_acceptance`), lost replies
//! (`dispatch_journal_restarts_at_each_cut_and_retries_lost_receipts`,
//! `remote_outcome_replays_bind_permit_incarnation_and_enrolled_key`),
//! uncertain stops (`uncertain_execution_reopens_for_observation_only`), late
//! cleanup (`committed_proven_absence_is_never_started_or_observed_again`,
//! `superseded_dispatch_observes_only_its_durable_terminal_receipt`) and no
//! second writer (`remote_launch_edits_wait_for_old_permit_cleanup_before_replacement`).

use super::*;

fn report(
    tx: &mut MemoryTransaction,
    work: PermanentWork,
    sequence: Version,
    result: RemoteResult,
) -> Applied {
    remote(
        tx,
        CONTROL,
        RemotePlacement::Report {
            enrolment_key: HOST_KEY.into(),
            progress: RemoteProgress {
                work,
                sequence,
                result,
            },
        },
    )
}

fn probe(passed: bool, sequence: Version) -> RemoteResult {
    RemoteResult::Probe {
        sample: ServiceProbeReport {
            version: 1,
            container: 0,
            sequence,
            passed,
        },
    }
}

/// Reports a new execution accepted and started, and passing its probe when
/// the container has a health check.
fn start(tx: &mut MemoryTransaction, work: PermanentWork, probed: bool) {
    let steps = [
        (1, RemoteResult::Accepted),
        (2, RemoteResult::Started),
        (3, probe(true, 1)),
    ];
    for (sequence, result) in steps.into_iter().take(if probed { 3 } else { 2 }) {
        let applied = report(tx, work, sequence, result);
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    }
}

/// Give container 0 a port and a health check that one failure withdraws.
fn serve(tx: &mut MemoryTransaction, service: Object, probed: bool) {
    let project = service.collection.project().unwrap();
    let mut resource = permanent::row(tx, service).ok().unwrap();
    let PermanentConfig::Service(spec) = &mut resource.spec.workload else {
        panic!("service fixture")
    };
    spec.containers[0].ports = vec![ServicePort {
        name: "http".into(),
        port: 8080,
    }];
    spec.containers[0].health_check = probed.then(|| HealthCheck {
        port: "http".into(),
        interval_seconds: 1,
        timeout_seconds: 1,
        success_threshold: 1,
        failure_threshold: 1,
    });
    for index in [
        service,
        obj(
            Collection::PermanentLive {
                project,
                resource_kind: PermanentKind::Service,
            },
            service.id,
        ),
    ] {
        put_resource(
            tx,
            Subject::Object(index),
            Resource::Permanent(Box::new(resource.clone())),
        );
    }
}

/// A service whose container serves a port, with replicas 0..`started`
/// placed and ready. With `probed` its readiness depends on a probe that
/// one failure withdraws; without, on its running sample.
fn ready_service(
    replicas: u16,
    started: u16,
    probed: bool,
) -> (MemoryTransaction, Object, Vec<PermanentWork>) {
    let (mut tx, object, _) = super::status_fixture(&[HOST, SECOND], replicas);
    serve(&mut tx, object, probed);
    let mut works = Vec::new();
    for replica in 0..started {
        let node = place_replica(&mut tx, object, replica);
        let work = dispatch(&tx, node, None).0.unwrap().work;
        start(&mut tx, work, probed);
        works.push(work);
    }
    (tx, object, works)
}

fn endpoint_query(object: Object) -> QueryKind {
    QueryKind::ServiceEndpoints {
        object,
        consumer: None,
        after: None,
        limit: 8,
    }
}

fn endpoints(tx: &MemoryTransaction, object: Object) -> ServiceEndpointPage {
    let View::ServiceEndpoints(page) =
        read_as(tx, Actor::Node(CONTROL), endpoint_query(object)).unwrap()
    else {
        panic!("no endpoint view");
    };
    page
}

fn listed(page: &ServiceEndpointPage) -> Vec<(u16, Version)> {
    page.items
        .iter()
        .map(|row| (row.execution.replica, row.execution.permit.id))
        .collect()
}

/// A restart policy of `always` backs off 2, 4, 8, 16, 32 and then 64
/// seconds, however many permits the slot has used. Every replacement
/// permit keeps the slot's host reservation.
#[test]
fn remote_restart_backoff_caps_at_64_seconds_across_permits() {
    let (mut tx, object, _, _) = fixture_with_restart_policy(Some(RestartPolicy::Always));
    attest(&mut tx, HOST);
    remote(
        &mut tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            object,
            generation: 1,
            images: Some(images()),
        },
    );
    assert_eq!(place_replica(&mut tx, object, 0), HOST);
    let reservation = RecordKey::PermanentReservation(permanent_assignment(object, 0));
    let allocation = tx.get(&reservation).unwrap();
    assert!(allocation.is_some());
    let offer = RemotePlacement::Offer {
        object,
        replica: 0,
        generation: 1,
        node: HOST,
    };
    let mut work = dispatch(&tx, HOST, None).0.unwrap().work;
    for (attempt, delay) in [2, 4, 8, 16, 32, 64, 64].into_iter().enumerate() {
        for (sequence, result) in [
            (1, RemoteResult::Accepted),
            (2, RemoteResult::Started),
            (
                3,
                RemoteResult::Exited {
                    container: 0,
                    exit_status: 0,
                },
            ),
        ] {
            let applied = report(&mut tx, work, sequence, result);
            assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        }
        let exit_at = maintenance::clock(&tx).unwrap().at;
        let retry_at = issuer_deadline(exit_at, delay).unwrap();
        resource_reply(remote(&mut tx, CONTROL, offer.clone()));
        resource_reply(remote(&mut tx, CONTROL, offer.clone()));
        assert_eq!(
            tx.get(&RecordKey::PermanentRestart(object, 0)).unwrap(),
            Some(Record::PermanentRestart(PermanentRestart {
                generation: 1,
                attempts: attempt as u32 + 1,
                retry_at: Some(retry_at),
            })),
            "attempt {attempt}"
        );
        assert_eq!(tx.get(&reservation).unwrap(), allocation);
        // One second early nothing is offered; at the deadline it is.
        maintenance::advance(&mut tx, retry_at - 1).unwrap();
        attest(&mut tx, HOST);
        assert_eq!(
            remote(&mut tx, CONTROL, offer.clone()),
            Applied::Rejected(ErrorCode::PermanentBusy)
        );
        maintenance::advance(&mut tx, retry_at).unwrap();
        attest(&mut tx, HOST);
        let Applied::PermanentPermit(permit) = remote(&mut tx, CONTROL, offer.clone()) else {
            panic!("expected a replacement permit at attempt {attempt}");
        };
        assert_ne!(permit.id, work.permit.id);
        assert_eq!(tx.get(&reservation).unwrap(), allocation);
        work = dispatch(&tx, HOST, None).0.unwrap().work;
        assert_eq!(work.permit, permit);
    }
}

/// Failed probes withdraw the replica's endpoint when they reach the
/// threshold. They do not change the permit: no new offer is accepted, the
/// reservation and restart rows stay as they were and nothing retires.
#[test]
fn remote_probe_failures_withdraw_endpoints_without_a_new_offer() {
    let (mut tx, object, works) = ready_service(2, 2, true);
    let before = endpoints(&tx, object);
    assert_eq!(
        listed(&before),
        [(0, works[0].permit.id), (1, works[1].permit.id)]
    );
    let rows = |tx: &MemoryTransaction| {
        [0, 1].map(|replica| {
            (
                tx.get(&RecordKey::PermanentRestart(object, replica))
                    .unwrap(),
                tx.get(&RecordKey::PermanentReservation(permanent_assignment(
                    object, replica,
                )))
                .unwrap(),
                permanent::report_permit(tx, object, replica)
                    .unwrap()
                    .map(|permit| permit.id),
            )
        })
    };
    let rows_before = rows(&tx);
    let applied = report(&mut tx, works[1], 4, probe(false, 2));
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    let after = endpoints(&tx, object);
    assert_eq!(listed(&after), [(0, works[0].permit.id)]);
    // The failure is committed without a clock tick, so the endpoint
    // revision, not the clock, moves.
    assert_eq!(after.clock, before.clock);
    assert!(after.revision > before.revision);
    assert_eq!(rows(&tx), rows_before);
    let offer = |replica, node| RemotePlacement::Offer {
        object,
        replica,
        generation: 1,
        node,
    };
    for (replica, node) in [(0, works[0].node()), (1, works[1].node())] {
        assert_eq!(
            remote(&mut tx, CONTROL, offer(replica, node)),
            Applied::Empty
        );
        assert!(matches!(
            remote(
                &mut tx,
                CONTROL,
                RemotePlacement::Release { object, replica }
            ),
            Applied::Rejected(_)
        ));
    }
    let value = permanent::row(&tx, object).ok().unwrap();
    assert_eq!(value.state, PermanentState::Desired);
    assert_eq!(rows(&tx), rows_before);
}

/// Evidence that resumes after the endpoint lapsed lists the replica again
/// at the same committed clock, and the page's revision moves so a reader
/// holding the lapsed page sees the change. A host resumes either with a
/// running sample (no health check) or, once a running sample has made the
/// observation current again, with a probe result.
#[test]
fn remote_resumed_evidence_advances_the_endpoint_revision_at_the_same_clock() {
    for probed in [false, true] {
        let (mut tx, object, works) = ready_service(1, 1, probed);
        let work = works[0];
        let ready = endpoints(&tx, object);
        assert_eq!(ready.items.len(), 1);
        maintenance::advance(&mut tx, ready.items[0].valid_until).unwrap();
        let expired = endpoints(&tx, object);
        assert!(expired.items.is_empty());
        // Only the endpoint lapsed: the replica's status still reads ready.
        let status = permanent::row(&tx, object).ok().unwrap();
        assert!(status
            .observed
            .iter()
            .any(|row| row.permit_id == work.permit.id && row.state == ReplicaState::Ready));
        if probed {
            // A probe cannot revive a lapsed observation.
            assert_eq!(
                report(&mut tx, work, 4, probe(true, 2)),
                Applied::Rejected(ErrorCode::PermanentReportStale)
            );
            let applied = report(&mut tx, work, 4, RemoteResult::Started);
            assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
            let running = endpoints(&tx, object);
            assert_eq!(running.clock, expired.clock);
            assert!(running.revision > expired.revision);
            assert!(running.items.len() <= 1);
        }
        let sequence = if probed { 5 } else { 3 };
        let resume = if probed {
            probe(true, 2)
        } else {
            RemoteResult::Started
        };
        let held = endpoints(&tx, object);
        let applied = report(&mut tx, work, sequence, resume);
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        let resumed = endpoints(&tx, object);
        assert_eq!(resumed.items.len(), 1, "probed: {probed}");
        assert_eq!(resumed.clock, expired.clock);
        assert!(resumed.revision > held.revision, "probed: {probed}");
        assert!(resumed.items[0].valid_until > resumed.clock);
    }
}

/// Every listed endpoint belongs to the replica's current permit, whose
/// replica reads ready and whose execution is running.
fn assert_only_eligible_permits(tx: &MemoryTransaction, object: Object) -> Vec<(u16, Version)> {
    let page = endpoints(tx, object);
    let value = permanent::row(tx, object).ok().unwrap();
    for row in &page.items {
        let replica = row.execution.replica;
        let current = permanent::report_permit(tx, object, replica)
            .unwrap()
            .expect("a listed replica has a permit");
        assert_eq!(row.execution.permit, current, "replica {replica}");
        assert!(
            value
                .observed
                .iter()
                .any(|report| report.permit_id == current.id && report.state == ReplicaState::Ready),
            "replica {replica} is not ready"
        );
        assert!(row.valid_until > page.clock);
    }
    listed(&page)
}

/// Through a failed probe, a lapse, an exit, a replacement offer and the
/// replacement's start, a page lists a permit only while it is the slot's
/// current, ready and fresh one. A replaced permit is never listed again
/// and its replacement is listed only once it reports ready.
#[test]
fn remote_endpoint_page_never_lists_an_ineligible_permit() {
    let (mut tx, object, works) = ready_service(2, 2, true);
    let [first, second] = [works[0], works[1]];
    let ids = |listed: &[(u16, Version)]| listed.iter().map(|row| row.0).collect::<Vec<_>>();
    assert_eq!(ids(&assert_only_eligible_permits(&tx, object)), [0, 1]);

    // A failed probe removes the replica; a later passing probe restores it.
    assert!(!matches!(
        report(&mut tx, second, 4, probe(false, 2)),
        Applied::Rejected(_)
    ));
    assert_eq!(ids(&assert_only_eligible_permits(&tx, object)), [0]);
    let at = maintenance::clock(&tx).unwrap().at;
    maintenance::advance(&mut tx, at + 1).unwrap();
    assert!(!matches!(
        report(&mut tx, second, 5, probe(true, 3)),
        Applied::Rejected(_)
    ));
    assert_eq!(ids(&assert_only_eligible_permits(&tx, object)), [0, 1]);

    // A failed exit removes the replica until its replacement is ready.
    let exit = report(
        &mut tx,
        second,
        6,
        RemoteResult::Exited {
            container: 0,
            exit_status: 1,
        },
    );
    assert!(!matches!(exit, Applied::Rejected(_)), "{exit:?}");
    assert_eq!(ids(&assert_only_eligible_permits(&tx, object)), [0]);
    let offer = RemotePlacement::Offer {
        object,
        replica: 1,
        generation: 1,
        node: second.node(),
    };
    resource_reply(remote(&mut tx, CONTROL, offer.clone()));
    resource_reply(remote(&mut tx, CONTROL, offer.clone()));
    assert_eq!(ids(&assert_only_eligible_permits(&tx, object)), [0]);
    let retry_at = issuer_deadline(maintenance::clock(&tx).unwrap().at, 2).unwrap();
    maintenance::advance(&mut tx, retry_at).unwrap();
    attest(&mut tx, HOST);
    attest(&mut tx, SECOND);
    let Applied::PermanentPermit(replacement) = remote(&mut tx, CONTROL, offer) else {
        panic!("expected a replacement permit");
    };
    assert_ne!(replacement.id, second.permit.id);
    // Offered but not reported: not listed.
    let before_start = assert_only_eligible_permits(&tx, object);
    assert!(before_start.iter().all(|row| row.0 != 1));
    let work = dispatch(&tx, second.node(), None).0.unwrap().work;
    assert_eq!(work.permit, replacement);
    start(&mut tx, work, true);
    let listed = assert_only_eligible_permits(&tx, object);
    assert!(listed.contains(&(1, replacement.id)));
    assert!(listed.iter().all(|row| row.1 != second.permit.id));
    assert!(listed
        .iter()
        .all(|row| row.1 != first.permit.id || row.0 == 0));

    // A lapsed clock removes every endpoint without touching any permit.
    let last = endpoints(&tx, object)
        .items
        .iter()
        .map(|row| row.valid_until)
        .max()
        .unwrap();
    maintenance::advance(&mut tx, last).unwrap();
    assert!(assert_only_eligible_permits(&tx, object).is_empty());
}

/// A replica whose volumes are not ready for its permit is never listed,
/// even while its execution runs and reads ready. The remote executor
/// refuses attached inputs until the host adapters land, so Container
/// publishes no endpoint for such a replica.
#[test]
fn remote_endpoint_page_withholds_a_replica_without_ready_volume_access() {
    let (mut tx, object, works) = ready_service(1, 1, true);
    assert_eq!(listed(&endpoints(&tx, object)), [(0, works[0].permit.id)]);
    let project = object.collection.project().unwrap();
    let mut resource = permanent::row(&tx, object).ok().unwrap();
    let PermanentConfig::Service(spec) = &mut resource.spec.workload else {
        unreachable!()
    };
    spec.containers[0].volumes.push(ServiceVolumeRef {
        id: id(7_000),
        destination: None,
    });
    for index in [
        object,
        obj(
            Collection::PermanentLive {
                project,
                resource_kind: PermanentKind::Service,
            },
            object.id,
        ),
    ] {
        put_resource(
            &mut tx,
            Subject::Object(index),
            Resource::Permanent(Box::new(resource.clone())),
        );
    }
    let View::PermanentExecution(view) = read_as(
        &tx,
        Actor::Node(works[0].node()),
        QueryKind::PermanentExecution { object, replica: 0 },
    )
    .unwrap() else {
        panic!("expected execution");
    };
    assert_eq!(
        view.volumes.access,
        VolumeAccess::Blocked(ErrorCode::VolumeNotReady)
    );
    assert!(endpoints(&tx, object).items.is_empty());
}

/// A service scaled from three replicas to one retires slot 2 and then slot
/// 1, whatever a restarted control loop re-sends: repeating a committed
/// cleanup offer or release changes nothing, and no lower slot is released
/// ahead of a higher one.
#[test]
fn remote_scale_down_retires_from_the_highest_ordinal_after_replayed_commands() {
    let (mut tx, object, owner, _) = fixture_with_hosts(&[HOST, SECOND], 3, None);
    attest(&mut tx, HOST);
    attest(&mut tx, SECOND);
    resource_reply(remote(
        &mut tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            object,
            generation: 1,
            images: Some(images()),
        },
    ));
    for replica in 0..3 {
        place_replica(&mut tx, object, replica);
    }
    let project = object.collection.project().unwrap();
    let scope = EphemeralScope::Project { project };
    assert_eq!(permanent::usage(&tx, scope).unwrap().count, 3);
    let version = permanent::row(&tx, object).ok().unwrap().version;
    let scaled = resource_reply(run(
        &mut tx,
        command(
            owner,
            40,
            Some(version),
            patch_spec(
                object,
                serde_json::json!({"workload":{"config":{"replicas":1}}}),
            ),
        ),
    ));
    attest(&mut tx, HOST);
    attest(&mut tx, SECOND);
    let release = |replica| RemotePlacement::Release { object, replica };
    let revision = |tx: &MemoryTransaction| tx.change_bounds().unwrap().1;
    assert_eq!(
        permanent::retiring_replica(&tx, object, &scaled).unwrap(),
        Some(2)
    );
    for (retiring, count) in [(2_u16, 3), (1, 2)] {
        let value = permanent::row(&tx, object).ok().unwrap();
        assert_eq!(
            permanent::retiring_replica(&tx, object, &value).unwrap(),
            Some(retiring)
        );
        // Only the highest ordinal is released; a lower slot never is.
        for lower in 0..retiring {
            assert!(matches!(
                remote(&mut tx, CONTROL, release(lower)),
                Applied::Rejected(_)
            ));
        }
        let permit = permanent::report_permit(&tx, object, retiring)
            .unwrap()
            .unwrap();
        let offer = RemotePlacement::Offer {
            object,
            replica: retiring,
            generation: 1,
            node: permit.node,
        };
        // The slot never started, so one cleanup offer retires its permit.
        resource_reply(remote(&mut tx, CONTROL, offer.clone()));
        let committed = revision(&tx);
        assert!(matches!(
            remote(&mut tx, CONTROL, offer),
            Applied::Empty | Applied::Rejected(_)
        ));
        assert_eq!(revision(&tx), committed, "replayed offer for {retiring}");
        assert!(matches!(
            remote(&mut tx, CONTROL, release(retiring)),
            Applied::Resource(Resource::Node(_))
        ));
        assert_eq!(permanent::usage(&tx, scope).unwrap().count, count);
        // Re-sending the release after a restart finishes the slot once.
        let finished = resource_reply(remote(&mut tx, CONTROL, release(retiring)));
        assert_eq!(permanent::usage(&tx, scope).unwrap().count, count - 1);
        let committed = revision(&tx);
        assert!(matches!(
            remote(&mut tx, CONTROL, release(retiring)),
            Applied::Rejected(_)
        ));
        assert_eq!(revision(&tx), committed, "replayed release of {retiring}");
        assert_eq!(finished.spec.replica_count(), 1);
    }
    let value = permanent::row(&tx, object).ok().unwrap();
    assert_eq!(
        permanent::retiring_replica(&tx, object, &value).unwrap(),
        None
    );
    assert!(permanent::report_permit(&tx, object, 0).unwrap().is_some());
    assert!(permanent::report_permit(&tx, object, 1).unwrap().is_none());
    assert!(permanent::report_permit(&tx, object, 2).unwrap().is_none());
}

/// A reserve whose reply is lost has committed. The restarted control loop
/// re-sends it at the ledger revision it read before and is refused, so
/// the host's capacity is charged once.
#[test]
fn remote_reserve_with_a_lost_reply_never_charges_twice() {
    let (mut tx, object, _) = super::status_fixture(&[HOST, SECOND], 1);
    let View::ServicePlacement {
        decision:
            PlacementDecision::Place {
                node,
                expected_revision,
                ..
            },
        ..
    } = placement(&tx, object, 0)
    else {
        panic!("no placement");
    };
    let ledger = |tx: &MemoryTransaction| {
        mutation::cluster_view::ledger(&OwnerView::reader(tx), node.node_id).unwrap()
    };
    let before = ledger(&tx);
    let reserve = RemotePlacement::Reserve {
        object,
        replica: 0,
        generation: 1,
        node,
        ledger_revision: expected_revision,
    };
    assert!(matches!(
        remote(&mut tx, CONTROL, reserve.clone()),
        Applied::Resource(Resource::Node(_))
    ));
    let charged = ledger(&tx);
    assert!(charged.revision > before.revision);
    assert_ne!(charged, before);
    // The control loop restarts and re-sends the same reserve.
    // The refusal is `no_eligible_node`, not a version conflict: the slot
    // already holds its reservation, so the host no longer qualifies for a
    // second one before the stale ledger revision is compared.
    assert_eq!(
        remote(&mut tx, CONTROL, reserve),
        Applied::Rejected(ErrorCode::NoEligibleNode)
    );
    assert_eq!(ledger(&tx), charged);
    // Its next pass reads the committed reservation and offers it.
    assert!(matches!(
        remote(
            &mut tx,
            CONTROL,
            RemotePlacement::Offer {
                object,
                replica: 0,
                generation: 1,
                node,
            }
        ),
        Applied::PermanentPermit(_)
    ));
    assert_eq!(ledger(&tx), charged);
}

/// Known limitation. `RefreshServiceReadiness` is accepted only from the
/// permit's own node and the remote host member does not propose it, so a
/// remotely placed replica whose running evidence lapses keeps reading
/// `ready` in its owner's view while its endpoint is withdrawn (by
/// `valid_until`). Only fresh evidence from the host changes that status,
/// and none arrives when the host stops reporting. This pins today's
/// behaviour so a fix has to change it on purpose.
#[test]
fn remote_replica_status_after_lapsed_evidence() {
    let (mut tx, object, owner, _) = fixture_with_hosts(&[HOST, SECOND], 1, None);
    attest(&mut tx, HOST);
    resource_reply(remote(
        &mut tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            object,
            generation: 1,
            images: Some(images()),
        },
    ));
    serve(&mut tx, object, true);
    let node = place_replica(&mut tx, object, 0);
    let work = dispatch(&tx, node, None).0.unwrap().work;
    start(&mut tx, work, true);
    let status = |tx: &MemoryTransaction| {
        shown(tx, owner, object)
            .observed
            .iter()
            .find(|row| row.permit_id == work.permit.id)
            .map(|row| row.state)
    };
    assert_eq!(status(&tx), Some(ReplicaState::Ready));
    let page = endpoints(&tx, object);
    assert_eq!(listed(&page), [(0, work.permit.id)]);
    maintenance::advance(&mut tx, page.items[0].valid_until).unwrap();
    assert!(endpoints(&tx, object).items.is_empty());
    assert_eq!(status(&tx), Some(ReplicaState::Ready));
}
