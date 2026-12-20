use super::{
    loss_inventory::{placed_group, refused, timing},
    mesh_fencing::enrol_host,
    *,
};
use crate::{
    raft::{self, Backend, Payload},
    records::Rows,
    replication::maintenance::{activate, apply, unresolved_loss, ActivationRequest, OfferRequest},
};
use canaveral_domain::testing::ProtectedSequence;
use canaveral_domain::{
    persistence::{Record, RecordKey, Transaction},
    Actor, Applied, Collection, CommandV2, ErrorCode, Mutation, NodeActor, NodeState, Object,
    Resource, Subject, LEASE_DURATION_NS, MAX_MAINTENANCE_DURATION_NS,
};
use MaintenanceAcknowledgementError as AckError;

pub(super) async fn fixture() -> (
    Group,
    LeaderCommandAuthority,
    MaintenanceProposal,
    Vec<Uuid>,
) {
    let (group, authority, proposal, [first, second]) = protected_fixture().await;
    (
        group,
        authority,
        proposal,
        vec![first.execution_generation(), second.execution_generation()],
    )
}

/// The renewed fixture with both protected executions on the first host,
/// which is also the classified loss subject.
async fn protected_fixture() -> (
    Group,
    LeaderCommandAuthority,
    MaintenanceProposal,
    [ProtectedSequence; 2],
) {
    let (group, authority, first, second, _) = placed_group().await;
    let leader = group.node(0);
    let other = enrol_host(leader, 83, 1, "maintenance-host-key").await;
    for (number, run) in [(60101, first), (60102, second)] {
        let receipt = leader
            .propose_leader_command(authority, run.renew(10, Uuid::from_u128(number)))
            .await
            .unwrap();
        assert_eq!(receipt.outcome, Applied::Empty.into());
    }
    let through = leader.health().await.unwrap().last_applied.unwrap();
    for index in 1..3 {
        group.applied(index, through).await;
    }
    (
        group,
        authority,
        MaintenanceProposal {
            hosts: vec![
                MaintenanceHostRequests {
                    host: first.admission.execution.node,
                    challenges: vec![Uuid::from_u128(61001), Uuid::from_u128(61002)],
                },
                MaintenanceHostRequests {
                    host: other,
                    challenges: vec![Uuid::from_u128(61003)],
                },
            ],
            duration_ns: 2 * LEASE_DURATION_NS,
        },
        [first, second],
    )
}

async fn grants(
    store: &SqliteStore,
    generations: &[Uuid],
) -> Vec<(LogPosition, canaveral_domain::LeaseRenewal, u64)> {
    let generations = generations.to_vec();
    store
        .database
        .run(move |handle| {
            generations
                .into_iter()
                .map(|id| Ok(renewal::protected_grant(&handle.connection, id)?.unwrap()))
                .collect()
        })
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn legacy_voter_blocks_offer_submission_before_append() {
    let (group, authority, proposal, _) = fixture().await;
    let leader = group.node(0);
    group.network.set_legacy_vm_peer(group.id(2), true);
    assert!(!leader.enable_vm_dispatch().await.unwrap());
    let before = leader.raft.metrics().borrow_watched().last_log_index;
    assert!(leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .is_err());
    assert_eq!(
        leader.raft.metrics().borrow_watched().last_log_index,
        before
    );
    assert_eq!(leader.applied_maintenance_offer().await.unwrap(), None);

    group.network.set_legacy_vm_peer(group.id(2), false);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let offer = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    group.applied(2, offer.position.index).await;
    assert_eq!(
        group.node(2).applied_maintenance_offer().await.unwrap(),
        Some(offer)
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn offer_apply_rejects_stale_membership_and_ineligible_hosts() {
    let (group, authority, mut proposal, _) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    proposal
        .hosts
        .sort_unstable_by_key(|requests| requests.host.node_id);
    let marker = leader.marker();
    leader
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().unwrap();
            let last = raft::last_applied(&tx)?.unwrap();
            let position = raft::LogId::new(*last.committed_leader_id(), last.index + 1);
            let apply_offer = |authority, proposal| {
                apply(
                    &tx,
                    Rows::new(&tx, None),
                    marker,
                    position,
                    OfferRequest {
                        authority,
                        proposal,
                    },
                )
            };
            let host_id = proposal.hosts[0].host.node_id;
            let mut rows = Rows::new(&tx, None);
            let host = rows.node(host_id)?.unwrap();
            let mut inactive = host.clone();
            inactive.cluster.state = NodeState::Joining;
            let mut control_only = host.clone();
            control_only.cluster.roles.control = true;
            control_only.cluster.roles.host.clear();
            let rejected = Applied::Rejected(ErrorCode::PreconditionRequired).into();
            assert_eq!(
                apply_offer(
                    LeaderCommandAuthority {
                        membership: Revision {
                            index: authority.membership.index - 1,
                            ..authority.membership
                        },
                        ..authority
                    },
                    proposal.clone()
                )?,
                rejected
            );
            let key = RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Nodes,
                id: host_id,
            }));
            for ineligible in [inactive, control_only] {
                rows.put(key.clone(), Record::Resource(Resource::Node(ineligible)))?;
                assert_eq!(apply_offer(authority, proposal.clone())?, rejected);
                assert!(control_state(&tx)?.maintenance_offer.is_none());
            }
            rows.put(key, Record::Resource(Resource::Node(host)))?;
            assert_eq!(apply_offer(authority, proposal)?, Applied::Empty.into());
            Ok(())
        })
        .await
        .unwrap();
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn uncommitted_offer_disappears_on_leader_stop_without_changing_grants() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let before = grants(group.node(1), &generations).await;
    let cutoff = group.node(1).renewal_cutoff().await.unwrap();
    let leader = group.node(0);
    let original_cutoff = leader.renewal_cutoff().await.unwrap();
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let index = leader
        .raft
        .metrics()
        .borrow_watched()
        .last_log_index
        .unwrap()
        + 1;
    for peer in 1..3 {
        group.applied(peer, index - 1).await;
        group.network.cut(group.id(0), group.id(peer), true);
    }
    let (result, ()) = tokio::join!(
        leader.commit_maintenance_offer(authority, proposal),
        async {
            leader
                .raft
                .wait(Some(TEST_TIMEOUT))
                .metrics(|m| m.last_log_index == Some(index), "uncommitted offer")
                .await
                .unwrap();
            assert_eq!(leader.applied_maintenance_offer().await.unwrap(), None);
            assert_eq!(grants(leader, &generations).await, before);
        }
    );
    assert!(result.is_err());
    group.stop(0).await;
    group.gates[1]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(0).await, 1);
    assert_eq!(
        group.node(1).applied_maintenance_offer().await.unwrap(),
        None
    );
    assert_eq!(group.node(1).renewal_cutoff().await.unwrap(), cutoff);
    assert_eq!(grants(group.node(1), &generations).await, before);
    group.gates[0]
        .postpone_campaign
        .store(true, Ordering::Release);
    for peer in 1..3 {
        group.network.cut(group.id(0), group.id(peer), false);
    }
    group.restart(0).await;
    group.applied(0, index).await;
    let reopened = group.node(0);
    let entries = Backend(reopened.database.clone())
        .try_get_log_entries(index..=index)
        .await
        .unwrap();
    let [entry] = entries.as_slice() else {
        panic!("missing replacement entry at {index}")
    };
    assert!(matches!(entry.payload, Payload::Blank));
    let replacement = LogPosition::from_log_id(&entry.log_id);
    assert_eq!(replacement.leader, group.id(1));
    assert!(replacement.term > authority.term);
    assert_eq!(reopened.applied_maintenance_offer().await.unwrap(), None);
    assert_eq!(reopened.renewal_cutoff().await.unwrap(), original_cutoff);
    assert_eq!(grants(reopened, &generations).await, before);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn committed_offer_survives_restart_and_snapshot_without_changing_grants() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let before = grants(leader, &generations).await;
    let cutoff = leader.renewal_cutoff().await.unwrap().unwrap();
    let mut invalid = proposal.clone();
    invalid.duration_ns = MAX_MAINTENANCE_DURATION_NS + 1;
    assert_eq!(
        leader
            .commit_maintenance_offer(authority, invalid)
            .await
            .unwrap(),
        None
    );
    let mut invalid = proposal.clone();
    invalid.hosts[0].challenges = vec![Uuid::nil()];
    assert_eq!(
        leader
            .commit_maintenance_offer(authority, invalid)
            .await
            .unwrap(),
        None
    );
    let prior = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    let mut proposal = proposal;
    proposal.duration_ns = MAX_MAINTENANCE_DURATION_NS;
    let offer = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        leader.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );
    assert_eq!(offer.proposal.hosts.len(), 2);
    assert_eq!(grants(leader, &generations).await, before);
    assert_eq!(leader.renewal_cutoff().await.unwrap(), Some(cutoff));
    let mut stale_hosts = proposal.clone();
    stale_hosts.hosts[0].host.incarnation += 1;
    assert_eq!(
        leader
            .commit_maintenance_offer(authority, stale_hosts)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        leader.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );

    publish_and_purge(leader, offer.position.index).await;
    let image = snapshot::build(&leader.database).await.unwrap();
    group.applied(1, offer.position.index).await;
    group.stop(0).await;
    group.restart(0).await;
    let reopened = group.node(0);
    assert_eq!(
        reopened.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );
    assert_eq!(grants(reopened, &generations).await, before);
    assert_eq!(reopened.renewal_cutoff().await.unwrap(), Some(cutoff));

    // Install on an isolated receiver so that only the image can supply
    // the offer. Its state starts with no copy of the Raft offer.
    let marker = StoreMarker {
        node_id: Uuid::from_u128(83_000),
        ..group.marker(2)
    };
    let peer = PeerIdentity::from_marker(marker, 1);
    let mut options = ReplicationOptions::new(group.network.attach(peer).unwrap());
    options.seed_peers.push(group.peer(0));
    options.gate = Arc::new(TestGate::default());
    let directory = tempfile::tempdir().unwrap();
    let receiver =
        SqliteStore::create_replicated_learner(directory.path().join("state.db"), marker, options)
            .await
            .unwrap();
    assert_eq!(receiver.applied_maintenance_offer().await.unwrap(), None);
    snapshot::install(&receiver.database, image.meta, image.snapshot)
        .await
        .unwrap();
    assert_eq!(
        receiver.applied_maintenance_offer().await.unwrap(),
        Some(offer.clone())
    );
    assert_eq!(
        receiver
            .database
            .run(|handle| {
                Ok(crate::replication::control_state(&handle.connection)?.prior_maintenance_offers)
            })
            .await
            .unwrap(),
        vec![prior]
    );
    assert_eq!(grants(&receiver, &generations).await, before);
    receiver.shutdown().await.unwrap();

    assert_eq!(group.leader(1).await, 0);
    let reelect = reopened.leader_command_authority().await.unwrap();
    assert!(reelect.term > authority.term);
    assert!(reopened
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .is_err());
    let replacement = reopened
        .commit_maintenance_offer(reelect, proposal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replacement.proposal, offer.proposal);
    assert!(replacement.position.index > offer.position.index);
    assert_eq!(grants(reopened, &generations).await, before);
    group.close().await;
}

/// The host's acknowledgement with its challenges in reverse order, which
/// the collection must normalise.
fn acknowledgement(offer: &CommittedMaintenanceOffer, at: usize) -> MaintenanceAcknowledgement {
    let requests = &offer.proposal.hosts[at];
    MaintenanceAcknowledgement {
        host: requests.host,
        offer: offer.position,
        challenges: requests.challenges.iter().rev().copied().collect(),
    }
}

fn from_host(ack: MaintenanceAcknowledgement) -> AuthenticatedMaintenanceAcknowledgement {
    AuthenticatedMaintenanceAcknowledgement::from_authenticated(ack.host, ack)
}

pub(super) fn collected(offer: &CommittedMaintenanceOffer) -> MaintenanceAcknowledgements {
    let mut acks = MaintenanceAcknowledgements::new(offer.clone());
    for at in 0..offer.proposal.hosts.len() {
        assert_eq!(acks.record(from_host(acknowledgement(offer, at))), Ok(true));
    }
    assert!(acks.complete());
    acks
}

fn exact(offer: &CommittedMaintenanceOffer) -> Vec<MaintenanceAcknowledgement> {
    offer
        .proposal
        .hosts
        .iter()
        .map(|requests| MaintenanceAcknowledgement {
            host: requests.host,
            offer: offer.position,
            challenges: requests.challenges.clone(),
        })
        .collect()
}

/// The host the fixture names with two challenges, so a subset is not empty.
fn wide(offer: &CommittedMaintenanceOffer) -> usize {
    offer
        .proposal
        .hosts
        .iter()
        .position(|requests| requests.challenges.len() > 1)
        .unwrap()
}

fn last_index(store: &SqliteStore) -> Option<u64> {
    store.raft.metrics().borrow_watched().last_log_index
}

#[tokio::test(start_paused = true)]
async fn activation_counts_only_exact_authenticated_acknowledgements() {
    let (group, authority, proposal, generations) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let before = grants(leader, &generations).await;
    let cutoff = leader.renewal_cutoff().await.unwrap();
    let prior = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    let offer = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prior.proposal, offer.proposal);
    let first = acknowledgement(&offer, wide(&offer));
    let second = acknowledgement(&offer, 1 - wide(&offer));
    let stale = NodeActor {
        incarnation: first.host.incarnation + 1,
        ..first.host
    };
    let mut acks = MaintenanceAcknowledgements::new(offer.clone());
    let refused = |ack: AuthenticatedMaintenanceAcknowledgement| {
        let mut acks = acks.clone();
        let outcome = acks.record(ack);
        assert!(!acks.complete());
        outcome
    };
    // Another host, or another incarnation of the same host, cannot speak
    // for a named host incarnation.
    for sender in [second.host, stale] {
        assert_eq!(
            refused(AuthenticatedMaintenanceAcknowledgement::from_authenticated(
                sender,
                first.clone()
            )),
            Err(AckError::OtherSender)
        );
    }
    let variant = |change: &dyn Fn(&mut MaintenanceAcknowledgement)| {
        let mut ack = first.clone();
        change(&mut ack);
        refused(from_host(ack))
    };
    assert_eq!(variant(&|ack| ack.host = stale), Err(AckError::NotNamed));
    assert_eq!(
        variant(&|ack| ack.host = NodeActor {
            node_id: Uuid::from_u128(61999),
            incarnation: 1,
        }),
        Err(AckError::NotNamed)
    );
    // An acknowledgement for the overwritten offer cannot count for its
    // successor, although the roster and challenges are the same.
    assert_eq!(
        variant(&|ack| ack.offer = prior.position),
        Err(AckError::OtherOffer)
    );
    assert_eq!(
        variant(&|ack| ack.offer.term += 1),
        Err(AckError::OtherOffer)
    );
    assert_eq!(
        variant(&|ack| ack.challenges.truncate(1)),
        Err(AckError::Challenges)
    );
    assert_eq!(
        variant(&|ack| ack.challenges.push(Uuid::from_u128(61004))),
        Err(AckError::Challenges)
    );
    assert_eq!(
        variant(&|ack| ack.challenges.push(ack.challenges[0])),
        Err(AckError::Challenges)
    );

    // A repeat counts once and a partial set appends nothing.
    assert_eq!(acks.record(from_host(first.clone())), Ok(true));
    assert_eq!(acks.record(from_host(first)), Ok(false));
    assert_eq!(acks.missing(), vec![second.host]);
    let appended = last_index(leader);
    assert_eq!(
        leader
            .commit_maintenance_activation(authority, &acks)
            .await
            .unwrap(),
        None
    );
    // A complete collection for the overwritten offer appends nothing either.
    assert_eq!(
        leader
            .commit_maintenance_activation(authority, &collected(&prior))
            .await
            .unwrap(),
        None
    );
    assert_eq!(last_index(leader), appended);
    assert!(leader
        .applied_maintenance_activations()
        .await
        .unwrap()
        .is_empty());

    assert_eq!(acks.record(from_host(second)), Ok(true));
    assert!(acks.complete());
    let activation = leader
        .commit_maintenance_activation(authority, &acks)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(activation.offer, offer.position);
    assert_eq!(activation.acknowledgements, exact(&offer));
    assert!(activation.position.index > offer.position.index);
    // Legacy connections neither receive nor decode the activation entry.
    let entries = Backend(leader.database.clone())
        .try_get_log_entries(activation.position.index..=activation.position.index)
        .await
        .unwrap();
    let [entry] = entries.as_slice() else {
        panic!("missing activation entry")
    };
    assert!(matches!(
        entry.payload,
        Payload::Normal(raft::Prepared::MaintenanceActivation(_))
    ));
    assert!(super::super::vm_dispatch::new_payload(&entry.payload));
    for peer in 0..3 {
        group.applied(peer, activation.position.index).await;
        assert_eq!(
            group
                .node(peer)
                .applied_maintenance_activations()
                .await
                .unwrap(),
            vec![activation.clone()]
        );
    }
    // The offer activates once.
    let appended = last_index(leader);
    assert_eq!(
        leader
            .commit_maintenance_activation(authority, &acks)
            .await
            .unwrap(),
        None
    );
    assert_eq!(last_index(leader), appended);
    assert_eq!(
        leader.applied_maintenance_offer().await.unwrap(),
        Some(offer)
    );
    assert_eq!(grants(leader, &generations).await, before);
    assert_eq!(leader.renewal_cutoff().await.unwrap(), cutoff);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn activation_apply_rejects_stale_authority_offer_hosts_and_unresolved_loss() {
    let (group, authority, proposal, _) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let prior = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    let offer = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    let marker = leader.marker();
    leader
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().unwrap();
            let last = raft::last_applied(&tx)?.unwrap();
            let next = raft::LogId::new(*last.committed_leader_id(), last.index + 1);
            let valid = ActivationRequest {
                authority,
                offer: offer.position,
                acknowledgements: exact(&offer),
            };
            let attempt = |position, request, loss| {
                activate(&tx, Rows::new(&tx, None), marker, position, request, loss)
            };
            let rejected = Applied::Rejected(ErrorCode::PreconditionRequired).into();
            let refuse = |position, request: ActivationRequest, loss| {
                assert_eq!(attempt(position, request, loss)?, rejected);
                assert!(control_state(&tx)?.maintenance_activations.is_empty());
                Ok::<_, StoreError>(())
            };
            refuse(next, valid.clone(), true)?;
            refuse(
                next,
                ActivationRequest {
                    offer: prior.position,
                    acknowledgements: exact(&prior),
                    ..valid.clone()
                },
                false,
            )?;
            let mut missing = valid.clone();
            missing.acknowledgements.pop();
            refuse(next, missing, false)?;
            let mut reordered = valid.clone();
            reordered.acknowledgements.reverse();
            refuse(next, reordered, false)?;
            let mut repeated = valid.clone();
            repeated.acknowledgements[1] = repeated.acknowledgements[0].clone();
            refuse(next, repeated, false)?;
            let mut stale_host = valid.clone();
            stale_host.acknowledgements[0].host.incarnation += 1;
            refuse(next, stale_host, false)?;
            let mut subset = valid.clone();
            subset.acknowledgements[wide(&offer)].challenges.truncate(1);
            refuse(next, subset, false)?;
            let mut other_offer = valid.clone();
            other_offer.acknowledgements[1].offer = prior.position;
            refuse(next, other_offer, false)?;
            refuse(
                next,
                ActivationRequest {
                    authority: LeaderCommandAuthority {
                        membership: Revision {
                            index: authority.membership.index - 1,
                            ..authority.membership
                        },
                        ..authority
                    },
                    ..valid.clone()
                },
                false,
            )?;
            // The entry's own term and leader must be the activating authority.
            let later = raft::LogId::new(
                raft::Vote::new_committed(authority.term + 1, authority.leader.node_id)
                    .leader_id()
                    .to_committed(),
                last.index + 1,
            );
            refuse(later, valid.clone(), false)?;
            let other_leader = raft::LogId::new(
                raft::Vote::new_committed(authority.term, Uuid::from_u128(61998))
                    .leader_id()
                    .to_committed(),
                last.index + 1,
            );
            refuse(other_leader, valid.clone(), false)?;

            // A host that left the offer's incarnation or role cannot activate.
            let host_id = offer.proposal.hosts[1].host.node_id;
            let key = RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Nodes,
                id: host_id,
            }));
            let mut rows = Rows::new(&tx, None);
            let host = rows.node(host_id)?.unwrap();
            let mut inactive = host.clone();
            inactive.cluster.state = NodeState::Joining;
            let mut replaced = host.clone();
            replaced.cluster.incarnation += 1;
            for ineligible in [inactive, replaced] {
                rows.put(key.clone(), Record::Resource(Resource::Node(ineligible)))?;
                refuse(next, valid.clone(), false)?;
            }
            rows.put(key, Record::Resource(Resource::Node(host)))?;

            // A committed loss that closed a named incarnation precedes it.
            // An inert loss record leaves that authority, and activation, open.
            let named = offer.proposal.hosts[1].host;
            let loss = |close_authority| {
                let mutation = Mutation::DeclareProtectedHostLost {
                    node: named,
                    execution: Uuid::from_u128(61995),
                    expected: canaveral_domain::ProtectedHostLiveness {
                        renewal_revision: 0,
                        silent_intervals: 3,
                    },
                    profile_version: 1,
                    close_authority,
                };
                let command = Command::V2(CommandV2 {
                    actor: Actor::Internal,
                    at: 0,
                    if_match: None,
                    operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
                    mutation,
                });
                let confirmation = canaveral_domain::LeasePosition {
                    term: authority.term,
                    index: last.index,
                    leader: authority.leader.node_id,
                };
                let loss: canaveral_domain::ProtectedHostLoss =
                    serde_json::from_value(serde_json::json!({
                        "command": command,
                        "confirmation": confirmation,
                        "provenance": "measured-lab",
                        "evidence": "fixture",
                    }))
                    .unwrap();
                Record::ProtectedHostLoss(Box::new(loss))
            };
            let loss_key = RecordKey::ProtectedHostLoss(named);
            rows.put(loss_key.clone(), loss(true))?;
            refuse(next, valid.clone(), false)?;
            rows.put(loss_key.clone(), loss(false))?;
            assert_eq!(attempt(next, valid.clone(), false)?, Applied::Empty.into());
            let mut undone = control_state(&tx)?;
            undone.maintenance_activations.clear();
            save_control_state(&tx, &undone)?;
            rows.put(loss_key, Record::Pruned)?;

            // The roster may not change between offer and activation.
            let state = control_state(&tx)?;
            let mut moved = state.clone();
            moved
                .maintenance_offer
                .as_mut()
                .unwrap()
                .authority
                .membership
                .index -= 1;
            save_control_state(&tx, &moved)?;
            refuse(next, valid.clone(), false)?;
            save_control_state(&tx, &state)?;

            assert_eq!(attempt(next, valid.clone(), false)?, Applied::Empty.into());
            let after = raft::LogId::new(*last.committed_leader_id(), last.index + 2);
            assert_eq!(attempt(after, valid.clone(), false)?, rejected);
            let activations = control_state(&tx)?.maintenance_activations;
            assert_eq!(activations.len(), 1);
            assert_eq!(activations[0].position, LogPosition::from_log_id(&next));
            Ok(())
        })
        .await
        .unwrap();
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn staged_loss_intent_blocks_activation() {
    let (group, authority, _, _) = fixture().await;
    let leader = group.node(0);
    let marker = leader.marker();
    let host = leader
        .database
        .run(|handle| Ok(raft::last_applied(&handle.connection)?.unwrap()))
        .await
        .unwrap();
    let command = |mutation: Mutation| {
        Command::V2(CommandV2 {
            actor: Actor::Internal,
            at: 0,
            if_match: None,
            operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
            mutation,
        })
    };
    let loss = command(Mutation::DeclareProtectedHostLost {
        node: NodeActor {
            node_id: Uuid::from_u128(61997),
            incarnation: 1,
        },
        execution: Uuid::from_u128(61996),
        expected: canaveral_domain::ProtectedHostLiveness {
            renewal_revision: 0,
            silent_intervals: 3,
        },
        profile_version: 1,
        close_authority: false,
    });
    let gate = group.gates[0].clone();
    leader
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().unwrap();
            let at = raft::LogId::new(
                raft::Vote::new_committed(authority.term, authority.leader.node_id)
                    .leader_id()
                    .to_committed(),
                host.index + 1,
            );
            let pending = crate::replication::stage(
                &tx,
                at,
                marker,
                LeaderCommand {
                    authority,
                    command: loss,
                },
            )?
            .expect("staged loss intent");
            assert!(unresolved_loss(Some(&pending), None));
            assert!(unresolved_loss(Some(&pending), Some(gate.as_ref())));
            assert!(!unresolved_loss(None, Some(gate.as_ref())));
            Ok(())
        })
        .await
        .unwrap();
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn uncommitted_activation_disappears_and_a_new_leader_retries_it() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let offer = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    let acks = collected(&offer);
    let before = grants(leader, &generations).await;
    let index = last_index(leader).unwrap() + 1;
    for peer in 1..3 {
        group.applied(peer, index - 1).await;
        group.network.cut(group.id(0), group.id(peer), true);
    }
    let (result, ()) = tokio::join!(
        leader.commit_maintenance_activation(authority, &acks),
        async {
            leader
                .raft
                .wait(Some(TEST_TIMEOUT))
                .metrics(
                    |m| m.last_log_index == Some(index),
                    "uncommitted activation",
                )
                .await
                .unwrap();
            assert!(leader
                .applied_maintenance_activations()
                .await
                .unwrap()
                .is_empty());
        }
    );
    assert!(result.is_err());
    group.stop(0).await;
    group.gates[1]
        .postpone_campaign
        .store(false, Ordering::Release);
    assert_eq!(group.leader(0).await, 1);
    let successor = group.node(1);
    assert!(successor
        .applied_maintenance_activations()
        .await
        .unwrap()
        .is_empty());
    assert_eq!(grants(successor, &generations).await, before);
    // The old leadership cannot activate under the new term.
    assert!(successor
        .commit_maintenance_activation(authority, &acks)
        .await
        .is_err());
    group.gates[0]
        .postpone_campaign
        .store(true, Ordering::Release);
    for peer in 1..3 {
        group.network.cut(group.id(0), group.id(peer), false);
    }
    group.restart(0).await;
    group.applied(0, index).await;
    let entries = Backend(group.node(0).database.clone())
        .try_get_log_entries(index..=index)
        .await
        .unwrap();
    let [entry] = entries.as_slice() else {
        panic!("missing replacement entry at {index}")
    };
    assert!(matches!(entry.payload, Payload::Blank));
    assert!(group
        .node(0)
        .applied_maintenance_activations()
        .await
        .unwrap()
        .is_empty());

    // The inherited offer activates under the successor with the same set.
    let successor = group.node(1);
    let reelect = successor.leader_command_authority().await.unwrap();
    assert!(reelect.term > authority.term);
    let activation = successor
        .commit_maintenance_activation(reelect, &acks)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(activation.offer, offer.position);
    assert!(activation.position.term > offer.position.term);
    group.applied(0, activation.position.index).await;
    assert_eq!(
        group
            .node(0)
            .applied_maintenance_activations()
            .await
            .unwrap(),
        vec![activation]
    );
    assert_eq!(grants(group.node(0), &generations).await, before);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn activation_survives_replacement_restart_and_snapshot() {
    let (mut group, authority, proposal, generations) = fixture().await;
    let leader = group.node(0);
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let before = grants(leader, &generations).await;
    let cutoff = leader.renewal_cutoff().await.unwrap();
    let first = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    let activation = leader
        .commit_maintenance_activation(authority, &collected(&first))
        .await
        .unwrap()
        .unwrap();
    let successor = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    // The successor keeps the earlier activation and needs its own set.
    let mut acks = MaintenanceAcknowledgements::new(successor.clone());
    assert_eq!(
        acks.record(from_host(acknowledgement(&first, 0))),
        Err(AckError::OtherOffer)
    );
    assert_eq!(
        leader.applied_maintenance_activations().await.unwrap(),
        vec![activation.clone()]
    );
    let marker = leader.marker();
    let (first_offer, successor_offer) = (first.clone(), successor.clone());
    leader
        .database
        .run(move |handle| {
            let tx = handle.connection.transaction().unwrap();
            let applied = raft::last_applied(&tx)?.unwrap();
            let membership: raft::Membership =
                crate::database::raft_state(&tx, raft::MEMBERSHIP)?.unwrap();
            let state = control_state(&tx)?;
            assert!(state.valid_snapshot(marker, applied, &membership));
            let tampered = |change: &dyn Fn(&mut super::control::ControlState)| {
                let mut copy = state.clone();
                change(&mut copy);
                copy.valid_snapshot(marker, applied, &membership)
            };
            // Bound to the successor, or with a partial or foreign set.
            assert!(!tampered(
                &|copy| copy.maintenance_activations[0].offer = successor_offer.position
            ));
            assert!(!tampered(&|copy| {
                copy.maintenance_activations[0].offer = successor_offer.position;
                copy.maintenance_activations[0].acknowledgements = exact(&successor_offer);
            }));
            assert!(!tampered(&|copy| {
                copy.maintenance_activations[0].acknowledgements.pop();
            }));
            assert!(!tampered(&|copy| {
                copy.maintenance_activations[0].acknowledgements[0]
                    .host
                    .incarnation += 1;
            }));
            // Duplicated, after its offer was replaced, or after the applied point.
            assert!(!tampered(&|copy| {
                let again = copy.maintenance_activations[0].clone();
                copy.maintenance_activations.push(again);
            }));
            assert!(!tampered(&|copy| {
                copy.maintenance_activations[0].position.index = successor_offer.position.index + 1;
            }));
            assert!(!tampered(&|copy| {
                copy.maintenance_activations[0].position.index = applied.index + 1;
            }));
            assert!(!tampered(&|copy| {
                copy.maintenance_activations[0].authority.term += 1;
            }));
            // Its offer must still be retained, with the dispatch gate.
            assert!(!tampered(&|copy| copy.prior_maintenance_offers.clear()));
            assert!(!tampered(&|copy| copy.vm_dispatch = None));
            assert_eq!(state.prior_maintenance_offers, vec![first_offer.clone()]);
            Ok(())
        })
        .await
        .unwrap();

    publish_and_purge(leader, successor.position.index).await;
    let image = snapshot::build(&leader.database).await.unwrap();
    group.applied(1, successor.position.index).await;
    group.stop(0).await;
    group.restart(0).await;
    let reopened = group.node(0);
    assert_eq!(
        reopened.applied_maintenance_activations().await.unwrap(),
        vec![activation.clone()]
    );
    assert_eq!(
        reopened.applied_maintenance_offer().await.unwrap(),
        Some(successor.clone())
    );
    assert_eq!(grants(reopened, &generations).await, before);
    assert_eq!(reopened.renewal_cutoff().await.unwrap(), cutoff);

    // Only the image can supply the activation to an isolated receiver.
    let marker = StoreMarker {
        node_id: Uuid::from_u128(83_001),
        ..group.marker(2)
    };
    let peer = PeerIdentity::from_marker(marker, 1);
    let mut options = ReplicationOptions::new(group.network.attach(peer).unwrap());
    options.seed_peers.push(group.peer(0));
    options.gate = Arc::new(TestGate::default());
    let directory = tempfile::tempdir().unwrap();
    let receiver =
        SqliteStore::create_replicated_learner(directory.path().join("state.db"), marker, options)
            .await
            .unwrap();
    assert!(receiver
        .applied_maintenance_activations()
        .await
        .unwrap()
        .is_empty());
    snapshot::install(&receiver.database, image.meta, image.snapshot)
        .await
        .unwrap();
    assert_eq!(
        receiver.applied_maintenance_activations().await.unwrap(),
        vec![activation]
    );
    assert_eq!(
        receiver.applied_maintenance_offer().await.unwrap(),
        Some(successor)
    );
    assert_eq!(grants(&receiver, &generations).await, before);
    receiver.shutdown().await.unwrap();
    group.close().await;
}

/// The uninterrupted maintenance hold of the fixture's offer under `arm`.
const HOLD: u64 = 2 * LEASE_DURATION_NS + 3;

/// Both protected executions drain two ticks after their latest cut-off.
/// Maintenance limits are qualified up to the cap, with a three-tick stop.
fn arm(gate: &TestGate, runs: &[ProtectedSequence; 2]) {
    *gate.protected_bounds.lock().unwrap() =
        runs.iter().map(|run| (run.admission, timing(2))).collect();
    *gate.maintenance_bound.lock().unwrap() = Some((MAX_MAINTENANCE_DURATION_NS, timing(3)));
}

async fn admitted(store: &SqliteStore, authority: LeaderCommandAuthority) {
    let receipt = store
        .propose_leader_command(authority, leader_test_command())
        .await
        .unwrap();
    assert!(matches!(receipt.outcome, Outcome::V1(Applied::Session(_))));
}

#[tokio::test(start_paused = true)]
async fn loss_waits_through_the_activated_hold_despite_renewals_and_a_successor() {
    let (group, authority, proposal, runs) = protected_fixture().await;
    let leader = group.node(0);
    let gate = &group.gates[0];
    arm(gate, &runs);
    // Install the loss anchor before the activation applies.
    refused(leader, authority).await;
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let offer = leader
        .commit_maintenance_offer(authority, proposal.clone())
        .await
        .unwrap()
        .unwrap();
    // The inert offer alone holds nothing beyond the ordinary drain.
    assert!(leader
        .applied_maintenance_activations()
        .await
        .unwrap()
        .is_empty());
    let activated = 1_000;
    loss_clock(gate, 100, activated);
    leader
        .commit_maintenance_activation(authority, &collected(&offer))
        .await
        .unwrap()
        .unwrap();

    // Short renewals and a successor offer leave the longer hold in force.
    loss_clock(gate, 100, activated + 10);
    for (mut run, number) in [(runs[0], 61101), (runs[1], 61102)] {
        run.renewal.challenge += 1;
        run.renewal.sent_nanos += 1;
        let grant = leader
            .propose_leader_command(authority, run.renew(10, Uuid::from_u128(number)))
            .await
            .unwrap();
        assert_eq!(grant.outcome, Applied::Empty.into());
    }
    let successor = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    assert!(successor.position.index > offer.position.index);
    loss_clock(gate, 100, activated + 10 + LEASE_DURATION_NS + 2);
    refused(leader, authority).await;
    loss_clock(gate, 100, activated + HOLD - 1);
    refused(leader, authority).await;

    // Without limits qualified over the whole interval, the hold never ends.
    loss_clock(gate, 100, activated + HOLD);
    *gate.maintenance_bound.lock().unwrap() = None;
    refused(leader, authority).await;
    *gate.maintenance_bound.lock().unwrap() = Some((LEASE_DURATION_NS, timing(3)));
    refused(leader, authority).await;
    *gate.maintenance_bound.lock().unwrap() = Some((MAX_MAINTENANCE_DURATION_NS, timing(0)));
    refused(leader, authority).await;
    arm(gate, &runs);
    admitted(leader, authority).await;
    group.close().await;
}

#[derive(Clone, Copy, Debug)]
enum Interruption {
    MissingSample,
    ClockBreak,
    Restart,
    LeaderChange,
}

#[tokio::test(start_paused = true)]
async fn maintenance_hold_starts_again_without_a_sample_or_after_a_break_restart_or_new_leader() {
    for interruption in [
        Interruption::MissingSample,
        Interruption::ClockBreak,
        Interruption::Restart,
        Interruption::LeaderChange,
    ] {
        hold_after(interruption).await;
    }
}

async fn hold_after(interruption: Interruption) {
    let (mut group, authority, proposal, runs) = protected_fixture().await;
    for gate in &group.gates {
        arm(gate, &runs);
    }
    let leader = group.node(0);
    refused(leader, authority).await;
    assert!(leader.enable_vm_dispatch().await.unwrap());
    let offer = leader
        .commit_maintenance_offer(authority, proposal)
        .await
        .unwrap()
        .unwrap();
    loss_clock(&group.gates[0], 100, 1_000);
    if matches!(interruption, Interruption::MissingSample) {
        // The activation applies without a local sample to start its hold.
        *group.gates[0].renewal_instant.lock().unwrap() = None;
    }
    let activation = leader
        .commit_maintenance_activation(authority, &collected(&offer))
        .await
        .unwrap()
        .unwrap();
    for peer in 1..3 {
        group.applied(peer, activation.position.index).await;
    }
    // This reading would end the uninterrupted hold.
    let resumed = 1_000 + HOLD;
    let (node, origin) = match interruption {
        Interruption::MissingSample => (0, 100),
        Interruption::ClockBreak => (0, 104),
        Interruption::Restart => {
            group.stop(0).await;
            group.restart(0).await;
            assert_eq!(group.leader(1).await, 0);
            (0, 100)
        }
        Interruption::LeaderChange => {
            group.stop(0).await;
            group.gates[1]
                .postpone_campaign
                .store(false, Ordering::Release);
            assert_eq!(group.leader(0).await, 1);
            (1, 101)
        }
    };
    let gate = &group.gates[node];
    let store = group.node(node);
    let authority = store.leader_command_authority().await.unwrap();
    loss_clock(gate, origin, resumed);
    // The first attempt installs. The whole hold runs again from there.
    refused(store, authority).await;
    loss_clock(gate, origin, resumed + HOLD - 1);
    refused(store, authority).await;
    loss_clock(gate, origin, resumed + HOLD);
    admitted(store, authority).await;
    eprintln!("{interruption:?}: hold restarted at {resumed}");
    group.close().await;
}
