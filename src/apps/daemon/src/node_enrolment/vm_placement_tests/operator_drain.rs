//! A planned move of a failover-protected cluster VM (D116) that an
//! operator starts with the public drain command, `SetNodeDraining`
//! (`PUT /nodes/{nodeId}/placement`), on a four-voter roster. The operator's
//! credential command is sent to a follower voter, which relays it to the
//! leader only behind the committed VM dispatch gate. The source host then
//! reports its exact stop over mutual TLS, and the leader's own reconciler
//! places a fresh permit on the other host at the same spec generation.
//!
//! The cooperative move tests in `cooperative_move` drive the same move with
//! the internal control-node `SetPlacementHold`.
use super::cooperative_move::{
    admit, create_cluster_vm, execution, host_view, observe, reconcile, refused, stopped, terminal,
};
use super::*;
use crate::{
    node_enrolment::control::renewal_replication_tests::four_failover_vm_voters,
    remote_placement::PlacementReconciler,
};

/// The command the API builds for `PUT /nodes/{nodeId}/placement`: the
/// operator's credential, the node version as `If-Match` and the
/// `Operation-Id`.
fn operator_drain(operator: Actor, host: SubjectId, version: Version, operation: Uuid) -> Command {
    Command::V2(CommandV2 {
        actor: operator,
        at: now(),
        operation: Some(Operation {
            id: operation,
            fingerprint: Fingerprint::of(operation.as_bytes()),
        }),
        if_match: Some(version),
        mutation: Mutation::SetNodeDraining {
            node: host.actor(),
            draining: true,
        },
    })
}

/// Serves the protected placement endpoint on every voter. Hosts must be
/// enrolled first: a listener's first TLS snapshot must already include
/// them.
async fn serve_voters(
    voters: &mut [TestVoter],
    stores: &[Arc<SqliteStore>],
) -> (Vec<VmListener>, Vec<SocketAddr>) {
    let mut listeners = Vec::new();
    let mut addresses = Vec::new();
    for (store, voter) in stores.iter().zip(voters.iter_mut()) {
        let lane = Arc::new(renewal::Lane::for_fixed_roster(store).await.unwrap());
        let listener = voter.listener.take().unwrap();
        addresses.push(listener.local_addr().unwrap());
        listeners.push(serve_renewal_listener(
            listener,
            store.clone(),
            voter.directory.path().to_owned(),
            lane,
        ));
    }
    (listeners, addresses)
}

/// An operator drains a protected VM host through a follower voter. Before
/// the committed VM dispatch gate the follower relays nothing and the node
/// is unchanged. With the gate active the follower routes the command to
/// the leader, which commits it once; a retry replays it. The leader's
/// reconciler keeps the slot on the drained host, and offers nothing to the
/// destination, until the host's exact stop arrives over mutual TLS. Then
/// it alone releases the slot and places a fresh permit on the other host at
/// the same spec generation, which that host is offered and runs. No loss,
/// revocation or replacement receipt is recorded.
#[tokio::test]
async fn operator_drain_on_a_follower_moves_a_protected_vm_through_the_leader_reconciler() {
    let _cluster = CLUSTER.lock().await;
    let (mut voters, stores, _network, operator) = four_failover_vm_voters().await;
    let leader = elected(&voters, &stores, None).await;
    let follower = (leader + 1) % voters.len();
    let store = &stores[leader];
    let controller = voters[leader].subject.actor();
    let checkpoint = control_proof::current(store).await.unwrap();
    assert!(checkpoint.voter_sets.iter().all(|set| set.len() == 4));
    let mut inventory = canaverald::inventory(voters[leader].directory.path(), false)
        .await
        .unwrap();
    inventory.platform = HostPlatform::Linux;
    let mut hosts =
        enrol_vm_hosts_with_inventory(store, operator, &voters[0].ca, inventory.clone(), 2)
            .await
            .into_iter();
    let (h1_key, h1_issued) = hosts.next().unwrap();
    let (h2_key, h2_issued) = hosts.next().unwrap();
    let (h1_subject, h2_subject) = (h1_issued.subject, h2_issued.subject);
    for host in [h1_subject, h2_subject] {
        ensure_vm_capacity(store, operator, host).await;
    }

    // Before the gate, the follower relays no operator drain: the
    // installation answers unavailable and the node is unchanged.
    assert!(!stores[follower].vm_dispatch_enabled().await.unwrap());
    let before = fixture_node(store, h1_subject.node_id).await;
    assert!(!before.cluster.placement.draining);
    assert_eq!(
        stores[follower]
            .propose(operator_drain(
                operator,
                h1_subject,
                before.version,
                Uuid::new_v4()
            ))
            .await,
        Err(canaveral_domain::StoreError::Unavailable)
    );
    let unchanged = fixture_node(store, h1_subject.node_id).await;
    assert_eq!(unchanged.version, before.version);
    assert!(!unchanged.cluster.placement.draining);

    // The leader certifies the four voters; the follower applies the gate.
    tokio::time::timeout(DEADLINE, async {
        while !store.enable_vm_dispatch().await.unwrap_or(false) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the four voters did not certify cluster VM dispatch");
    tokio::time::timeout(DEADLINE, async {
        while !stores[follower]
            .vm_dispatch_enabled()
            .await
            .unwrap_or(false)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the follower did not apply the VM dispatch gate");

    let (listeners, addresses) = serve_voters(&mut voters, &stores).await;
    for (key, issued) in [(&h1_key, &h1_issued), (&h2_key, &h2_issued)] {
        drop(
            connect_heartbeat(
                addresses[leader],
                &voters[leader].ca.certificate,
                (key, issued),
            )
            .await,
        );
    }
    let h1 = VmClient {
        key: h1_key,
        subject: h1_subject,
        state: MemberState::vm_lab(addresses[leader], h1_issued, &checkpoint),
    };
    let h2 = VmClient {
        key: h2_key,
        subject: h2_subject,
        state: MemberState::vm_lab(addresses[leader], h2_issued, &checkpoint),
    };

    // Only h1 has reported, so the leader's reconciler places the VM on h1.
    observe(store, h1.subject, &inventory).await;
    let object = host_vm(h1.subject, 11);
    create_cluster_vm(store, operator, controller, h1.subject, object, &inventory).await;
    let mut reconciler = PlacementReconciler::new(controller);
    reconcile(&mut reconciler, store).await;
    reconcile(&mut reconciler, store).await;
    let view = execution(store, controller, object).await;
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
    assert_eq!(
        h1.offer().await.expect("h1 was not offered its VM").work,
        first
    );
    let first_run = Uuid::from_u128(0xc2_0001);
    let (applied, first_admission) = admit(store, first, &checkpoint, first_run).await;
    assert_eq!(applied, Applied::Empty);
    h1.running(first, first_admission.execution).await.unwrap();

    // h2 reports in, then the operator drains h1 through the follower.
    observe(store, h2.subject, &inventory).await;
    assert!(stores[follower].leader_command_authority().await.is_err());
    let source = fixture_node(&stores[follower], h1.subject.node_id).await;
    let operation = Uuid::new_v4();
    let drain = operator_drain(operator, h1.subject, source.version, operation);
    let drained = settle(&stores[follower], drain.clone()).await;
    let Applied::Resource(Resource::Node(node)) = &drained else {
        panic!("the drain did not return the node: {drained:?}");
    };
    assert_eq!(node.id, h1.subject.node_id);
    assert!(node.cluster.placement.draining);
    assert!(!node.cluster.placement.fenced);
    assert_eq!(node.version, source.version + 1);
    // The leader committed it; a retry through the follower replays the
    // same outcome and changes nothing.
    let committed = fixture_node(store, h1.subject.node_id).await;
    assert!(committed.cluster.placement.draining);
    assert_eq!(committed.version, node.version);
    assert_eq!(settle(&stores[follower], drain).await, drained);
    let replayed = fixture_node(store, h1.subject.node_id).await;
    assert_eq!(replayed.version, committed.version);
    assert_eq!(replayed.cluster.placement, committed.cluster.placement);

    // h1 may no longer run or be offered the slot but still holds the
    // permit it must report a stop for. No pass of the reconciler, fresh
    // or not, moves the slot before that stop, and h2 is offered nothing.
    let host = host_view(store, h1.subject, object).await;
    assert!(!host.runnable);
    assert_eq!(host.permit, Some(first_permit));
    assert_eq!(h1.offer().await, None);
    for fresh in [false, true, false] {
        if fresh {
            reconciler = PlacementReconciler::new(controller);
        }
        reconcile(&mut reconciler, store).await;
        let view = execution(store, controller, object).await;
        assert_eq!(view.reservation.unwrap().node, h1.subject.actor());
        assert_eq!(view.permit, Some(first_permit));
        assert_eq!(view.resource.generation, generation);
        assert_eq!(h2.offer().await, None);
        assert_eq!(
            admission_for_execution(store, first_run).await,
            Some(first_admission)
        );
    }

    // The destination cannot report the source's stop; h1's exact stop over
    // mutual TLS commits one terminal receipt.
    let exact = stopped(first, first_admission.execution);
    refused(h2.terminal(&exact).await);
    terminal(h1.terminal(&exact).await);
    assert_eq!(admission_for_execution(store, first_run).await, None);

    // The leader's reconciler alone completes the move, one committed step
    // per pass, and the destination is offered nothing until its permit.
    reconcile(&mut reconciler, store).await;
    let released = execution(store, controller, object).await;
    assert_eq!(released.reservation, None, "{released:?}");
    // Only the stopped permit record of h1 is left until the grant.
    assert!(released.permit.is_none_or(|permit| permit == first_permit));
    assert_eq!(h2.offer().await, None);
    reconcile(&mut reconciler, store).await;
    let assigned = execution(store, controller, object).await;
    assert_eq!(assigned.reservation.unwrap().node, h2.subject.actor());
    assert!(assigned.permit.is_none_or(|permit| permit == first_permit));
    assert_eq!(h2.offer().await, None);
    reconcile(&mut reconciler, store).await;
    let moved = execution(store, controller, object).await;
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
    let second_run = Uuid::from_u128(0xc2_0002);
    let (applied, second_admission) = admit(store, second, &checkpoint, second_run).await;
    assert_eq!(applied, Applied::Empty);
    h2.running(second, second_admission.execution)
        .await
        .unwrap();
    assert_eq!(
        first_admission.execution.workload_id,
        second_admission.execution.workload_id
    );

    // Every voter applies the same single placement, with no loss,
    // revocation or replacement receipt, and h1 stays drained, not fenced.
    let through = store.leader_barrier().await.unwrap().through.index;
    for replica in &stores {
        tokio::time::timeout(DEADLINE, async {
            while replica.health().await.unwrap().last_applied.unwrap() < through {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a voter did not apply the move");
        assert_eq!(admission_for_execution(replica, first_run).await, None);
        assert_eq!(
            admission_for_execution(replica, second_run).await,
            Some(second_admission)
        );
        assert_eq!(
            replica
                .recorded_protected_host_loss(h1.subject.actor())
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
    let source = fixture_node(store, h1.subject.node_id).await;
    assert!(source.cluster.placement.draining);
    assert!(!source.cluster.placement.fenced);

    stop_four_voter_lab(listeners, stores).await;
}
