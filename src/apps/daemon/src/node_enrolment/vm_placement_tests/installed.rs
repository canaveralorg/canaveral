use super::*;
use crate::{
    node_enrolment::supervisor::sessions::{
        Client, Operation as SessionOperation, Reply as SessionReply,
    },
    remote_placement::PlacementReconciler,
};
use canaveral_domain::testing::compute::{vm_spec, VmExecutionPlan};

#[tokio::test]
async fn installed_supervisor_creates_and_deletes_one_kvm_guest() {
    let Some(root) = std::env::var_os("CANAVERAL_CI_VM_LIFECYCLE") else {
        return;
    };
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
    let targets = tracing_subscriber::filter::Targets::new().with_target(
        "canaverald::node_enrolment::member::vm_sessions",
        tracing::Level::DEBUG,
    );
    let _ = tracing_subscriber::registry()
        .with(targets)
        .with(tracing_subscriber::fmt::layer().with_test_writer())
        .try_init();
    let root = std::path::PathBuf::from(root);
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
    let endpoint = listener.local_addr().unwrap();
    let inventory = canaverald::inventory(directory.path(), true).await.unwrap();
    let (key, issued) =
        enrol_vm_hosts_with_inventory(&store, operator, &authority, inventory.clone(), 1)
            .await
            .pop()
            .unwrap();
    let subject = issued.subject;
    let node = subject.actor();
    let state = MemberState::placement_fixture(endpoint, authority.certificate.clone(), issued)
        .with_placement_checkpoint(checkpoint.clone());
    let object = host_vm(subject, 0);
    let plan = VmExecutionPlan {
        owner: operator,
        object,
        node,
        controller: control.actor(),
        architecture: std::env::consts::ARCH.into(),
        at: now(),
    };
    for command in plan.tenant() {
        assert!(matches!(
            settle(&store, command).await,
            Applied::Resource(_)
        ));
    }
    let mut spec = vm_spec(std::env::consts::ARCH);
    let PermanentConfig::Vm(vm) = &mut spec.workload else {
        unreachable!();
    };
    vm.resources.memory_bytes = 384 << 20;
    let operation = || {
        let id = Uuid::new_v4();
        Some(Operation {
            id,
            fingerprint: Fingerprint::of(id.as_bytes()),
        })
    };
    let host = fixture_node(&store, subject.node_id).await;
    assert!(matches!(
        settle(
            &store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                operation: operation(),
                if_match: Some(host.version),
                mutation: Mutation::ConfigureNode {
                    node,
                    name: None,
                    roles: None,
                    tenancy: None,
                    budgets: Some(NodeBudgets {
                        permanent: vm.resources,
                        ..host.cluster.budgets
                    }),
                },
            }),
        )
        .await,
        Applied::Resource(_)
    ));
    assert!(matches!(
        settle(
            &store,
            Command::V2(CommandV2 {
                actor: Actor::Node(node),
                at: now(),
                operation: None,
                if_match: None,
                mutation: Mutation::ObserveHost {
                    node,
                    inventory,
                    received_at: now(),
                    previous_revision: 0
                },
            })
        )
        .await,
        Applied::Resource(_) | Applied::Empty
    ));

    let VmBoot::Linux { image } = &vm.boot else {
        unreachable!();
    };
    let pin = |name| {
        let path = root.join(name);
        let bytes = std::fs::read(&path).unwrap();
        serde_json::json!({"path": path, "digest": ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref()})
    };
    let console = std::env::var("CANAVERAL_CI_VM_CONSOLE").unwrap();
    let manifest = serde_json::json!({
        "checkpoint": checkpoint,
        "host": node,
        "images": [{
            "project": plan.project(), "id": image.id,
            "media": {"architecture": vm.architecture, "disk": pin("disk"), "kernel": pin("kernel"),
                "initrd": pin("initrd"), "command_line": format!("console={console} rdinit=/init panic=-1")}
        }]
    });
    let staged = root.join("fixture/placement.tmp");
    std::fs::write(&staged, serde_json::to_vec(&manifest).unwrap()).unwrap();
    std::fs::rename(staged, root.join("fixture/placement.json")).unwrap();
    let supervisor = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(client) = Client::installed().await {
                break client;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("installed supervisor socket");

    let lane = Arc::new(renewal::Lane::for_fixed_roster(&store).await.unwrap());
    let (stop, server) =
        serve_renewal_listener(listener, store.clone(), directory.path().to_owned(), lane);
    let (probe, mut probes) = mesh::probe_channel();
    let control_store = store.clone();
    let readback = tokio::spawn(async move {
        // Only the mesh read-back is substituted. The grant's minimum,
        // placement commands, mTLS and installed supervisor are real.
        let clock = BootClock::open().unwrap();
        let mut withhold_first = true;
        while let Some((issuer, reply)) = probes.recv().await {
            assert_eq!(issuer, control.node_id);
            if std::mem::take(&mut withhold_first) {
                // Drop the first read-back after admission. The daemon must reuse
                // the same supervisor reservation and request.
                continue;
            }
            let revision = control_store.leader_barrier().await.unwrap().through.index;
            let (boot, at) = clock.sample_non_decreasing().unwrap();
            let sampled = Duration::from_nanos(at.0);
            let _ = reply.send(Some(mesh::Grant {
                boot,
                sampled,
                deadline: sampled + Duration::from_secs(20),
                revision: Some(revision),
                replicated: true,
                remaining_ms: 20_000,
            }));
        }
    });
    let (_latest, watcher) = tokio::sync::watch::channel(state);
    let key = Arc::new(key);
    let start_daemon = || {
        let watcher = watcher.clone();
        let key = key.clone();
        let probe = probe.clone();
        tokio::spawn(async move { member::vm_sessions::drive(watcher, &key, subject, probe).await })
    };
    let driver = start_daemon();

    let created = settle(
        &store,
        Command::V2(CommandV2 {
            actor: operator,
            at: now(),
            operation: operation(),
            if_match: None,
            mutation: Mutation::CreateClusterVm {
                object,
                spec: Box::new(spec),
                manager: PermanentManager::Direct,
            },
        }),
    )
    .await;
    assert!(matches!(created, Applied::Resource(_)), "{created:?}");
    let mut reconciler = PlacementReconciler::new(control.actor());
    let observed = || async {
        store
            .read(Query {
                actor: operator,
                at: now(),
                kind: QueryKind::Get(Subject::Object(object)),
            })
            .await
            .unwrap()
            .map(|view| view.value)
    };
    let running = tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            reconciler.step(&store, true, None, None).await.unwrap();
            if let Ok(View::Resource(Resource::Permanent(vm))) = observed().await {
                if vm.observed.iter().any(|r| r.state == ReplicaState::Ready) {
                    break vm.version;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    let version = match running {
        Ok(version) => version,
        Err(_) => {
            let committed = store
                .read(Query {
                    actor: Actor::Node(control.actor()),
                    at: now(),
                    kind: QueryKind::PermanentExecution { object, replica: 0 },
                })
                .await;
            let sessions = supervisor
                .call(SessionOperation::List { after: None })
                .await;
            panic!("QEMU did not report ready: committed={committed:?}, supervisor={sessions:?}");
        }
    };
    let SessionReply::Sessions { sessions, .. } = supervisor
        .call(SessionOperation::List { after: None })
        .await
        .unwrap()
    else {
        panic!("missing supervisor inventory");
    };
    let [session] = sessions.as_slice() else {
        panic!("expected exactly one QEMU execution");
    };
    let generation = session.exact.execution.execution_generation;
    let scope = format!("/sys/fs/cgroup/canaveral.slice/canaveral-vm.slice/canaveral-vm-{generation}.scope/cgroup.events");
    assert!(std::fs::read_to_string(&scope)
        .unwrap()
        .lines()
        .any(|line| line == "populated 1"));
    let exact = session.exact;
    let SessionReply::Live {
        deadline: Some(before),
        ..
    } = supervisor
        .call(SessionOperation::Observe { exact })
        .await
        .unwrap()
    else {
        panic!("missing supervisor deadline");
    };
    driver.abort();
    assert!(driver.await.unwrap_err().is_cancelled());
    let driver = start_daemon();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(SessionReply::Live {
                session,
                deadline: Some(after),
            }) = supervisor.call(SessionOperation::Observe { exact }).await
            {
                if after.due.0 > before.due.0 {
                    assert_eq!(session.exact, exact);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("restarted daemon renewed the original scoped execution");
    assert!(matches!(
        settle(
            &store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                operation: operation(),
                if_match: Some(version),
                mutation: Mutation::DeletePermanent { object },
            })
        )
        .await,
        Applied::Resource(_)
    ));
    tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            match reconciler.step(&store, true, None, None).await {
                Ok(_) | Err(Failure::Api(ErrorCode::NotFound)) => {}
                Err(error) => panic!("delete reconciliation failed: {error:?}"),
            }
            let retired = matches!(supervisor.call(SessionOperation::List { after: None }).await,
                Ok(SessionReply::Sessions { sessions, .. }) if sessions.is_empty());
            if retired && matches!(observed().await, Err(ErrorCode::NotFound)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("VM delete committed after exact stop and retirement");
    assert!(!std::fs::read_to_string(scope)
        .is_ok_and(|events| events.lines().any(|line| line == "populated 1")));
    println!("One KVM guest was created, started, scoped, deleted and retired through the installed supervisor.");
    driver.abort();
    readback.abort();
    stop.send(()).unwrap();
    server.await.unwrap();
}
