use super::*;

fn transition(group: &Group, revision: Revision, remove_first: bool) -> MembershipIntent {
    MembershipIntent {
        operation_id: Uuid::from_u128(if remove_first { 33_401 } else { 33_402 }),
        expected_revision: revision,
        change: MembershipChange::Transition {
            voters: (usize::from(remove_first)..4)
                .map(|index| group.id(index))
                .collect(),
            departing: if remove_first {
                [(group.id(0), DepartingVoter::RetainLearner { keep_ca: true })].into()
            } else {
                BTreeMap::new()
            },
        },
    }
}

fn isolate(group: &Group, isolated: usize, cut: bool) {
    for index in (0..4).filter(|index| *index != isolated) {
        group.network.cut(group.id(isolated), group.id(index), cut);
        group.network.cut(group.id(index), group.id(isolated), cut);
    }
}

#[tokio::test(start_paused = true)]
async fn final_append_refuses_a_signed_seal_for_a_different_retiring_list() {
    use super::super::membership_seal::Cut;

    let group = Group::start_group(review_seed(562), 4, GateMode::Test, true).await;
    for (index, gate) in group.gates.iter().enumerate() {
        *gate.seal_key.lock().unwrap() = Some(control_fixture_keys()[index].clone());
    }
    let leader = group.node(0);
    let from = group.identities[0];
    let stable = leader.view().await.unwrap().committed.revision.unwrap();
    let intent = transition(&group, stable, true);
    let prepared = leader.prepare_membership(intent.clone()).await.unwrap();
    assert!(matches!(
        leader.apply_membership(intent.operation_id, stable).await,
        Err(MembershipError::CheckpointRequired(_))
    ));
    let joint = leader.view().await.unwrap().committed.revision.unwrap();
    group.applied(1, joint.index).await;

    let follower = group.node(1);
    let scopes = follower.applied_promise_scopes().await.unwrap();
    let [PromiseScope::Activation { activation, voters }, incoming] = scopes.as_slice() else {
        panic!("the follower must have applied the joint configuration");
    };
    assert_eq!(voters.len(), 4);
    let cut: Cut = serde_json::from_value(serde_json::json!({
        "installation": from.installation_id,
        "epoch": from.epoch,
        "revision": joint,
        "retiring": PromiseScope::Activation {
            activation: *activation,
            voters: vec![from],
        },
        "incoming": incoming,
    }))
    .unwrap();
    let signature = group.gates[0]
        .sign_membership_seal(&cut.message().unwrap())
        .unwrap();
    let authority = leader.leader_command_authority().await.unwrap();
    let seal = serde_json::from_value(serde_json::json!({
        "cut": cut,
        "term": authority.term,
        "signatures": BTreeMap::from([(from.node_id, signature)]),
    }))
    .unwrap();

    let operation = intent.operation_id;
    let (previous, target) = follower
        .database
        .run(move |handle| {
            let tx = &handle.connection;
            let membership: crate::raft::Membership =
                crate::database::raft_state(tx, crate::raft::MEMBERSHIP)?.unwrap();
            let (step, target) =
                super::super::control::next_config(&membership, &intent.change, from).unwrap();
            assert_eq!(step, MembershipStep::Final);
            Ok((crate::raft::durable_tail(tx)?.unwrap(), target))
        })
        .await
        .unwrap();
    let final_entry = crate::raft::Entry {
        log_id: crate::raft::LogId::new(*previous.committed_leader_id(), previous.index + 1),
        payload: crate::raft::Payload::Control(
            target,
            MembershipEffect {
                operation_id: operation,
                intent_position: prepared,
                previous: joint,
                step: MembershipStep::Final,
                domain_effect: None,
                lease_seal: Some(Box::new(seal)),
                seal_required: false,
            },
        ),
    };
    let request = Request::Append(
        AppendEntriesRequest {
            vote: Vote::new_committed(authority.term, from.node_id),
            prev_log_id: Some(previous),
            entries: vec![final_entry],
            leader_commit: None,
        },
        false,
    );
    let lane = follower.replication.as_ref().unwrap();
    let response = lane.dispatch(from, request, &mut None).await.unwrap();
    match response {
        Response::Deferred => {}
        Response::Append(..) => {
            panic!("accepted a final entry sealed for a different retiring list")
        }
        _ => panic!("expected the follower to defer the final entry at admission"),
    }
    assert_eq!(
        follower.raft.metrics().borrow_watched().last_log_index,
        Some(previous.index)
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn joint_seal_drains_resumes_and_preserves_a_recreated_list() {
    let group = Group::start_group(review_seed(558), 4, GateMode::Test, true).await;
    for (index, gate) in group.gates.iter().enumerate() {
        loss_clock(gate, 328 + index as u128, 10);
        *gate.promise_timing.lock().unwrap() = Some(LossTiming {
            slow_host_ppm: 1_000_000,
            fast_controller_ppm: 1_000_000,
            stop_host_ns: 2,
            lost_host_ns: 1,
            initiation_real_ns: 0,
            controller_error_ns: 0,
            minimum_wait_ns: 0,
        });
    }
    let leader = group.node(0);
    let original = leader.view().await.unwrap().committed.revision.unwrap();
    leader.pin_renewal_roster(original).await.unwrap();
    let old = leader.applied_promise_scopes().await.unwrap().remove(0);
    let promise = PromiseRequest {
        execution: None,
        target: LossSubject {
            node_id: Uuid::from_u128(33_420),
            incarnation: 1,
        },
        scope: old.clone(),
        challenge: Uuid::from_u128(33_421),
        sent: RenewalInstant {
            origin: Uuid::from_u128(33_422),
            elapsed_nanos: 4,
        },
        duration_nanos: 5,
    };
    for index in [1, 2] {
        // Pre-D114 rows remain readable and drain under D113's same clock rules.
        let mut legacy = promise.clone();
        legacy.scope =
            PromiseScope::from_configuration(&leader.view().await.unwrap().committed, 0).unwrap();
        assert_eq!(
            group
                .node(index)
                .reserve_legacy_promise_fixture(legacy.clone())
                .await
                .unwrap(),
            Some(legacy)
        );
    }
    for (index, gate) in group.gates.iter().enumerate() {
        *gate.seal_key.lock().unwrap() = Some(control_fixture_keys()[index].clone());
        gate.postpone_campaign.store(index > 1, Ordering::Release);
    }
    let intent = transition(&group, original, true);
    leader.prepare_membership(intent.clone()).await.unwrap();
    let Err(MembershipError::CheckpointRequired(position)) =
        leader.apply_membership(intent.operation_id, original).await
    else {
        panic!("joint commit should require an archived checkpoint");
    };
    archive_test_checkpoint(leader, position).await.unwrap();
    while let Some(position) =
        super::super::archive::missing_checkpoint(&leader.read_control_state().await.unwrap())
    {
        archive_test_checkpoint(leader, position).await.unwrap();
    }
    let joint = leader.view().await.unwrap().committed.revision.unwrap();
    for index in 0..4 {
        group.applied(index, joint.index).await;
    }
    let joint_scopes = leader.applied_promise_scopes().await.unwrap();
    assert_eq!(joint_scopes[0], old);
    assert_eq!(
        leader.apply_membership(intent.operation_id, joint).await,
        Err(MembershipError::InProgress)
    );
    assert_eq!(
        leader
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap(),
        None
    );

    let image = snapshot::build(&leader.database).await.unwrap();
    snapshot::install(&leader.database, image.meta, image.snapshot)
        .await
        .unwrap();
    assert_eq!(leader.applied_promise_scopes().await.unwrap(), joint_scopes);
    assert_eq!(
        leader
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap(),
        None
    );

    isolate(&group, 0, true);
    assert_eq!(group.leader(0).await, 1);
    let successor = group.node(1);
    assert_eq!(
        successor.apply_membership(intent.operation_id, joint).await,
        Err(MembershipError::InProgress)
    );
    for index in [1, 2] {
        loss_clock(&group.gates[index], 328 + index as u128, 30);
    }
    let completed = successor
        .apply_membership(intent.operation_id, joint)
        .await
        .unwrap();
    for index in 1..4 {
        group.applied(index, completed.position.index).await;
    }
    assert_eq!(
        successor.applied_promise_scopes().await.unwrap(),
        vec![joint_scopes[1].clone()]
    );
    archive_test_checkpoint(successor, completed.position)
        .await
        .unwrap();

    // Reconnect the original leader as a learner and elect another voter in
    // the final view before proposing the return to the original voter list.
    isolate(&group, 0, false);
    group.applied(0, completed.position.index).await;
    group.gates[2]
        .postpone_campaign
        .store(false, Ordering::Release);
    isolate(&group, 1, true);
    assert_eq!(group.leader(1).await, 2);
    isolate(&group, 1, false);
    let successor = group.node(2);
    let stable = successor.view().await.unwrap().committed.revision.unwrap();
    let restored = commit_test_membership(successor, transition(&group, stable, false)).await;
    group.applied(0, restored.position.index).await;
    let recreated = group
        .node(0)
        .applied_promise_scopes()
        .await
        .unwrap()
        .remove(0);
    assert_eq!(recreated.voters(), old.voters());
    assert_ne!(recreated, old);
    assert_eq!(
        group
            .node(0)
            .reserve_legacy_promise_fixture(promise.clone())
            .await
            .unwrap(),
        None
    );
    let fresh = PromiseRequest {
        scope: recreated,
        ..promise
    };
    assert_eq!(
        group
            .node(0)
            .reserve_legacy_promise_fixture(fresh.clone())
            .await
            .unwrap(),
        Some(fresh)
    );
    group.close().await;
}

pub(super) fn roster_digest(sets: &[BTreeSet<Uuid>], group: &Group) -> [u8; 32] {
    let mut bytes = if sets.len() == 1 {
        b"canaveral/renewal/voter-keys/v1\0".to_vec()
    } else {
        let mut bytes = b"canaveral/renewal/joint-voter-keys/v1\0".to_vec();
        for set in sets {
            bytes.extend_from_slice(&(set.len() as u64).to_be_bytes());
            for id in set {
                bytes.extend_from_slice(id.as_bytes());
            }
        }
        bytes
    };
    for id in sets.iter().flatten().copied().collect::<BTreeSet<_>>() {
        let index = group
            .identities
            .iter()
            .position(|peer| peer.node_id == id)
            .unwrap();
        let key = rcgen::KeyPair::try_from(control_fixture_keys()[index].as_slice()).unwrap();
        let sec1 = key.public_key_raw();
        bytes.extend_from_slice(id.as_bytes());
        bytes.extend_from_slice(&(sec1.len() as u64).to_be_bytes());
        bytes.extend_from_slice(sec1);
    }
    canaveral_domain::Fingerprint::of(&bytes).bytes()
}

#[tokio::test(start_paused = true)]
async fn joint_renewal_proves_its_own_roster_and_keeps_the_placement_admission() {
    use canaveral_domain::{testing::ProtectedSequence, Applied, LeasePosition};
    let group = Group::start_config(review_seed(559), 4, 3, GateMode::Test, true).await;
    let store = group.node(0);
    let old = store.view().await.unwrap().committed;
    let revision = old.revision.unwrap();
    let vm = crate::tests::placed_vm(store, 41).await;
    let mut sequence = ProtectedSequence::new(
        store.identity().installation_id,
        &vm,
        Uuid::from_u128(33_430),
        LeasePosition {
            term: revision.term,
            index: revision.index,
            leader: revision.leader,
        },
    );
    sequence.admission.voter_keys_digest = roster_digest(&old.voter_sets, &group);
    sequence.renewal.voter_keys_digest = sequence.admission.voter_keys_digest;
    assert_eq!(
        store
            .propose(sequence.admit(10, Uuid::from_u128(33_431)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    for (index, gate) in group.gates.iter().enumerate() {
        *gate.seal_key.lock().unwrap() = Some(control_fixture_keys()[index].clone());
        loss_clock(gate, 425 + index as u128, 10);
        gate.renewal_clock_step.store(1, Ordering::Release);
    }
    let old_authority = store.leader_command_authority().await.unwrap();
    let old_request = sequence.renew(10, Uuid::from_u128(33_432));
    let old_receipt = store
        .propose_leader_command(old_authority, old_request.clone())
        .await
        .unwrap();
    assert_eq!(old_receipt.outcome, Applied::Empty.into());
    let intent = MembershipIntent {
        operation_id: Uuid::from_u128(33_433),
        expected_revision: revision,
        change: MembershipChange::Transition {
            voters: [group.id(1), group.id(2), group.id(3)].into(),
            departing: [(group.id(0), DepartingVoter::Remove)].into(),
        },
    };
    store.prepare_membership(intent.clone()).await.unwrap();
    assert!(matches!(
        store.apply_membership(intent.operation_id, revision).await,
        Err(MembershipError::CheckpointRequired(_))
    ));
    let joint = store.view().await.unwrap().committed;
    let revision = joint.revision.unwrap();
    for index in 0..4 {
        group.applied(index, revision.index).await;
    }
    let authority = store.leader_command_authority().await.unwrap();
    assert_eq!(
        store.renewal_leader_hint().await.unwrap(),
        group.identities[0]
    );
    assert_eq!(
        store
            .read_renewal_admission(authority, sequence.execution_generation())
            .await
            .unwrap(),
        Some(sequence.admission)
    );
    let lane = store.replication.as_ref().unwrap();
    for (term, membership) in [
        (authority.term + 1, revision),
        (authority.term, old_authority.membership),
    ] {
        assert!(matches!(
            lane.rpc(
                &group.peer(3),
                Request::RenewalRound { term, membership },
                RPC_TIMEOUT
            )
            .await
            .unwrap(),
            Response::Deferred
        ));
    }
    assert!(store.sign_renewal(&old_receipt, |_, _| ()).await.is_err());
    assert!(store
        .propose_leader_command(authority, old_request)
        .await
        .is_err());
    sequence.renewal.roster = LeasePosition {
        term: revision.term,
        index: revision.index,
        leader: revision.leader,
    };
    sequence.renewal.challenge += 1;
    sequence.renewal.sent_nanos += 1;
    let spoof = sequence.renew(10, Uuid::from_u128(33_434));
    assert_ne!(
        store
            .propose_leader_command(authority, spoof)
            .await
            .unwrap()
            .outcome,
        Applied::Empty.into()
    );
    sequence.renewal.voter_keys_digest = roster_digest(&joint.voter_sets, &group);
    let command = sequence.renew(10, Uuid::from_u128(33_435));
    let applied = store
        .propose_leader_command(authority, command.clone())
        .await
        .unwrap();
    assert_eq!(applied.outcome, Applied::Empty.into());
    let expected = command.clone();
    store
        .sign_renewal(&applied, move |evidence, committed| {
            assert_eq!(evidence.membership, revision);
            assert_eq!(committed, &expected);
        })
        .await
        .unwrap();
    let replayed = store
        .propose_leader_command(authority, command.clone())
        .await
        .unwrap();
    assert_eq!(replayed.applied, applied.applied);
    // The replacement voter can lead under the same joint cut. It must
    // commit a renewal in its own term and collect both fresh majorities.
    for index in [1, 2] {
        group.gates[index]
            .postpone_campaign
            .store(true, Ordering::Release);
    }
    isolate(&group, 0, true);
    assert_eq!(group.leader(0).await, 3);
    let successor = group.node(3);
    let new_authority = successor.leader_command_authority().await.unwrap();
    assert_eq!(
        successor.renewal_leader_hint().await.unwrap(),
        group.identities[3]
    );
    assert_eq!(
        successor
            .read_renewal_admission(new_authority, sequence.execution_generation())
            .await
            .unwrap(),
        Some(sequence.admission)
    );
    assert!(successor.sign_renewal(&applied, |_, _| ()).await.is_err());
    sequence.renewal.challenge += 1;
    sequence.renewal.sent_nanos += 1;
    let Command::V2(mut body) = sequence.renew(10, Uuid::from_u128(33_436));
    let canaveral_domain::Mutation::RenewProtectedExecution {
        committing_term, ..
    } = &mut body.mutation
    else {
        unreachable!()
    };
    *committing_term = new_authority.term;
    let accepted = successor
        .propose_leader_command(new_authority, Command::V2(body))
        .await
        .unwrap();
    assert_eq!(accepted.outcome, Applied::Empty.into());
    successor.sign_renewal(&accepted, |_, _| ()).await.unwrap();
    apply_test_membership(successor, intent.operation_id, revision)
        .await
        .unwrap();
    assert!(successor.sign_renewal(&accepted, |_, _| ()).await.is_err());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn joint_loss_waits_for_both_lists_after_installation() {
    for (seed, one_list) in [(560, 1), (561, 3)] {
        let group = Group::start_config(review_seed(seed), 4, 3, GateMode::Test, true).await;
        let leader = group.node(0);
        let original = leader.view().await.unwrap().committed.revision.unwrap();
        let subject = LossSubject {
            node_id: Uuid::from_u128(33_452),
            incarnation: 2,
        };
        for (index, gate) in group.gates.iter().enumerate() {
            *gate.seal_key.lock().unwrap() = Some(control_fixture_keys()[index].clone());
            *gate.loss_subject.lock().unwrap() = Some(subject);
            gate.record_loss_evidence.store(true, Ordering::Release);
            loss_clock(gate, 528 + index as u128, 10);
        }
        *group.gates[0].loss_bounds.lock().unwrap() = Some([Some(8), Some(10), None]);
        let intent = MembershipIntent {
            operation_id: Uuid::from_u128(33_453),
            expected_revision: original,
            change: MembershipChange::Transition {
                voters: [group.id(0), group.id(2), group.id(3)].into(),
                departing: [(group.id(1), DepartingVoter::Remove)].into(),
            },
        };
        leader.prepare_membership(intent.clone()).await.unwrap();
        assert!(matches!(
            leader.apply_membership(intent.operation_id, original).await,
            Err(MembershipError::CheckpointRequired(_))
        ));
        let authority = leader.leader_command_authority().await.unwrap();
        for index in 0..4 {
            group.applied(index, authority.membership.index).await;
        }
        let command = leader_test_command();
        assert!(leader
            .propose_leader_command(authority, command.clone())
            .await
            .is_err());
        assert_eq!(leader.oldest_historical_loss_pin().await.unwrap(), None);
        loss_clock(&group.gates[0], 528, 20);
        for index in [2, 4 - one_list] {
            hold_loss(group.node(index), true).await;
        }
        let unblock = async {
            let index = tokio::time::timeout(TEST_TIMEOUT, async {
                let mut poll = tokio::time::interval(Duration::from_millis(5));
                loop {
                    poll.tick().await;
                    if let Some(index) = group
                        .node(one_list)
                        .oldest_historical_loss_pin()
                        .await
                        .unwrap()
                    {
                        break index;
                    }
                }
            })
            .await
            .unwrap();
            assert!(leader.health().await.unwrap().last_applied < Some(index));
            assert!(leader
                .lookup_loss_outcome(command.clone())
                .await
                .unwrap()
                .is_none());
            hold_loss(group.node(2), false).await;
            index
        };
        let (receipt, index) = tokio::join!(
            leader.propose_leader_command(authority, command.clone()),
            unblock
        );
        let receipt = receipt.unwrap();
        assert_eq!(receipt.applied.index, index);
        assert_eq!(
            leader.lookup_loss_outcome(command).await.unwrap(),
            Some(receipt.outcome)
        );
        group.close().await;
    }
}
