use super::*;
use crate::{api::build_state, auth, ApiConfig, ChangeSignal, ControlSetReport, Limits};
use std::os::unix::net::UnixListener;

async fn fixture(dir: &Path, boot: Uuid) -> (Arc<State<MemoryStore>>, Actor, NodeActor) {
    let store = Arc::new(MemoryStore::default());
    let bootstrap = crate::initialise(&*store, dir, "Test", "Local", false)
        .await
        .unwrap();
    let node = bootstrap.node.actor();
    let setup = CredentialKind::Setup
        .verifier(&bootstrap.setup_credential.unwrap())
        .unwrap();
    let account_id = setup.setup_account_id();
    let verifier = CredentialKind::Session
        .verifier(&auth::generate(CredentialKind::Session).unwrap())
        .unwrap();
    for (actor, mutation) in [
        (
            Actor::Setup(setup),
            Mutation::RedeemSetup {
                account_id,
                display_name: "Operator".into(),
                password: PasswordHash::prepare("Canaveral power test password").unwrap(),
            },
        ),
        (
            Actor::Internal,
            Mutation::SignIn {
                account_id,
                checked_version: 1,
                session_id: Uuid::new_v4(),
                verifier,
                expires_at: now() + 1800,
            },
        ),
    ] {
        let operation = crate::reconcile::operation_id(&mutation).1;
        let result = store
            .propose(Command::V2(CommandV2 {
                actor,
                at: now(),
                if_match: None,
                operation: Some(operation),
                mutation,
            }))
            .await
            .unwrap();
        assert!(!matches!(result, Outcome::V1(Applied::Rejected(_))));
    }
    let diagnostics = Diagnostics {
        node_id: node.node_id,
        incarnation: node.incarnation,
        host_enabled: true,
        node_power: Some(NodePower::open(dir, dir, boot).unwrap()),
        started: std::time::Instant::now(),
        hostname_resolver: Arc::new(crate::api::hostname::SystemResolver),
        health: |_| Box::pin(async { Err(StoreError::Unavailable) }),
        acme_directory: crate::acme::Directory::default(),
        control_set: Some(|_| {
            Box::pin(async {
                let id = crate::NodeIdentity::TRANSIENT_NODE_ID;
                Ok(ControlSetReport {
                    current: ControlSetConfirmation {
                        leader: id,
                        epoch: 1,
                        term: 1,
                        index: 1,
                        voter_sets: vec![[id].into_iter().collect()],
                    },
                    pending: None,
                    awaiting_confirmation: vec![],
                    progress: vec![],
                })
            })
        }),
        enrolment_address: None,
        join_material: None,
        output: None,
        membership: None,
    };
    let state = build_state(
        store,
        ApiConfig {
            origin: "http://127.0.0.1".into(),
            secure: false,
            limits: Limits::default(),
            change_signal: ChangeSignal::default(),
        },
        None,
        Some(diagnostics),
    )
    .await
    .unwrap();
    (state, Actor::Session(verifier), node)
}

#[tokio::test]
async fn power_replay_dispatches_once_and_never_targets_another_boot_or_node() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let reboot = UnixListener::bind(dir.join("reboot.sock")).unwrap();
    let _shutdown = UnixListener::bind(dir.join("shutdown.sock")).unwrap();
    let boot_id = Uuid::new_v4();
    let (state, actor, node) = fixture(dir, boot_id).await;
    let operation = Uuid::new_v4();
    let body = Request {
        action: ActionKind::Reboot,
        boot_id,
    };
    let post = |id, body| request(state.clone(), actor, id, operation, body);
    assert_eq!(
        post(Uuid::new_v4(), body).await.unwrap_err().0,
        ErrorCode::NotFound
    );
    assert_eq!(
        post(
            node.node_id,
            Request {
                boot_id: Uuid::new_v4(),
                ..body
            }
        )
        .await
        .unwrap_err()
        .0,
        ErrorCode::VersionConflict
    );
    let (first, second) = tokio::join!(post(node.node_id, body), post(node.node_id, body));
    assert_eq!(first.unwrap().status(), StatusCode::ACCEPTED);
    assert_eq!(second.unwrap().status(), StatusCode::ACCEPTED);
    assert_eq!(
        post(
            node.node_id,
            Request {
                action: ActionKind::Shutdown,
                ..body
            }
        )
        .await
        .unwrap_err()
        .0,
        ErrorCode::OperationConflict
    );
    reboot.set_nonblocking(true).unwrap();
    reboot.accept().unwrap();
    assert_eq!(
        reboot.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let reopened = NodePower::open(dir, dir, Uuid::new_v4()).unwrap();
    let last = *reopened.last.lock().await;
    let record = last.unwrap();
    assert!(reopened
        .replay(last, record.receipt, record.account)
        .unwrap());
    assert_eq!(
        reopened.replay(
            last,
            Receipt {
                boot_id: reopened.boot,
                ..record.receipt
            },
            record.account
        ),
        Err(ErrorCode::OperationConflict)
    );
    assert!(
        local_state(&*state.store, node)
            .await
            .unwrap()
            .0
            .placement
            .draining
    );
    release(&*state.store, node, record).await;
    assert!(
        !local_state(&*state.store, node)
            .await
            .unwrap()
            .0
            .placement
            .draining
    );
}

#[tokio::test]
async fn failed_dispatch_releases_its_own_hold_and_cannot_replay_as_success() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let _reboot = UnixListener::bind(dir.join("reboot.sock")).unwrap();
    drop(UnixListener::bind(dir.join("shutdown.sock")).unwrap());
    let boot_id = Uuid::new_v4();
    let (state, actor, node) = fixture(dir, boot_id).await;
    let id = Uuid::new_v4();
    let post = || {
        request(
            state.clone(),
            actor,
            node.node_id,
            id,
            Request {
                boot_id,
                action: ActionKind::Shutdown,
            },
        )
    };
    assert_eq!(post().await.unwrap_err().0, ErrorCode::Unavailable);
    assert_eq!(post().await.unwrap_err().0, ErrorCode::NodeNotActive);
    let (cluster, ledger) = local_state(&*state.store, node).await.unwrap();
    assert!(!cluster.placement.draining);
    let reopened = NodePower::open(dir, dir, boot_id).unwrap();
    let mut record = reopened.last.lock().await.unwrap();
    record.stage = Stage::Preparing;
    record.drain_revision = ledger.revision + 1;
    assert_eq!(
        reopened.replay(Some(record), record.receipt, record.account),
        Err(ErrorCode::Unavailable)
    );
    // Another writer wins this revision. A crash during our admission must
    // not release that writer's maintenance hold when the daemon restarts.
    set_drain(&*state.store, node, ledger.revision, true, Uuid::new_v4())
        .await
        .unwrap();
    assert!(set_drain(&*state.store, node, ledger.revision, true, id)
        .await
        .is_err());
    release(&*state.store, node, record).await;
    assert!(
        local_state(&*state.store, node)
            .await
            .unwrap()
            .0
            .placement
            .draining
    );
}

#[test]
fn power_requires_an_idle_active_unfenced_node_and_an_exact_hold() {
    let mut cluster = NodeCluster::default();
    let mut ledger = CapacityLedger::default();
    assert!(idle(&cluster, &ledger));
    ledger.volume_copies.insert(Uuid::new_v4(), 1);
    assert!(!idle(&cluster, &ledger));
    ledger.volume_copies.clear();
    cluster.placement.fenced = true;
    assert!(!idle(&cluster, &ledger));
    cluster.placement.fenced = false;
    cluster.placement.draining = true;
    assert!(!may_restore(&cluster, &ledger, ledger.revision + 1));
    cluster.state = NodeState::Removed;
    assert!(!idle(&cluster, &ledger));
}
