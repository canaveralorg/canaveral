//! A fourth node stages its learner replica against three voters.

use super::*;
use crate::node_enrolment::private_scratch;

/// A private state directory under `parent` holding the control CA that
/// `control-request` wrote in `source`.
fn staged_directory(parent: &Path, source: &Path) -> std::path::PathBuf {
    let state = parent.join("state");
    crate::private_file::private_state_dir(&state).unwrap();
    if source != parent {
        std::fs::copy(source.join(CA_FILE), state.join(CA_FILE)).unwrap();
    }
    state
}

/// What the voters hold about `node` from its own reports.
async fn reported(store: &SqliteStore, node: SubjectId) -> (bool, bool) {
    let read = store
        .read(Query {
            actor: Actor::Internal,
            at: now(),
            kind: QueryKind::HostContact { node: node.actor() },
        })
        .await
        .unwrap()
        .unwrap();
    let View::HostContact(contact) = read.value else {
        panic!("host contact read returned another view");
    };
    let current = cluster_for(store, true).await.unwrap();
    let record = current
        .nodes
        .iter()
        .find(|record| record.id == node.node_id)
        .unwrap();
    (
        contact.is_some(),
        record.cluster.control_set_confirmation.is_some(),
    )
}

/// A three-voter installation with ordinary renewal and protected failover
/// admits c4 as a learner. c4 then stages its replica the way
/// `serve --stage-join` does, once contacting a follower first and once the
/// leader first. The store lets no voter relay a report for a replication
/// member, so a follower used to refuse the contact and staging never
/// finished. Either voter now returns only the committed trust that admits
/// c4, with a renewed certificate, and neither writes a report for it.
#[tokio::test]
async fn staged_learner_takes_its_admission_from_a_follower_or_the_leader() {
    let _cluster = CLUSTER.lock().await;
    let (mut voters, stores, _network, checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::LeaseAware(LossVoters::with_failover(true)),
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let leader = elected(&voters, &stores, None).await;
    let follower = (leader + 1) % voters.len();
    let other = (leader + 2) % voters.len();
    let address = voters.iter().map(TestVoter::address).collect::<Vec<_>>();

    // c4 enrols as a host with the control role, as the lab's spare does.
    let c4 = TestVoter::new(90, private_scratch()).await;
    enrol_voter(&stores[leader], operator, &voters[0], &c4, 3).await;
    let certificate = voters[0].ca.issue(c4.subject, &c4.leaf_key, 600).unwrap();
    let state = staged_directory(c4.directory.path(), c4.directory.path());
    let staged = MemberState::enrolled_fixture(
        &state,
        &c4.leaf_key,
        certificate.clone(),
        &checkpoint,
        vec![address[follower], address[leader], address[other]],
    );
    let bind = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let request = BootstrapReplica::learner_request(&state, bind, vec![c4.address()]).unwrap();
    let change: MembershipChange = serde_json::from_value(request).unwrap();
    commit_membership(&stores[leader], change, 400, &voters).await;

    // The same enrolled node, staged from a copy that contacts the leader first.
    let copy_parent = private_scratch();
    let copy = staged_directory(copy_parent.path(), &state);
    let leader_first = MemberState::enrolled_fixture(
        &copy,
        &c4.leaf_key,
        certificate.clone(),
        &checkpoint,
        vec![address[leader], address[follower], address[other]],
    );

    let servers = voters
        .iter_mut()
        .zip(&stores)
        .map(|(voter, store)| voter.serve_with(store.clone(), OrdinaryRenewal::LeaseAware))
        .collect::<Vec<_>>();
    for (directory, member, first) in [
        (state.as_path(), staged, "follower"),
        (copy.as_path(), leader_first, "leader"),
    ] {
        let replica = tokio::time::timeout(
            DEADLINE * 2,
            BootstrapReplica::prepare_learner(
                directory,
                &directory.join("store/store.sqlite3"),
                Some(bind),
                member,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("staging through the {first} first did not finish"))
        .unwrap_or_else(|error| panic!("staging through the {first} first failed: {error}"));
        drop(replica);
        let saved = MemberState::read(directory).unwrap().unwrap();
        let (pinned, renewed) = saved.pins();
        let pinned = pinned.unwrap();
        assert_eq!(
            pinned
                .peers
                .get(&c4.subject.node_id)
                .map(|peer| peer.identity),
            Some(c4.subject.replication_identity()),
            "staging through the {first} first did not pin the admission"
        );
        assert!(pinned.position.index > checkpoint.position.index);
        assert_ne!(
            renewed.unwrap().certificate,
            certificate.certificate,
            "staging through the {first} first did not renew the certificate"
        );
    }
    for store in &stores {
        assert_eq!(
            reported(store, c4.subject).await,
            (false, false),
            "a voter wrote a report for the staged learner"
        );
    }

    for (stop, server) in servers {
        stop.send(()).unwrap();
        server.await.unwrap();
    }
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
