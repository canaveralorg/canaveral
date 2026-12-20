//! What the `rejoin` stage stops short of, on a synthetic fixture only: an
//! operator grants the control role by the ordinary `ConfigureNode`
//! mutation, and the domain's learner rule then admits the node.
//!
//! This is separate evidence of operator configuration. The rehearsal on
//! copied data never does it, and nothing here claims that recovery restores
//! the role by itself or that the learner holds runtime authority.

use super::*;
use canaveral_domain::{Installation, NodeRoles};

/// A member of the recovered epoch on the leader's current test network,
/// under the leader's gate and the same domain rule.
fn member(session: &Session, cut: &Cut, identity: PeerIdentity) -> ReplicationOptions {
    let network = session.network.as_ref().unwrap();
    let mut options = ReplicationOptions::new(network.attach(identity).unwrap());
    options.gate = session.gate.clone();
    options.seed_peers = vec![Peer {
        identity: PeerIdentity::from_marker(session.marker, session.incarnation),
        addresses: Vec::new(),
    }];
    options.membership_domain_effect = Some(Arc::new(DomainRuleEffect {
        publication: publication_effect(cut),
        evaluated: Mutex::default(),
    }));
    options
}

fn installation(path: &Path) -> Installation {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let Some(Record::Resource(Resource::Installation(value))) =
        crate::records::Rows::new(&db, None)
            .get(&RecordKey::Subject(Subject::Installation))
            .unwrap()
    else {
        panic!("missing installation");
    };
    value
}

/// A refused edit can advance the log too. Check the actual committed
/// resource here, then compare the learner's persisted copy after shutdown.
async fn caught_up(session: &Session, learner: &SqliteStore, seq: u64) -> (u64, Installation) {
    let leader = session.store().unwrap();
    let version = installation(&session.path).version;
    let name = format!("Recovered installation {seq}");
    let command = crate::tests::command(
        crate::tests::operator(),
        seq,
        Some(version),
        Mutation::EditInstallation { name: name.clone() },
    );
    let Outcome::V1(Applied::Resource(Resource::Installation(edited))) =
        leader.propose(command).await.unwrap()
    else {
        panic!("installation edit was not applied");
    };
    assert_eq!(edited.version, version + 1);
    assert_eq!(edited.name, name);
    let through = leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    assert!(!learner.is_sole_voter().await.unwrap());
    (through, edited)
}

#[tokio::test]
async fn operator_configured_control_admits_the_rejoined_survivor_as_a_learner_across_restart() {
    let (candidate, source) = enrolled_pair(false).await;
    let originals = [frozen_bytes(&candidate), frozen_bytes(&source)];
    let (_work, cut, winner, published) = published_copies(&[&candidate, &source]).await;
    let expected = Expected::of(&cut, winner, &published.receipt).unwrap();
    let survivor = FencedSurvivor::of(&cut, winner).unwrap().unwrap();
    let previous = NodeActor {
        node_id: survivor.identity.node_id,
        incarnation: survivor.identity.incarnation,
    };
    let node = returning(&published.target, previous).unwrap();
    let id = node.next.node_id;
    let mut session = Session::open(&published, &cut, &expected).await.unwrap();

    // First the stage as it is: join, quarantine, promotion, then a refusal
    // because the role is absent.
    let mut report = Report::default();
    session.run(&node, &survivor, &mut report).await.unwrap();
    assert_eq!(report.get("rejoin_admission_rule"), Some("refused"));
    assert_eq!(
        report.get("rejoin"),
        Some("incomplete:control-role-not-restored")
    );

    // The operator configures the role at the row's current version and
    // incarnation, keeping its host roles.
    let before = session.row(id).unwrap();
    assert!(!before.cluster.roles.control);
    let others = session.others(id);
    let journal = fences(&session.path);
    let roster = session
        .store()
        .unwrap()
        .view()
        .await
        .unwrap()
        .committed
        .revision
        .unwrap();
    let roles = NodeRoles {
        control: true,
        host: before.cluster.roles.host.clone(),
    };
    let configured = session
        .store()
        .unwrap()
        .propose(crate::tests::command(
            crate::tests::operator(),
            0x7e_0002,
            Some(before.version),
            Mutation::ConfigureNode {
                node: node.next,
                name: None,
                roles: Some(roles.clone()),
                budgets: None,
                tenancy: None,
            },
        ))
        .await
        .unwrap();
    assert!(
        matches!(configured, Outcome::V1(Applied::Resource(_))),
        "{configured:?}"
    );
    let granted = session.row(id).unwrap();
    assert_eq!(granted.cluster.roles, roles);
    assert_eq!(granted.cluster.state, NodeState::Active);
    assert_eq!(actor(&granted), node.next);
    assert_eq!(session.others(id), others);
    assert_eq!(fences(&session.path), journal);

    // A genuinely empty learner of the recovered epoch, admitted through the
    // managed prepare and apply with a fresh CA and the enrolled key.
    let marker = StoreMarker {
        node_id: id,
        ..expected.marker
    };
    let identity = PeerIdentity::from_marker(marker, node.next.incarnation);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(STORE);
    let learner = crate::recovery::create_learner(
        RecoveryEntry::Enabled,
        &path,
        marker,
        member(&session, &cut, identity),
    )
    .await
    .unwrap();
    let intent = session.learner_intent(&node, 4, roster);
    let operation = intent.operation_id;
    *session.effect.evaluated.lock().unwrap() = None;
    let leader = session.store().unwrap();
    leader.prepare_membership(intent).await.unwrap();
    assert_eq!(
        session.effect.evaluated.lock().unwrap().take(),
        Some((node.next, true))
    );
    leader.apply_membership(operation, roster).await.unwrap();

    let (through, first) = caught_up(&session, &learner, 0x7e_0003).await;
    survivor.check(session.store().unwrap()).await.unwrap();
    learner.shutdown().await.unwrap();
    assert_eq!(installation(&path), first);
    assert_eq!(recovery_learner_key(&path), None);
    assert_eq!(committed_epoch(&path), expected.marker.epoch);
    let installed =
        raft_state::<snapshot::Meta>(&Connection::open(&path).unwrap(), snapshot::SNAPSHOT_META)
            .unwrap()
            .and_then(|meta| meta.last_log_id)
            .unwrap();
    assert!(installed.index >= published.receipt.membership.index);
    let admitted = session.row(id).unwrap();
    assert_eq!(nodes(&path)[&id], admitted);
    assert_eq!(fences(&path), journal);

    // Across a restart of both it is still a learner and still catches up,
    // and the surrendered copy stays excluded.
    session.close().await.unwrap();
    session.start().await.unwrap();
    let learner = SqliteStore::open_replicated(&path, marker, member(&session, &cut, identity))
        .await
        .unwrap();
    assert!(learner.health().await.unwrap().last_applied >= Some(through));
    assert_eq!(installation(&path), first);
    let (_, second) = caught_up(&session, &learner, 0x7e_0004).await;
    assert_eq!(second.version, first.version + 1);
    survivor.check(session.store().unwrap()).await.unwrap();
    learner.shutdown().await.unwrap();
    assert_eq!(installation(&path), second);
    session.close().await.unwrap();
    assert_eq!(nodes(&path)[&id].cluster.roles, roles);
    assert_eq!(fences(&path), journal);
    assert_eq!([frozen_bytes(&candidate), frozen_bytes(&source)], originals);
}
