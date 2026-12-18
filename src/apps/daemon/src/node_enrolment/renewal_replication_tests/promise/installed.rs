use super::*;
use crate::{
    node_enrolment::supervisor::sessions::{
        Client, Exact, Operation as SessionOperation, Reply as SessionReply,
    },
    remote_placement::PlacementReconciler,
};
use canaveral_domain::testing::compute::{vm_spec, VmExecutionPlan};
use canaveral_supervisor::{BootClock, Deadline};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[tokio::test]
#[ignore = "requires the hosted Linux KVM fixture"]
async fn installed_supervisors_keep_both_kvm_guests_running_in_a_two_voter_split() {
    let root =
        PathBuf::from(std::env::var_os("CANAVERAL_CI_VM_PROMISES").expect("KVM fixture root"));
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
    let targets = tracing_subscriber::filter::Targets::new()
        .with_target(
            "canaverald::node_enrolment::member::vm_sessions",
            tracing::Level::DEBUG,
        )
        .with_target(
            "canaverald::node_enrolment::first_placement",
            tracing::Level::DEBUG,
        )
        .with_target(
            "canaverald::node_enrolment::control::first_placement",
            tracing::Level::DEBUG,
        );
    let _ = tracing_subscriber::registry()
        .with(targets)
        .with(tracing_subscriber::fmt::layer().with_test_writer())
        .try_init();
    let _cluster = CLUSTER.lock().await;
    let simulation = LossVoters::with_failover(true);
    let voter_clock = tokio::spawn({
        let simulation = simulation.clone();
        async move {
            let mut last = tokio::time::Instant::now();
            loop {
                tokio::time::sleep(Duration::from_millis(1)).await;
                let now = tokio::time::Instant::now();
                let elapsed = u64::try_from((now - last).as_nanos()).unwrap();
                for clock in &simulation.now {
                    clock.fetch_add(elapsed, Ordering::AcqRel);
                }
                last = now;
            }
        }
    });
    let (mut voters, stores, network, checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::PromisePair(simulation.clone()),
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let old = elected(&voters, &stores, None).await;
    let leader = stores[old].as_ref();
    let controller = voters[old].subject.actor();
    assert!(leader.enable_vm_dispatch().await.unwrap());
    // The test fixes the scheduler capacity of each logical host. The
    // installed supervisors still launch real QEMU/KVM guests.
    let inventory = NodeInventory {
        platform: HostPlatform::Linux,
        architecture: std::env::consts::ARCH.into(),
        logical_cpus: 1,
        memory_bytes: 384 << 20,
        gpu_memory_bytes: None,
        reported_at: now(),
        disk: None,
        os_name: None,
        os_version: None,
        virtualisation: None,
        health: None,
    };
    let hosts = super::super::super::renewal_tests::enrol_vm_hosts_with_inventory(
        leader,
        operator,
        &voters[0].ca,
        inventory.clone(),
        2,
    )
    .await;
    let endpoints = [voters[0].address(), voters[1].address()];
    let mut launch = Vec::new();
    for (index, (key, issued)) in hosts.into_iter().enumerate() {
        let host = issued.subject;
        let object = super::super::super::renewal_tests::host_vm(host, 0);
        let plan = VmExecutionPlan {
            owner: operator,
            object,
            node: host.actor(),
            controller,
            architecture: std::env::consts::ARCH.into(),
            at: now(),
        };
        if index == 0 {
            for command in plan.tenant() {
                assert!(matches!(
                    leader.propose(command).await.unwrap(),
                    Outcome::V1(Applied::Resource(_))
                ));
            }
        }
        let mut spec = vm_spec(std::env::consts::ARCH);
        let PermanentConfig::Vm(vm) = &mut spec.workload else {
            unreachable!()
        };
        vm.resources.memory_bytes = 384 << 20;
        let View::Resource(Resource::Node(registered)) = leader
            .read(Query {
                actor: Actor::Internal,
                at: now(),
                kind: QueryKind::LocalNode {
                    node_id: host.node_id,
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("missing enrolled host")
        };
        assert!(matches!(
            leader
                .propose(Command::V2(CommandV2 {
                    actor: operator,
                    at: now(),
                    operation: operation(86_000 + index as u128),
                    if_match: Some(registered.version),
                    mutation: Mutation::ConfigureNode {
                        node: host.actor(),
                        name: None,
                        roles: None,
                        tenancy: None,
                        budgets: Some(NodeBudgets {
                            permanent: vm.resources,
                            ..Default::default()
                        }),
                    },
                }))
                .await
                .unwrap(),
            Outcome::V1(Applied::Resource(_))
        ));
        // Observe through the ordinary committed host path before offering work.
        assert!(matches!(
            leader
                .propose(Command::V2(CommandV2 {
                    actor: Actor::Node(host.actor()),
                    at: now(),
                    operation: None,
                    if_match: None,
                    mutation: Mutation::ObserveHost {
                        node: host.actor(),
                        inventory: inventory.clone(),
                        received_at: now(),
                        previous_revision: 0
                    },
                }))
                .await
                .unwrap(),
            Outcome::V1(Applied::Resource(_) | Applied::Empty)
        ));
        write_manifest(&root, index, &checkpoint, &plan, vm);
        assert!(matches!(
            propose(
                leader,
                None,
                operator,
                Mutation::CreateClusterVm {
                    object,
                    spec: Box::new(spec),
                    manager: PermanentManager::Direct,
                },
                operation(86_100 + index as u128)
            )
            .await
            .unwrap(),
            Applied::Resource(_)
        ));
        launch.push((key, issued));
    }
    let mut servers = Vec::new();
    for (voter, store) in voters.iter_mut().zip(stores.iter()) {
        servers.push(voter.serve_with(store.clone(), OrdinaryRenewal::LeaseAware));
    }
    let (probe, mut probes) = mesh::probe_channel();
    let control = stores[old].clone();
    let readback = tokio::spawn(async move {
        // Same mesh read-back boundary as the installed lifecycle fixture.
        let clock = BootClock::open().unwrap();
        while let Some((_, reply)) = probes.recv().await {
            let Ok(barrier) = control.leader_barrier().await else {
                continue;
            };
            let (boot, at) = clock.sample_non_decreasing().unwrap();
            let sampled = Duration::from_nanos(at.0);
            let _ = reply.send(Some(mesh::Grant {
                boot,
                sampled,
                deadline: sampled + Duration::from_secs(20),
                revision: Some(barrier.through.index),
                replicated: true,
                remaining_ms: 20_000,
            }));
        }
    });
    let sockets = [
        PathBuf::from("/run/canaveral-supervisor/renewal.sock"),
        PathBuf::from("/run/canaveral-supervisor-peer/renewal.sock"),
    ];
    let (first, second) = tokio::join!(connect_socket(&sockets[0]), connect_socket(&sockets[1]));
    let [(first, first_uid), (second, second_uid)] = [first, second];
    let clients = [first, second];
    let mut daemons = Vec::new();
    for ((socket, uid), (key, issued)) in
        sockets.into_iter().zip([first_uid, second_uid]).zip(launch)
    {
        let subject = issued.subject;
        let (watch, state) = tokio::sync::watch::channel(MemberState::vm_pair_fixture(
            issued.clone(),
            &checkpoint,
            endpoints.to_vec(),
        ));
        let probe = probe.clone();
        let driver = tokio::spawn(async move {
            member::vm_sessions::drive_with(state, &key, subject, probe, move || {
                Client::connect(socket.clone(), uid)
            })
            .await;
        });
        daemons.push((watch, issued, driver));
    }
    let mut reconciler = PlacementReconciler::new(controller);
    let exact = tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            reconciler.step(leader, true, None, None).await.unwrap();
            if let Some(first) = running(&clients[0]).await {
                if let Some(second) = running(&clients[1]).await {
                    break [first, second];
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    let exact = match exact {
        Ok(exact) => exact,
        Err(_) => {
            for (host, client) in clients.iter().enumerate() {
                eprintln!(
                    "host {host} inventory: {:?}",
                    client.call(SessionOperation::List { after: None }).await
                );
            }
            panic!("both installed supervisors must launch a KVM guest");
        }
    };
    assert_ne!(exact[0].execution.node, exact[1].execution.node);
    assert_ne!(
        exact[0].execution.execution_generation,
        exact[1].execution.execution_generation
    );
    let profile = LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredLab,
        evidence: "installed split test".into(),
        mesh_drain: None,
        executions: exact
            .iter()
            .map(|session| {
                (
                    session.execution.execution_generation,
                    ExecutionLossBounds {
                        slow_host_ppm: 1_000_000,
                        fast_controller_ppm: 1_000_000,
                        stop_host_ns: 8_000_000_000,
                        lost_host_ns: 0,
                        initiation_real_ns: 0,
                        controller_error_ns: 0,
                    },
                )
            })
            .collect(),
    };
    let authority = leader.leader_command_authority().await.unwrap();
    let receipt = leader
        .propose_leader_command(
            authority,
            Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 0,
                if_match: None,
                operation: operation(86_200),
                mutation: Mutation::SetLossTimingProfile {
                    profile: Box::new(profile),
                },
            }),
        )
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::V1(Applied::Empty));
    for store in &stores {
        wait_applied(std::slice::from_ref(store.as_ref()), receipt.applied.index).await;
    }
    for store in &stores {
        assert!(store.oldest_historical_loss_pin().await.unwrap().is_none());
    }
    let clock = BootClock::open().unwrap();
    split(&network, &voters, true);
    for (index, (watch, issued, _)) in daemons.iter().enumerate() {
        watch.send_replace(MemberState::vm_pair_fixture(
            issued.clone(),
            &checkpoint,
            vec![endpoints[index]],
        ));
    }
    let cut = clock.sample_non_decreasing().unwrap().1;
    println!("Cut both voters at boot time {cut:?}");
    tokio::time::timeout(Duration::from_secs(115), async {
        loop {
            let at = clock.sample_non_decreasing().unwrap().1;
            let mut renewed = true;
            for i in 0..2 {
                let deadline = live_deadline(&clients[i], exact[i]).await;
                assert!(
                    scope_populated(exact[i]),
                    "the original KVM scope must remain populated"
                );
                renewed &= deadline.sent > cut && deadline.due > at;
                if at.0 - cut.0 > LEASE_DURATION_NS {
                    println!(
                        "Host {i} still has its original scope at {at:?}, deadline {deadline:?}"
                    );
                }
            }
            // Every ordinary heartbeat sent before the cut would have expired.
            if at.0 - cut.0 > LEASE_DURATION_NS {
                assert!(renewed);
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("both guests must pass their ordinary lease horizon");
    for (index, voter) in voters.iter().enumerate() {
        assert!(
            has_reservation(voter, exact[index], cut),
            "voter {index} did not retain a post-cut reservation for its host"
        );
    }
    for store in &stores {
        for session in exact {
            assert!(store
                .recorded_protected_host_loss(session.execution.node)
                .await
                .unwrap()
                .is_none());
            assert!(store
                .stateless_replacement_receipt(session.execution.execution_generation)
                .await
                .unwrap()
                .is_none());
        }
    }
    // Heal before staging an uncommitted, durable loss on exactly one voter.
    // The following cut leaves the old execution alive to test its watchdog.
    split(&network, &voters, false);
    let pinned_side = elected(&voters, &stores, None).await;
    for (watch, issued, _) in &daemons {
        watch.send_replace(MemberState::vm_pair_fixture(
            issued.clone(),
            &checkpoint,
            Vec::new(),
        ));
    }
    let writer = stores[pinned_side].clone();
    let affected = exact[pinned_side].execution.node;
    let before_pin = live_deadline(&clients[pinned_side], exact[pinned_side]).await;
    let submit = stage_loss_pin(writer.clone(), &simulation, pinned_side, affected).await;
    let pinned_at = clock.sample_non_decreasing().unwrap().1;
    for (i, client) in clients.iter().enumerate() {
        assert!(live_deadline(client, exact[i]).await.due > pinned_at);
        assert!(scope_populated(exact[i]));
    }
    split(&network, &voters, true);
    // Both hosts now ask the same voter. Its clock and contact history are
    // identical for both targets, so only the pinned target should expire.
    for (watch, issued, _) in &daemons {
        watch.send_replace(MemberState::vm_pair_fixture(
            issued.clone(),
            &checkpoint,
            vec![endpoints[pinned_side]],
        ));
    }
    let survivor = 1 - pinned_side;
    println!("Cut both voters with host {pinned_side} pinned at {pinned_at:?}");
    tokio::time::timeout(Duration::from_secs(110), async {
        loop {
            let deadline = live_deadline(&clients[survivor], exact[survivor]).await;
            assert!(scope_populated(exact[survivor]));
            match clients[pinned_side]
                .call(SessionOperation::Observe {
                    exact: exact[pinned_side],
                })
                .await
                .unwrap()
            {
                SessionReply::Observation(session)
                    if session.state
                        == crate::node_enrolment::supervisor::sessions::State::Stopped =>
                {
                    assert_eq!(session.stop_evidence, Some(StopEvidence::ExitConfirmed));
                    assert!(!scope_populated(exact[pinned_side]));
                    let stopped = clock.sample_non_decreasing().unwrap().1;
                    assert!(stopped >= before_pin.due);
                    println!("Host {pinned_side} stopped at {stopped:?}; host {survivor} remains armed until {:?}", deadline.due);
                    assert!(deadline.sent > pinned_at);
                    break;
                }
                SessionReply::Live {
                    deadline: Some(deadline),
                    ..
                } => {
                    assert!(deadline.sent <= pinned_at);
                    assert!(deadline.due >= before_pin.due);
                }
                SessionReply::Observation(_) => {}
                reply => panic!("lost exact observation of the pinned VM: {reply:?}"),
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("only the pinned host must stop");
    assert!(has_reservation(
        &voters[pinned_side],
        exact[survivor],
        pinned_at
    ));
    assert!(!has_reservation(
        &voters[pinned_side],
        exact[pinned_side],
        pinned_at
    ));
    assert!(writer
        .recorded_protected_host_loss(affected)
        .await
        .unwrap()
        .is_none());
    assert!(writer.oldest_historical_loss_pin().await.unwrap().is_some());
    submit.abort();
    let _ = submit.await;
    drop(writer);

    for ((_, _, daemon), (client, session)) in daemons.into_iter().zip(clients.iter().zip(exact)) {
        daemon.abort();
        let _ = daemon.await;
        let _ = client.call(SessionOperation::Stop { exact: session }).await;
    }
    voter_clock.abort();
    let _ = voter_clock.await;
    readback.abort();
    let _ = readback.await;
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
    println!(
        "Both original KVM guests continued past the ordinary lease horizon, and only the pinned host stopped."
    );
}

fn has_reservation(voter: &TestVoter, exact: Exact, after: Instant) -> bool {
    let result = std::process::Command::new("sqlite3")
        .arg("-readonly")
        .args(["-cmd", ".timeout 3000"])
        .arg(voter.path())
        .arg("SELECT CAST(data AS TEXT) FROM raft_state WHERE key = 'promise_reservations'")
        .output()
        .expect("read the voter reservation journal");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let journal: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let execution = serde_json::to_value(exact.execution).unwrap();
    journal["reservations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hold| {
            let request = &hold["request"];
            request["execution"] == execution
                && request["sent"]["elapsed_nanos"].as_u64().unwrap() > after.0
        })
}

async fn stage_loss_pin(
    writer: Arc<SqliteStore>,
    simulation: &LossVoters,
    index: usize,
    affected: NodeActor,
) -> tokio::task::JoinHandle<()> {
    // The synthetic control clock makes only the test's loss preflight due.
    // The installed supervisor and QEMU watchdog keep their native clock.
    let target = || async {
        writer
            .loss_detector_state()
            .await
            .unwrap()
            .0
            .into_iter()
            .find(|row| row.node == affected)
            .expect("running protected VM")
    };
    let authority = writer.leader_command_authority().await.unwrap();
    let suspect = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let row = target().await;
            if row.liveness.suspect() {
                break row;
            }
            let mutation = Mutation::ObserveProtectedHostSilence {
                node: row.node,
                execution: row.execution,
                expected: row.liveness,
            };
            writer
                .propose_leader_command(
                    authority,
                    Command::V2(CommandV2 {
                        actor: Actor::Internal,
                        at: 0,
                        if_match: None,
                        operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
                        mutation,
                    }),
                )
                .await
                .unwrap();
        }
    })
    .await
    .expect("the target's ordinary contact did not stop");
    simulation.defer_confirmation[1 - index].store(true, Ordering::Release);
    let mutation = Mutation::DeclareProtectedHostLost {
        node: suspect.node,
        execution: suspect.execution,
        expected: suspect.liveness,
        profile_version: 1,
        close_authority: true,
    };
    let command = Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        if_match: None,
        operation: Some(canaveral_domain::loss_detector_operation(&mutation)),
        mutation,
    });
    // The first attempt installs the leader's timing anchor. The later
    // attempt can store a confirmation after the simulated wait.
    let _ = writer
        .propose_leader_command(authority, command.clone())
        .await;
    assert!(writer.oldest_historical_loss_pin().await.unwrap().is_none());
    simulation.now[index].fetch_add(4 * LEASE_DURATION_NS, Ordering::AcqRel);
    let submit = tokio::spawn({
        let writer = writer.clone();
        async move {
            let result = writer.propose_leader_command(authority, command).await;
            eprintln!("pending loss proposal returned {result:?}");
        }
    });
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Some(position) = writer.oldest_historical_loss_pin().await.unwrap() {
                let pins = writer.historical_loss_pins(position).await.unwrap();
                assert!(pins.iter().any(|pin| pin.subject == affected.into()));
                assert!(writer
                    .recorded_protected_host_loss(affected)
                    .await
                    .unwrap()
                    .is_none());
                break;
            }
            assert!(
                !submit.is_finished(),
                "loss proposal finished without a durable pending pin"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("durable pending loss pin");
    submit
}

fn write_manifest(
    root: &Path,
    index: usize,
    checkpoint: &Checkpoint,
    plan: &VmExecutionPlan,
    vm: &VmSpec,
) {
    let VmBoot::Linux { image } = &vm.boot else {
        unreachable!()
    };
    let pin = |name| {
        let path = root.join(name);
        let bytes = std::fs::read(&path).unwrap();
        serde_json::json!({"path": path, "digest": ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref()})
    };
    let console = std::env::var("CANAVERAL_CI_VM_CONSOLE").unwrap();
    let manifest = serde_json::json!({
        "checkpoint": checkpoint, "host": plan.node,
        "images": [{"project": plan.project(), "id": image.id, "media": {
            "architecture": vm.architecture, "disk": pin("disk"), "kernel": pin("kernel"), "initrd": pin("initrd"),
            "command_line": format!("console={console} rdinit=/init panic=-1")
        }}]
    });
    let path = root.join(format!("fixture/placement-{index}"));
    std::fs::write(
        path.with_extension("tmp"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::rename(path.with_extension("tmp"), path.with_extension("json")).unwrap();
}

async fn connect_socket(socket: &Path) -> (Client, u32) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(metadata) = std::fs::symlink_metadata(socket) {
                let uid = metadata.uid();
                if let Ok(client) = Client::connect(socket.to_owned(), uid).await {
                    break (client, uid);
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("installed supervisor socket")
}

async fn running(client: &Client) -> Option<Exact> {
    let SessionReply::Sessions { sessions, .. } = client
        .call(SessionOperation::List { after: None })
        .await
        .unwrap()
    else {
        return None;
    };
    let [session] = sessions.as_slice() else {
        return None;
    };
    (session.state == crate::node_enrolment::supervisor::sessions::State::Running)
        .then_some(session.exact)
}

async fn live_deadline(client: &Client, exact: Exact) -> Deadline {
    let SessionReply::Live {
        session,
        deadline: Some(deadline),
    } = client
        .call(SessionOperation::Observe { exact })
        .await
        .unwrap()
    else {
        panic!("the original session stopped during the split: {exact:?}");
    };
    assert_eq!(session.exact, exact);
    deadline
}

fn scope_populated(session: Exact) -> bool {
    let scope = format!(
        "/sys/fs/cgroup/canaveral.slice/canaveral-vm.slice/canaveral-vm-{}.scope/cgroup.events",
        session.execution.execution_generation
    );
    std::fs::read_to_string(scope)
        .is_ok_and(|events| events.lines().any(|line| line == "populated 1"))
}
