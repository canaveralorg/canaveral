//! Exercise the local VM lane with the adapter selected by composition.

use super::vm_reconciler;
use crate::workload_host::{
    DriverFault, DriverObservation, DriverOperation, DriverState, Execution, OperationStatus,
    WorkloadDriver,
};
use canaveral_domain::{
    testing::compute::{vm_object, VmExecutionPlan, VM_CPU_MILLICORES},
    *,
};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Default)]
struct FakeVm {
    creates: Arc<Mutex<Vec<DriverOperation>>>,
}

impl WorkloadDriver for FakeVm {
    async fn observe(
        &mut self,
        execution: Execution,
        pending: Option<DriverOperation>,
    ) -> Result<DriverObservation, DriverFault> {
        assert!(pending.is_none());
        Ok(DriverObservation {
            execution,
            state: DriverState::Unknown,
            sequence: 1,
            pending: OperationStatus::NotApplied,
            exits: 0,
            restarts: 0,
        })
    }

    async fn create(
        &mut self,
        operation: DriverOperation,
        spec: &PermanentSpec,
    ) -> Result<(), DriverFault> {
        assert!(matches!(spec.workload, PermanentConfig::Vm(_)));
        self.creates.lock().unwrap().push(operation);
        Ok(())
    }

    async fn seal_create(&mut self, _: DriverOperation) -> Result<(), DriverFault> {
        panic!("no create to seal")
    }

    async fn start(&mut self, _: DriverOperation) -> Result<(), DriverFault> {
        panic!("the fixture stops after create")
    }

    async fn stop(&mut self, _: DriverOperation) -> Result<(), DriverFault> {
        panic!("the fixture stops after create")
    }

    async fn destroy(&mut self, _: DriverOperation) -> Result<(), DriverFault> {
        panic!("the fixture stops after create")
    }
}

async fn apply(store: &MemoryStore, command: Command) -> Applied {
    let Outcome::V1(applied) = store.propose(command).await.unwrap();
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    applied
}

async fn commit(
    store: &MemoryStore,
    actor: Actor,
    mutation: Mutation,
    if_match: Option<Version>,
) -> Applied {
    apply(
        store,
        Command::V2(CommandV2 {
            actor,
            at: 1,
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"vm composition fixture"),
            }),
            if_match,
            mutation,
        }),
    )
    .await
}

#[tokio::test]
async fn composition_can_substitute_the_vm_driver() {
    let directory = tempfile::tempdir().unwrap();
    let store = MemoryStore::default();
    let setup = CredentialKind::Setup
        .verifier(&CredentialKind::Setup.generate().unwrap())
        .unwrap();
    let Applied::Resource(Resource::Node(local)) = commit(
        &store,
        Actor::Internal,
        Mutation::Initialise {
            control_only: false,
            lab_loss_timing: false,
            protected_host_failover: false,
            installation_id: Uuid::from_u128(10),
            node_id: Uuid::from_u128(11),
            installation_name: "Canaveral".into(),
            node_name: "fixture".into(),
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 2,
                memory_bytes: 4096,
                disk: None,
                os_name: None,
                os_version: None,
                health: None,
                gpu_memory_bytes: None,
                virtualisation: None,
                reported_at: 1,
            },
            operator_setup: SetupGrant {
                id: Uuid::from_u128(12),
                verifier: setup,
                expires_at: 1801,
            },
        },
        None,
    )
    .await
    else {
        panic!("bootstrap did not create its node");
    };
    let node = NodeActor {
        node_id: local.id,
        incarnation: local.cluster.incarnation,
    };
    let account_id = setup.setup_account_id();
    commit(
        &store,
        Actor::Setup(setup),
        Mutation::RedeemSetup {
            account_id,
            display_name: "Operator".into(),
            password: PasswordHash::prepare("fixture composition password").unwrap(),
        },
        None,
    )
    .await;
    let verifier = CredentialKind::Session
        .verifier(&CredentialKind::Session.generate().unwrap())
        .unwrap();
    let owner = Actor::Session(verifier);
    commit(
        &store,
        Actor::Internal,
        Mutation::SignIn {
            account_id,
            checked_version: 1,
            session_id: Uuid::new_v4(),
            verifier,
            expires_at: 1801,
        },
        None,
    )
    .await;

    let project = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };
    let plan = VmExecutionPlan {
        object: vm_object(project, Uuid::from_u128(3)),
        owner,
        controller: node,
        node,
        architecture: local.inventory.architecture.clone(),
        at: 1,
    };
    for command in plan.tenant() {
        apply(&store, command).await;
    }
    commit(
        &store,
        owner,
        Mutation::ConfigureNode {
            node,
            name: None,
            roles: Some(NodeRoles {
                control: true,
                host: [HostRole::Vm].into(),
            }),
            tenancy: Some(NodeTenancy::Dedicated {
                organisation_id: project.organisation_id,
            }),
            budgets: Some(NodeBudgets {
                permanent: Resources {
                    cpu_millicores: VM_CPU_MILLICORES,
                    ..Resources::default()
                },
                ..NodeBudgets::default()
            }),
        },
        Some(local.version),
    )
    .await;
    apply(&store, plan.create()).await;
    let View::CapacityLedger(ledger) = store
        .read(Query {
            actor: Actor::Internal,
            at: 1,
            kind: QueryKind::CapacityLedger { node },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("expected the configured node's capacity ledger");
    };
    apply(&store, plan.assign(ledger.revision)).await;
    apply(&store, plan.permit()).await;
    let view = || Query {
        actor: Actor::Node(node),
        at: 1,
        kind: QueryKind::PermanentExecution {
            object: plan.object,
            replica: 0,
        },
    };
    let View::PermanentExecution(before) = store.read(view()).await.unwrap().unwrap().value else {
        panic!("expected the placed execution");
    };
    assert!(before.runs.is_empty());
    let work = plan.placed(before.permit.unwrap()).work();
    let peers_before = store.fixture_outside_run_fingerprint(work);

    let driver = FakeVm::default();
    let creates = Arc::clone(&driver.creates);
    let mut vm = vm_reconciler(node, directory.path().join("journal"), driver);
    for _ in 0..15 {
        vm.step(&store).await.unwrap();
        if !creates.lock().unwrap().is_empty() {
            break;
        }
    }
    let create = {
        let calls = creates.lock().unwrap();
        let [create] = calls.as_slice() else {
            panic!("expected exactly one VM create, got {calls:?}");
        };
        *create
    };
    assert_eq!(create.execution, work);

    let View::PermanentExecution(after) = store.read(view()).await.unwrap().unwrap().value else {
        panic!("expected the dispatched execution");
    };
    let [run] = after.runs.as_slice() else {
        panic!("expected the committed VM run");
    };
    assert_eq!(run.work, create.execution);
    assert_eq!(run.first_dispatch, Some(create.id));
    let index = store
        .read(Query {
            actor: Actor::Node(node),
            at: 1,
            kind: QueryKind::PermanentRunScan { after: None },
        })
        .await
        .unwrap()
        .unwrap()
        .value;
    assert_eq!(
        index,
        View::PermanentRunScan {
            work: Some(work),
            next_after: Some(Uuid::from_u128(work.permit.id.into())),
        }
    );
    assert_eq!(store.fixture_outside_run_fingerprint(work), peers_before);
}
