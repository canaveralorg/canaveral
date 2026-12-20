//! A planned, cooperative move of a stateless cluster VM (D116): a placement
//! hold drains the source host, the host stops its exact run, and the
//! leader's own reconciler releases the slot and places a fresh permit on
//! the other host. No loss, revocation or replacement receipt is involved,
//! and the drained host keeps no authority but stays usable afterwards.
use super::*;
use crate::{
    node_enrolment::control::renewal_replication_tests::four_failover_vm_voters,
    remote_placement::PlacementReconciler,
};
use canaveral_domain::testing::compute::{vm_spec, VmExecutionPlan};

/// One full pass of the leader's placement reconciler: every page of the
/// permanent scan, as one tick of `remote_placement::run` does.
pub(super) async fn reconcile(reconciler: &mut PlacementReconciler, store: &SqliteStore) {
    for _ in 0..64 {
        match reconciler.step(store, true, None, None).await {
            Ok(true) => continue,
            Ok(false) => return,
            Err(error) => panic!("placement pass failed: {error:?}"),
        }
    }
    panic!("placement scan did not end");
}

pub(super) async fn execution(
    store: &SqliteStore,
    controller: NodeActor,
    object: Object,
) -> PermanentExecution {
    let View::PermanentExecution(view) = read_settled(store, || Query {
        actor: Actor::Node(controller),
        at: now(),
        kind: QueryKind::PermanentExecution { object, replica: 0 },
    })
    .await
    .value
    else {
        panic!("missing VM execution view");
    };
    *view
}

/// What a host sees of its own slot.
pub(super) async fn host_view(
    store: &SqliteStore,
    host: SubjectId,
    object: Object,
) -> PermanentExecution {
    let View::PermanentExecution(view) = read_settled(store, || Query {
        actor: Actor::Node(host.actor()),
        at: now(),
        kind: QueryKind::PermanentExecution { object, replica: 0 },
    })
    .await
    .value
    else {
        panic!("missing host execution view");
    };
    *view
}

/// The enrolled daemon's committed contact report, which the cluster VM
/// planner needs to be recent. A report inside the minimum interval is
/// refused and the earlier one stays recent.
pub(super) async fn observe(store: &SqliteStore, host: SubjectId, inventory: &NodeInventory) {
    let View::HostContact(contact) = read_settled(store, || Query {
        actor: Actor::Internal,
        at: now(),
        kind: QueryKind::HostContact { node: host.actor() },
    })
    .await
    .value
    else {
        panic!("missing host contact");
    };
    let observed = settle(
        store,
        Command::V2(CommandV2 {
            actor: Actor::Node(host.actor()),
            at: now(),
            operation: None,
            if_match: None,
            mutation: Mutation::ObserveHost {
                node: host.actor(),
                received_at: now(),
                previous_revision: contact.map_or(0, |contact| contact.revision),
                inventory: inventory.clone(),
            },
        }),
    )
    .await;
    assert!(
        matches!(
            observed,
            Applied::Resource(_) | Applied::Empty | Applied::Rejected(ErrorCode::RateLimited)
        ),
        "{observed:?}"
    );
}

/// The committed admission the control endpoint makes for a granted VM
/// start. Returns the apply outcome so a test can see a refusal.
pub(super) async fn admit(
    store: &SqliteStore,
    work: PermanentWork,
    checkpoint: &Checkpoint,
    execution_generation: Uuid,
) -> (Applied, LeaseAdmission) {
    let host = SubjectId {
        installation_id: store.identity().installation_id,
        node_id: work.node().node_id,
        incarnation: work.node().incarnation,
    };
    let mut heartbeat = heartbeat_for(host, checkpoint);
    heartbeat.execution.target.workload = permanent_assignment(work.object, work.replica);
    heartbeat.execution.placement.generation = work.generation();
    heartbeat.execution.generation = execution_generation;
    let through = store.leader_barrier().await.unwrap().through;
    let roster = heartbeat.policy.roster;
    let admission = LeaseAdmission {
        binding: LeaseBinding::Vm,
        execution: ProtectedExecution {
            installation_id: host.installation_id,
            workload_id: heartbeat.execution.target.workload,
            node: host.actor(),
            generation: work.generation(),
            execution_generation,
            epoch: 1,
            boot_origin: heartbeat.request.origin.boot,
            supervisor_origin: heartbeat.request.origin.supervisor,
        },
        permit_id: work.permit.id,
        admission: LeasePosition {
            term: through.term,
            index: through.index,
            leader: through.leader,
        },
        required_revocation: through.index,
        roster: LeasePosition {
            term: roster.term,
            index: roster.index,
            leader: roster.leader,
        },
        voter_keys_digest: heartbeat.policy.voter_keys_digest,
    };
    let authority = store.leader_command_authority().await.unwrap();
    let command = Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation: Mutation::AdmitProtectedExecution { admission },
    });
    let receipt = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match store
                .propose_leader_command(authority, command.clone())
                .await
            {
                Err(canaveral_domain::StoreError::Unavailable) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                result => break result.unwrap(),
            }
        }
    })
    .await
    .expect("admission did not settle");
    let Outcome::V1(applied) = receipt.outcome;
    (applied, admission)
}

pub(super) fn stopped(work: PermanentWork, execution: ProtectedExecution) -> placement::VmStop {
    placement::VmStop {
        work,
        execution,
        report: ReplicaReport {
            permit_id: work.permit.id,
            replica: work.replica,
            generation: work.generation(),
            sequence: 2,
            exits: 1,
            restarts: 0,
            state: ReplicaState::Stopped,
            stop_evidence: Some(StopEvidence::ExitConfirmed),
        },
    }
}

impl VmClient {
    /// The host's offer poll, as `vm_sessions` makes it.
    pub(super) async fn offer(&self) -> Option<ClusterVmOffer> {
        let nonce = Uuid::new_v4();
        match self
            .exchange(placement::Request::VmOffers { nonce, after: None })
            .await
            .unwrap()
        {
            placement::Reply::VmOffers {
                nonce: echo,
                recipient,
                offer,
                ..
            } if echo == nonce && recipient == self.subject => offer.map(|offer| *offer),
            _ => panic!("unexpected offer reply"),
        }
    }

    pub(super) async fn running(
        &self,
        work: PermanentWork,
        execution: ProtectedExecution,
    ) -> Result<(), Failure> {
        let nonce = Uuid::new_v4();
        match self
            .exchange(placement::Request::ReportVmRunning {
                nonce,
                work,
                execution,
            })
            .await?
        {
            placement::Reply::VmRunning {
                nonce: echo,
                recipient,
                execution: reported,
                ..
            } if echo == nonce && recipient == self.subject && reported == execution => Ok(()),
            _ => panic!("unexpected running reply"),
        }
    }

    /// A terminal report through the protected stop gate, with the receipt
    /// kind control committed it under.
    pub(super) async fn terminal(
        &self,
        stop: &placement::VmStop,
    ) -> Result<Option<placement::VmTerminalReceipt>, Failure> {
        let nonce = Uuid::new_v4();
        match self
            .exchange(placement::Request::ReportVmStop {
                nonce,
                stop: Box::new(stop.clone()),
            })
            .await?
        {
            placement::Reply::VmStopped {
                nonce: echo,
                recipient,
                stop: reported,
                committed,
                ..
            } if echo == nonce && recipient == self.subject && *reported == *stop => Ok(committed),
            _ => panic!("unexpected stop reply"),
        }
    }
}

/// Creates the tenant and a failover-protected cluster VM managed
/// directly, through the operator's committed commands, without placing it:
/// the leader's reconciler chooses the host.
pub(super) async fn create_cluster_vm(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    host: SubjectId,
    object: Object,
    inventory: &NodeInventory,
) {
    let plan = VmExecutionPlan {
        object,
        owner: operator,
        controller,
        node: host.actor(),
        architecture: inventory.architecture.clone(),
        at: now(),
    };
    for command in plan.tenant() {
        let applied = settle(store, command).await;
        assert!(
            matches!(
                applied,
                Applied::Resource(_) | Applied::Rejected(ErrorCode::AlreadyExists)
            ),
            "{applied:?}"
        );
    }
    let operation = Uuid::new_v4();
    let created = settle(
        store,
        Command::V2(CommandV2 {
            actor: operator,
            at: now(),
            operation: Some(Operation {
                id: operation,
                fingerprint: Fingerprint::of(operation.as_bytes()),
            }),
            if_match: None,
            mutation: Mutation::CreateClusterVm {
                object,
                spec: Box::new(vm_spec(&inventory.architecture)),
                manager: PermanentManager::Direct,
            },
        }),
    )
    .await;
    assert!(matches!(created, Applied::Resource(_)), "{created:?}");
}

async fn hold(store: &SqliteStore, controller: NodeActor, host: SubjectId, draining: bool) {
    let held = control_command(
        store,
        controller,
        Mutation::SetPlacementHold {
            node: host.actor(),
            expected_revision: vm_host_revision(store, host).await,
            hold: PlacementHold {
                draining,
                fenced: false,
            },
        },
    )
    .await;
    assert!(matches!(held, Applied::Resource(_)), "{held:?}");
}

/// The receipt kind, for assertion messages.
fn receipt(result: &Result<Option<placement::VmTerminalReceipt>, Failure>) -> String {
    match result {
        Ok(Some(placement::VmTerminalReceipt::Terminal { .. })) => "terminal".into(),
        Ok(Some(placement::VmTerminalReceipt::Withdrawal { .. })) => "withdrawal".into(),
        Ok(Some(placement::VmTerminalReceipt::Revocation { .. })) => "revocation".into(),
        Ok(None) => "uncommitted".into(),
        Err(error) => format!("{error:?}"),
    }
}

pub(super) fn refused(result: Result<Option<placement::VmTerminalReceipt>, Failure>) {
    assert!(
        matches!(
            result,
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ),
        "{}",
        receipt(&result)
    );
}

pub(super) fn terminal(result: Result<Option<placement::VmTerminalReceipt>, Failure>) {
    assert_eq!(receipt(&result), "terminal");
}

/// A cooperative move, end to end, through the leader's own placement
/// reconciler and the hosts' protected placement endpoint: a placement hold
/// drains `h1`; control keeps the slot reserved and refuses to place or
/// release until `h1` reports the exact stop of its admitted run; then the
/// reconciler alone releases the slot and places a fresh permit on `h2` at
/// the same spec generation. Stale, wrong-run and replayed messages, a
/// reconciler restarted between steps and an early unassign change
/// nothing. The move records no loss, revocation or replacement receipt;
/// `h1` keeps no authority, is not suspected, and once undrained takes the
/// VM back the same way.
#[tokio::test]
async fn cooperative_drain_moves_a_cluster_vm_through_the_leader_reconciler() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        operator,
        checkpoint,
        subject: control,
        ..
    } = RenewalFixture::start_with_policy(
        CompactionOptions::default(),
        None,
        false,
        canaverald::LossBootstrap {
            lab_timing: false,
            failover: true,
        },
    )
    .await;
    assert!(store.enable_vm_dispatch().await.unwrap());
    let controller = control.actor();
    let endpoint = listener.local_addr().unwrap();
    let mut inventory = canaverald::inventory(directory.path(), false)
        .await
        .unwrap();
    inventory.platform = HostPlatform::Linux;
    let hosts =
        enrol_vm_hosts_with_inventory(&store, operator, &authority, inventory.clone(), 2).await;
    let mut clients = hosts.into_iter().map(|(key, issued)| VmClient {
        key,
        subject: issued.subject,
        state: MemberState::placement_fixture(endpoint, authority.certificate.clone(), issued)
            .with_placement_checkpoint(checkpoint.clone()),
    });
    let h1 = clients.next().unwrap();
    let h2 = clients.next().unwrap();
    for host in [&h1, &h2] {
        ensure_vm_capacity(&store, operator, host.subject).await;
    }
    // Only h1 has reported, so the first placement can only choose h1.
    observe(&store, h1.subject, &inventory).await;

    let object = host_vm(h1.subject, 7);
    create_cluster_vm(&store, operator, controller, h1.subject, object, &inventory).await;

    let lane = Arc::new(renewal::Lane::for_fixed_roster(&store).await.unwrap());
    let (stop_listener, server) =
        serve_renewal_listener(listener, store.clone(), directory.path().to_owned(), lane);

    // The leader's reconciler reserves h1, then grants it a permit.
    let mut reconciler = PlacementReconciler::new(controller);
    reconcile(&mut reconciler, &store).await;
    let view = execution(&store, controller, object).await;
    assert_eq!(view.protection, PermanentProtection::FailoverProtected);
    assert_eq!(view.reservation.unwrap().node, h1.subject.actor());
    assert_eq!(view.permit, None);
    reconcile(&mut reconciler, &store).await;
    let view = execution(&store, controller, object).await;
    let generation = view.resource.generation;
    let first_permit = view.permit.expect("no permit for h1");
    assert_eq!(first_permit.node, h1.subject.actor());
    assert_eq!(first_permit.generation, generation);
    assert_eq!(
        first_permit.protection,
        PermanentProtection::FailoverProtected
    );
    let first = PermanentWork {
        object,
        replica: 0,
        permit: first_permit,
    };
    let offer = h1.offer().await.expect("h1 was not offered its VM");
    assert_eq!(offer.work, first);
    assert_eq!(offer.replacement, None);
    assert_eq!(h2.offer().await, None);

    // h1 starts the run and reports it running.
    let first_run = Uuid::from_u128(0xc0_0001);
    let (applied, first_admission) = admit(&store, first, &checkpoint, first_run).await;
    assert_eq!(applied, Applied::Empty);
    h1.running(first, first_admission.execution).await.unwrap();
    // The permit already has its run: another run is refused as taken.
    assert_eq!(
        admit(&store, first, &checkpoint, Uuid::from_u128(0xc0_0002))
            .await
            .0,
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    for _ in 0..2 {
        reconcile(&mut reconciler, &store).await;
        let view = execution(&store, controller, object).await;
        assert_eq!(view.permit, Some(first_permit));
        assert!(host_view(&store, h1.subject, object).await.runnable);
    }

    // h2 reports in, then an internal placement hold drains h1.
    observe(&store, h2.subject, &inventory).await;
    hold(&store, controller, h1.subject, true).await;

    // h1's authority is withdrawn: it may no longer run or be offered the
    // slot, but it still holds the exact permit it must report a stop for.
    let drained = host_view(&store, h1.subject, object).await;
    assert!(!drained.runnable);
    assert_eq!(drained.permit, Some(first_permit));
    assert_eq!(h1.offer().await, None);
    assert_eq!(
        admit(&store, first, &checkpoint, Uuid::from_u128(0xc0_0002))
            .await
            .0,
        Applied::Rejected(ErrorCode::InvalidRequest)
    );

    // Until the exact stop arrives, no pass, fresh reconciler or early
    // command releases or moves the slot.
    for fresh in [false, true, false] {
        if fresh {
            reconciler = PlacementReconciler::new(controller);
        }
        reconcile(&mut reconciler, &store).await;
        let view = execution(&store, controller, object).await;
        assert_eq!(view.reservation.unwrap().node, h1.subject.actor());
        assert_eq!(view.permit, Some(first_permit));
        assert_eq!(
            admission_for_execution(&store, first_run).await,
            Some(first_admission)
        );
    }
    assert_eq!(
        unassign(&store, controller, h1.subject, first).await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    assert_eq!(
        control_command(
            &store,
            controller,
            Mutation::WithdrawUnadmittedVm { work: first }
        )
        .await,
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    assert_eq!(
        control_command(
            &store,
            controller,
            Mutation::AssignPermanent {
                object,
                replica: 0,
                generation,
                node: h2.subject.actor(),
                expected_revision: vm_host_revision(&store, h2.subject).await,
            },
        )
        .await,
        Applied::Rejected(ErrorCode::AssignmentAlreadyReserved)
    );
    assert_eq!(h2.offer().await, None);

    // Wrong hosts, runs, origins, revisions and evidence are refused at the
    // gate and leave the admission in place.
    let exact = stopped(first, first_admission.execution);
    let mut wrong_host = exact.clone();
    wrong_host.work.permit.node = h2.subject.actor();
    wrong_host.execution.node = h2.subject.actor();
    refused(h2.terminal(&exact).await);
    refused(h2.terminal(&wrong_host).await);
    let mut wrong_run = exact.clone();
    wrong_run.execution.execution_generation = Uuid::from_u128(0xc0_0003);
    let mut wrong_origin = exact.clone();
    wrong_origin.execution.supervisor_origin += 1;
    let mut wrong_revision = exact.clone();
    wrong_revision.work.permit.reservation_revision =
        Some(first_permit.reservation_revision.unwrap() + 1);
    let mut uncertain = exact.clone();
    uncertain.report.state = ReplicaState::Uncertain;
    for invalid in [wrong_run, wrong_origin, wrong_revision, uncertain] {
        refused(h1.terminal(&invalid).await);
    }
    assert_eq!(
        admission_for_execution(&store, first_run).await,
        Some(first_admission)
    );
    reconcile(&mut reconciler, &store).await;
    assert_eq!(
        execution(&store, controller, object).await.permit,
        Some(first_permit)
    );

    // The exact stop, twice at once: one terminal receipt, not a revocation
    // or a withdrawal.
    let (a, b) = tokio::join!(h1.terminal(&exact), h1.terminal(&exact));
    terminal(a);
    terminal(b);
    assert_eq!(admission_for_execution(&store, first_run).await, None);

    // The reconciler alone completes the move, one committed step per pass;
    // a reconciler restarted between steps continues from committed state.
    reconcile(&mut reconciler, &store).await;
    let released = execution(&store, controller, object).await;
    assert_eq!(released.reservation, None, "{released:?}");
    reconciler = PlacementReconciler::new(controller);
    reconcile(&mut reconciler, &store).await;
    let assigned = execution(&store, controller, object).await;
    assert_eq!(assigned.reservation.unwrap().node, h2.subject.actor());
    reconcile(&mut reconciler, &store).await;
    let moved = execution(&store, controller, object).await;
    let second_permit = moved.permit.expect("no permit for h2");
    assert_eq!(second_permit.node, h2.subject.actor());
    assert_ne!(second_permit.id, first_permit.id);
    assert_eq!(second_permit.generation, generation);
    assert_eq!(moved.resource.generation, generation);
    assert_eq!(
        second_permit.protection,
        PermanentProtection::FailoverProtected
    );
    let second = PermanentWork {
        object,
        replica: 0,
        permit: second_permit,
    };
    let offer = h2.offer().await.expect("h2 was not offered the moved VM");
    assert_eq!(offer.work, second);
    assert_eq!(offer.replacement, None);
    assert_eq!(h1.offer().await, None);

    // A fresh execution on h2.
    let second_run = Uuid::from_u128(0xc0_0004);
    let (applied, second_admission) = admit(&store, second, &checkpoint, second_run).await;
    assert_eq!(applied, Applied::Empty);
    h2.running(second, second_admission.execution)
        .await
        .unwrap();
    assert_ne!(first_run, second_run);
    assert_eq!(
        first_admission.execution.workload_id,
        second_admission.execution.workload_id
    );

    // h1 keeps nothing: its old permit, run and report can only replay.
    let applied = store.health().await.unwrap().last_applied;
    terminal(h1.terminal(&exact).await);
    assert_eq!(store.health().await.unwrap().last_applied, applied);
    let mut changed = exact.clone();
    changed.report.sequence += 1;
    refused(h1.terminal(&changed).await);
    assert!(h1.running(first, first_admission.execution).await.is_err());
    assert_eq!(
        admit(&store, first, &checkpoint, Uuid::from_u128(0xc0_0005))
            .await
            .0,
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    // h1 can no longer even read the slot it ran.
    assert!(matches!(
        store
            .read(Query {
                actor: Actor::Node(h1.subject.actor()),
                at: now(),
                kind: QueryKind::PermanentExecution { object, replica: 0 },
            })
            .await
            .unwrap(),
        Err(ErrorCode::PermanentReportAuthority)
    ));
    for _ in 0..2 {
        reconcile(&mut reconciler, &store).await;
        assert_eq!(
            execution(&store, controller, object).await.permit,
            Some(second_permit)
        );
    }
    assert_eq!(
        admission_for_execution(&store, second_run).await,
        Some(second_admission)
    );

    // No loss, revocation or replacement receipt; h1 is not suspected.
    assert_eq!(
        store
            .recorded_protected_host_loss(h1.subject.actor())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .stateless_replacement_receipt(first_run)
            .await
            .unwrap(),
        None
    );
    let (observations, _, _) = store.loss_detector_state().await.unwrap();
    assert!(observations
        .iter()
        .all(|host| host.node != h1.subject.actor()
            || !(host.liveness.suspect() || host.loss_recorded)));
    let source = fixture_node(&store, h1.subject.node_id).await;
    assert!(!source.cluster.placement.fenced);
    let snapshot = store.read_control_snapshot().await.unwrap().unwrap();
    assert!(snapshot.mesh_fences.revocations.is_empty());

    // Undrained, h1 takes the VM back the same way when h2 drains.
    hold(&store, controller, h1.subject, false).await;
    observe(&store, h1.subject, &inventory).await;
    hold(&store, controller, h2.subject, true).await;
    reconcile(&mut reconciler, &store).await;
    assert_eq!(
        execution(&store, controller, object).await.permit,
        Some(second_permit)
    );
    terminal(
        h2.terminal(&stopped(second, second_admission.execution))
            .await,
    );
    for _ in 0..3 {
        reconcile(&mut reconciler, &store).await;
    }
    let back = execution(&store, controller, object).await;
    let third_permit = back.permit.expect("no permit back on h1");
    assert_eq!(third_permit.node, h1.subject.actor());
    assert_eq!(third_permit.generation, generation);
    assert_ne!(third_permit.id, first_permit.id);
    let third = PermanentWork {
        object,
        replica: 0,
        permit: third_permit,
    };
    let (applied, _) = admit(&store, third, &checkpoint, Uuid::from_u128(0xc0_0006)).await;
    assert_eq!(applied, Applied::Empty);
    assert_eq!(
        store
            .recorded_protected_host_loss(h2.subject.actor())
            .await
            .unwrap(),
        None
    );

    stop_listener.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

/// Permit evidence this thread logs while the guard lives. Only the
/// `canaveral::vm_permit_evidence` target reaches the JSON writer, and the
/// subscriber is this test thread's default, not a global one.
fn capture_permit_evidence() -> (PermitEvidence, tracing::subscriber::DefaultGuard) {
    use tracing_subscriber::{filter::filter_fn, prelude::*};
    let evidence = PermitEvidence::default();
    let writer = evidence.clone();
    let layer = tracing_subscriber::fmt::layer()
        .json()
        .with_writer(move || writer.clone())
        .with_filter(filter_fn(|metadata| {
            metadata.target() == "canaveral::vm_permit_evidence"
        }));
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    (evidence, guard)
}

#[derive(Clone, Default)]
struct PermitEvidence(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for PermitEvidence {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl PermitEvidence {
    fn records(&self) -> Vec<serde_json::Value> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .inspect(|event| assert_eq!(event["target"], "canaveral::vm_permit_evidence"))
            .map(|event| event["fields"].clone())
            .collect()
    }
}

/// A strictly increasing CLOCK_BOOTTIME stand-in on one boot.
fn evidence_clock(boot: Uuid) -> impl Fn() -> Option<PlacementTime> + Send + Sync + 'static {
    let next = Arc::new(std::sync::atomic::AtomicU64::new(1_000));
    move || {
        Some(PlacementTime {
            boot,
            elapsed_nanos: next.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        })
    }
}

/// The permit record names exactly the permit the leader's proposal made,
/// with the proposal bracket on that leader's boot.
fn assert_permit_record(
    record: &serde_json::Value,
    object: Object,
    permit: ReportPermit,
    boot: Uuid,
) -> u64 {
    let number = |key: &str| record[key].as_str().unwrap().parse::<u64>().unwrap();
    assert_eq!(record["event"], "permit_committed");
    assert_eq!(
        record["workload"],
        permanent_assignment(object, 0).to_string()
    );
    assert_eq!(number("permit"), permit.id);
    assert_eq!(record["node"], permit.node.node_id.to_string());
    assert_eq!(number("incarnation"), permit.node.incarnation);
    assert_eq!(number("generation"), permit.generation);
    assert_eq!(record["boot"], boot.to_string());
    assert!(number("boot_ns") < number("committed_by_ns"), "{record}");
    record["index"].as_u64().unwrap()
}

/// Cuts every Raft link between voters inside `isolated` and the rest.
fn split(
    network: &canaveral_store::replication::MemoryNetwork,
    voters: &[TestVoter],
    isolated: &[usize],
) {
    for (i, a) in voters.iter().enumerate() {
        for (j, b) in voters.iter().enumerate() {
            if i != j {
                network.cut(
                    a.subject.node_id,
                    b.subject.node_id,
                    isolated.contains(&i) != isolated.contains(&j),
                );
            }
        }
    }
}

/// The committed terminal report the protected stop gate proposes for an
/// exact confirmed exit.
fn terminal_report(stop: &placement::VmStop) -> Command {
    let fingerprint =
        Fingerprint::of(&serde_json::to_vec(&("cooperative-move-stop", stop)).unwrap());
    let id =
        uuid::Builder::from_custom_bytes(fingerprint.bytes()[..16].try_into().unwrap()).into_uuid();
    Command::V2(CommandV2 {
        actor: Actor::Node(stop.work.node()),
        at: now(),
        if_match: None,
        operation: Some(Operation { id, fingerprint }),
        mutation: Mutation::ReportPermanent {
            object: stop.work.object,
            report: stop.report.clone(),
        },
    })
}

/// A cooperative move whose leader changes between its committed steps.
/// The first leader's reconciler places the VM on `h1`, `h1` is drained and
/// reports its exact stop, and that reconciler releases the slot. The
/// leader is then cut off before it assigns a destination: its reconciler
/// can neither read nor commit, and a successor's fresh reconciler places
/// the fresh permit on `h2` exactly once. A replayed stop and the old
/// permit's admission change nothing at the successor, the old leader
/// catches up to the same single placement and, as a follower, never acts.
#[tokio::test]
async fn cooperative_vm_move_survives_a_leader_change_between_its_steps() {
    let _cluster = CLUSTER.lock().await;
    let (voters, stores, network, operator) = four_failover_vm_voters().await;
    let old = elected(&voters, &stores, None).await;
    let store = &stores[old];
    tokio::time::timeout(DEADLINE, async {
        while !store.enable_vm_dispatch().await.unwrap_or(false) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the four voters did not certify cluster VM dispatch");
    let checkpoint = control_proof::current(store).await.unwrap();
    let controller = voters[old].subject.actor();
    let mut inventory = canaverald::inventory(voters[old].directory.path(), false)
        .await
        .unwrap();
    inventory.platform = HostPlatform::Linux;
    let hosts =
        enrol_vm_hosts_with_inventory(store, operator, &voters[0].ca, inventory.clone(), 2).await;
    let (h1, h2) = (hosts[0].1.subject, hosts[1].1.subject);
    for host in [h1, h2] {
        ensure_vm_capacity(store, operator, host).await;
    }
    observe(store, h1, &inventory).await;
    let object = host_vm(h1, 9);
    create_cluster_vm(store, operator, controller, h1, object, &inventory).await;

    let (evidence, _evidence) = capture_permit_evidence();
    let (old_boot, new_boot) = (Uuid::new_v4(), Uuid::new_v4());
    let mut first_leader =
        PlacementReconciler::new(controller).with_evidence_clock(evidence_clock(old_boot));
    reconcile(&mut first_leader, store).await;
    reconcile(&mut first_leader, store).await;
    let view = execution(store, controller, object).await;
    let generation = view.resource.generation;
    let first_permit = view.permit.expect("no permit for h1");
    assert_eq!(first_permit.node, h1.actor());
    let records = evidence.records();
    assert_eq!(records.len(), 1, "{records:?}");
    let first_index = assert_permit_record(&records[0], object, first_permit, old_boot);
    let first = PermanentWork {
        object,
        replica: 0,
        permit: first_permit,
    };
    let first_run = Uuid::from_u128(0xc1_0001);
    let (applied, first_admission) = admit(store, first, &checkpoint, first_run).await;
    assert_eq!(applied, Applied::Empty);

    observe(store, h2, &inventory).await;
    hold(store, controller, h1, true).await;
    reconcile(&mut first_leader, store).await;
    assert_eq!(
        execution(store, controller, object).await.permit,
        Some(first_permit)
    );
    let exact = stopped(first, first_admission.execution);
    let reported = settle(store, terminal_report(&exact)).await;
    assert!(matches!(reported, Applied::Recorded { .. }), "{reported:?}");
    assert_eq!(admission_for_execution(store, first_run).await, None);

    // The first leader releases the slot, then loses its majority before
    // it assigns a destination.
    reconcile(&mut first_leader, store).await;
    assert_eq!(execution(store, controller, object).await.reservation, None);
    let released = store.leader_barrier().await.unwrap().through.index;
    for replica in &stores {
        tokio::time::timeout(DEADLINE, async {
            while replica.health().await.unwrap().last_applied.unwrap() < released {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a voter did not apply the release before the cut");
    }
    split(&network, &voters, &[old]);
    let new = elected(&voters, &stores, Some(old)).await;
    assert_ne!(new, old);
    let successor = &stores[new];
    let stale = tokio::time::timeout(DEADLINE, first_leader.step(store, true, None, None)).await;
    // Without a majority its read barrier fails before any placement step.
    assert!(
        matches!(
            stale,
            Err(_) | Ok(Err(Failure::Api(ErrorCode::Unavailable)))
        ),
        "the isolated leader's reconciler acted: {stale:?}"
    );

    // The successor's fresh reconciler finishes the move at the same spec
    // generation.
    assert_eq!(evidence.records().len(), 1);
    let successor_controller = voters[new].subject.actor();
    let mut second_leader = PlacementReconciler::new(successor_controller)
        .with_evidence_clock(evidence_clock(new_boot));
    for _ in 0..2 {
        reconcile(&mut second_leader, successor).await;
    }
    let moved = execution(successor, successor_controller, object).await;
    let second_permit = moved.permit.expect("no permit for h2");
    assert_eq!(moved.reservation.unwrap().node, h2.actor());
    assert_eq!(second_permit.node, h2.actor());
    assert_eq!(second_permit.generation, generation);
    assert_ne!(second_permit.id, first_permit.id);
    // Only the successor's own proposal is claimed for the new permit.
    let records = evidence.records();
    assert_eq!(records.len(), 2, "{records:?}");
    let second_index = assert_permit_record(&records[1], object, second_permit, new_boot);
    assert!(first_index < second_index);
    let second = PermanentWork {
        object,
        replica: 0,
        permit: second_permit,
    };
    let second_run = Uuid::from_u128(0xc1_0002);
    let (applied, second_admission) = admit(successor, second, &checkpoint, second_run).await;
    assert_eq!(applied, Applied::Empty);

    // Stale messages at the successor: the replayed stop is answered with
    // the original receipt and changes nothing, and the old permit cannot
    // start another run.
    let Command::V2(replayed) = terminal_report(&exact);
    let View::Replay(recorded) = read_settled(successor, || Query {
        actor: replayed.actor,
        at: now(),
        kind: QueryKind::Replay(Box::new(replayed.clone())),
    })
    .await
    .value
    else {
        panic!("missing replay view");
    };
    assert_eq!(recorded, Some(Outcome::V1(reported.clone())));
    assert_eq!(settle(successor, terminal_report(&exact)).await, reported);
    let unchanged = execution(successor, successor_controller, object).await;
    assert_eq!(unchanged.permit, Some(second_permit));
    assert_eq!(unchanged.reservation, moved.reservation);
    assert_eq!(
        admit(successor, first, &checkpoint, Uuid::from_u128(0xc1_0003))
            .await
            .0,
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    for _ in 0..2 {
        reconcile(&mut second_leader, successor).await;
        assert_eq!(
            execution(successor, successor_controller, object)
                .await
                .permit,
            Some(second_permit)
        );
    }

    // Healed, the former leader applies the same single placement and, as a
    // follower, its reconciler makes no placement change.
    split(&network, &voters, &[]);
    let through = successor.leader_barrier().await.unwrap().through.index;
    tokio::time::timeout(2 * DEADLINE, async {
        while store.health().await.unwrap().last_applied.unwrap() < through {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the former leader did not catch up");
    if store.leader_command_authority().await.is_err() {
        let before = store.health().await.unwrap().last_applied;
        reconcile(&mut first_leader, store).await;
        assert_eq!(store.health().await.unwrap().last_applied, before);
    }
    for replica in &stores {
        assert_eq!(admission_for_execution(replica, first_run).await, None);
        assert_eq!(
            admission_for_execution(replica, second_run).await,
            Some(second_admission)
        );
        assert_eq!(
            replica
                .recorded_protected_host_loss(h1.actor())
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            replica
                .stateless_replacement_receipt(first_run)
                .await
                .unwrap(),
            None
        );
        let snapshot = replica.read_control_snapshot().await.unwrap().unwrap();
        assert!(snapshot.mesh_fences.revocations.is_empty());
    }
    let current = elected(&voters, &stores, None).await;
    let view = execution(&stores[current], voters[current].subject.actor(), object).await;
    assert_eq!(view.permit, Some(second_permit));
    assert_eq!(view.reservation.unwrap().node, h2.actor());
    // Later passes and the healed former leader claim no further commit.
    assert_eq!(evidence.records().len(), 2);
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
