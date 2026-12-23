use super::*;
use canaveral_domain::ProjectScope;
use canaveral_domain::{
    testing::{
        advance_memory_fixture_clock,
        journal::{first_release_journal, operator_session, INSTALLATION_ID, NODE_ID, START},
        tick_to,
    },
    Collection, EphemeralKind, EphemeralLease, EphemeralRequest, EphemeralSpec, HostPlatform,
    HostRole, ImageSource, MemoryStore, NodeBudgets, NodeRoles, NodeTenancy, Object, Resources,
    Store, Subject, WorkloadKind,
};
use canaveral_store::{OpenOptions, SqliteStore};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

const NODE: NodeActor = NodeActor {
    node_id: NODE_ID,
    incarnation: 1,
};
const CPU: Resources = Resources {
    cpu_millicores: 100,
    memory_bytes: 0,
    disk_bytes: 0,
    gpu_memory_bytes: 0,
};

struct Fixture<S = MemoryStore> {
    store: S,
    actor: NodeActor,
    gate: Result<(), ErrorCode>,
    offer: Option<EphemeralAdmission>,
    before_commit: Mutex<Option<Command>>,
    lose_commit_reply: AtomicBool,
    proposals: Mutex<Vec<Mutation>>,
}

impl<S: Store> Control for Fixture<S> {
    fn actor(&self) -> NodeActor {
        self.actor
    }

    async fn check(&self) -> ReadResult<()> {
        Ok(self.gate)
    }

    async fn read(&self, query: Query) -> ReadResult<View> {
        Ok(self.store.read(query).await?.map(|reply| reply.value))
    }

    async fn verified_offer(&self, expected: EphemeralAdmission) -> StorageResult<bool> {
        Ok(self.offer == Some(expected))
    }

    async fn commit(&self, command: Command) -> StorageResult<Outcome> {
        let Command::V2(body) = &command;
        assert_eq!(body.actor, Actor::Node(self.actor));
        self.proposals.lock().unwrap().push(body.mutation.clone());
        let race = self.before_commit.lock().unwrap().take();
        if let Some(race) = race {
            assert!(matches!(
                self.store.propose(race).await?,
                Outcome::V1(Applied::Resource(_))
            ));
        }
        let outcome = self.store.propose(command).await?;
        if self.lose_commit_reply.swap(false, Ordering::Relaxed) {
            return Err(StoreError::Unavailable);
        }
        Ok(outcome)
    }
}

impl Fixture {
    async fn new(slots: u64) -> Self {
        Self::new_on(slots, HostPlatform::Linux).await
    }

    async fn new_on(slots: u64, platform: HostPlatform) -> Self {
        Self::seed(MemoryStore::default(), slots, platform).await
    }
}

impl<S: Store> Fixture<S> {
    fn with_store(store: S) -> Self {
        Self {
            store,
            actor: NODE,
            gate: Ok(()),
            offer: None,
            before_commit: Mutex::default(),
            lose_commit_reply: AtomicBool::default(),
            proposals: Mutex::default(),
        }
    }

    async fn seed(store: S, slots: u64, platform: HostPlatform) -> Self {
        let fixture = Self::with_store(store);
        for mut entry in first_release_journal().into_iter().take(3) {
            let Command::V2(body) = &mut entry.command;
            if let Mutation::Initialise { inventory, .. } = &mut body.mutation {
                inventory.platform = platform;
            }
            assert!(matches!(
                fixture.store.propose(entry.command).await.unwrap(),
                Outcome::V1(Applied::Resource(_) | Applied::Session(_))
            ));
        }
        fixture
            .write(
                operator_session(),
                Some(1),
                Mutation::ConfigureNode {
                    node: NODE,
                    name: None,
                    tenancy: None,
                    roles: Some(NodeRoles {
                        control: true,
                        host: [HostRole::Vm].into(),
                    }),
                    budgets: Some(NodeBudgets {
                        ephemeral: Resources {
                            cpu_millicores: CPU.cpu_millicores * slots,
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                },
            )
            .await;
        fixture
    }

    async fn project(&self, id: u128) -> ProjectScope {
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(id),
            project_id: Uuid::from_u128(id + 1),
        };
        self.write(
            operator_session(),
            None,
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Fixture organisation".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
        )
        .await;
        self.write(
            operator_session(),
            None,
            Mutation::CreateProject {
                project,
                name: "Fixture project".into(),
                first_owner_id: Uuid::new_v4(),
            },
        )
        .await;
        project
    }

    async fn enqueue(&self, project: ProjectScope, id: u128) -> EphemeralExpiryTarget {
        self.enqueue_kind(
            project,
            id,
            EphemeralKind::LinuxSandbox,
            WorkloadKind::General,
        )
        .await
    }

    async fn enqueue_kind(
        &self,
        project: ProjectScope,
        id: u128,
        kind: EphemeralKind,
        workload_kind: WorkloadKind,
    ) -> EphemeralExpiryTarget {
        let request_id = Uuid::from_u128(id);
        let Resource::Ephemeral(request) = self
            .write(
                operator_session(),
                None,
                Mutation::SubmitEphemeral {
                    project,
                    request_id,
                    spec: EphemeralSpec {
                        kind,
                        image: "fixture:1".into(),
                        image_source: ImageSource::Installation,
                        architecture: "aarch64".into(),
                        workload_kind,
                        resources: CPU,
                        duration_seconds: 10,
                        access: Default::default(),
                        priority: 1,
                        preemptible: true,
                        queue_deadline: START + 100,
                    },
                },
            )
            .await
        else {
            panic!("submit did not return a request");
        };
        assert_eq!(request.state, EphemeralState::Waiting);
        EphemeralExpiryTarget {
            project,
            request_id,
            generation: request.generation,
        }
    }

    async fn write(&self, actor: Actor, if_match: Option<u64>, mutation: Mutation) -> Resource {
        let outcome = self
            .store
            .propose(command(actor, if_match, mutation))
            .await
            .unwrap();
        let Outcome::V1(Applied::Resource(value)) = outcome else {
            panic!("expected resource, got {outcome:?}");
        };
        value
    }

    async fn request(
        &self,
        target: EphemeralExpiryTarget,
    ) -> (EphemeralState, Option<EphemeralLease>) {
        let request = self.committed_request(target).await;
        (request.state, request.lease)
    }

    async fn committed_request(&self, target: EphemeralExpiryTarget) -> EphemeralRequest {
        let subject = Subject::Object(Object {
            collection: Collection::Ephemeral {
                project: target.project,
            },
            id: target.request_id,
        });
        let View::Resource(Resource::Ephemeral(request)) =
            read(self, operator_session(), QueryKind::Get(subject))
                .await
                .unwrap()
        else {
            panic!("missing request");
        };
        *request
    }

    async fn offer_for(&mut self, target: EphemeralExpiryTarget) {
        let View::EphemeralAdmission(Some(plan)) =
            read(self, Actor::Node(NODE), QueryKind::PlanEphemeralAdmission)
                .await
                .unwrap()
        else {
            panic!("missing admission plan");
        };
        assert_eq!(
            (plan.project, plan.request_id, plan.generation, plan.node),
            (target.project, target.request_id, target.generation, NODE)
        );
        self.offer = Some(plan);
    }
}

fn command(actor: Actor, if_match: Option<u64>, mutation: Mutation) -> Command {
    let id = Uuid::new_v4();
    Command::V2(CommandV2 {
        actor,
        at: 0,
        operation: Some(Operation {
            id,
            fingerprint: Fingerprint::of(id.as_bytes()),
        }),
        if_match,
        mutation,
    })
}

#[tokio::test]
async fn one_admission_per_step_follows_the_committed_fair_order() {
    let mut scheduler = Scheduler::default();
    use EphemeralState::{Admitted, Waiting};
    let mut fixture = Fixture::new(4).await;
    let a = fixture.project(100).await;
    let b = fixture.project(200).await;
    let first = fixture.enqueue(a, 50).await;
    let second = fixture.enqueue(a, 51).await;
    let third = fixture.enqueue(b, 52).await;

    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoVerifiedOffer
    );
    assert!(fixture.proposals.lock().unwrap().is_empty());
    fixture.offer_for(first).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(first).await.0, Admitted);
    assert_eq!(fixture.request(second).await.0, Waiting);
    assert_eq!(fixture.request(third).await.0, Waiting);

    // The other organisation gets its turn before the first organisation's
    // older second request.
    fixture.offer_for(third).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(third).await.0, Admitted);
    assert_eq!(fixture.request(second).await.0, Waiting);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn changed_candidate_is_replanned_on_the_next_step() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    let second = fixture.enqueue(project, 51).await;
    fixture.offer_for(first).await;
    *fixture.before_commit.get_mut().unwrap() = Some(command(
        operator_session(),
        None,
        Mutation::CancelEphemeral {
            project,
            request_id: first.request_id,
            generation: first.generation,
        },
    ));
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::CandidateChanged
    );
    assert_eq!(fixture.request(first).await.0, EphemeralState::Cancelled);
    assert_eq!(fixture.request(second).await.0, EphemeralState::Waiting);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 1);
    fixture.offer_for(second).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn expiry_is_bounded_and_capacity_waits_for_confirmed_cleanup() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    let second = fixture.enqueue(project, 51).await;
    fixture.offer_for(first).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    let lease = fixture.request(first).await.1.unwrap();
    tick_to(&fixture.store, lease.deadline - 1).await;
    let result = scheduler.step(&fixture).await.unwrap();
    assert_eq!(result.expired, 0);
    assert_eq!(result.admission, Admission::NoCandidate);
    assert_eq!(fixture.request(second).await.0, EphemeralState::Waiting);

    tick_to(&fixture.store, lease.deadline).await;
    let result = scheduler.step(&fixture).await.unwrap();
    assert_eq!(result.examined, 2);
    assert_eq!(result.expired, 1);
    assert_eq!(result.admission, Admission::NoCandidate);
    let expired = fixture.request(first).await;
    assert_eq!(expired.0, EphemeralState::Expired);
    assert_eq!(expired.1.unwrap().id, lease.id);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 2);

    let destroyed = fixture
        .store
        .propose(command(
            Actor::Node(NODE),
            None,
            Mutation::DestroyEphemeral {
                project,
                request_id: first.request_id,
                generation: first.generation,
                lease_id: lease.id,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(destroyed, Outcome::V1(Applied::Recorded { .. })));
    assert_eq!(fixture.request(first).await.0, EphemeralState::Destroyed);
    fixture.offer_for(second).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn expiry_pages_resume_and_rescan_committed_leases_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let store = SqliteStore::create(
        &path,
        OpenOptions {
            installation_id: Some(INSTALLATION_ID),
            node_id: Some(NODE_ID),
        },
    )
    .await
    .unwrap();
    let mut fixture = Fixture::seed(store, 9, HostPlatform::Linux).await;
    let project = fixture.project(100).await;
    let mut requests = Vec::new();
    let later = START + 60;
    for id in 1..=9 {
        let target = fixture.enqueue(project, 50 + id).await;
        fixture.offer_for(target).await;
        fixture
            .write(
                Actor::Node(NODE),
                None,
                Mutation::AdmitEphemeral {
                    expected: fixture.offer.unwrap(),
                    lease_id: Uuid::from_u128(id),
                },
            )
            .await;
        if id <= 7 {
            fixture
                .write(
                    operator_session(),
                    None,
                    Mutation::RenewEphemeral {
                        project,
                        request_id: target.request_id,
                        generation: target.generation,
                        deadline: later,
                    },
                )
                .await;
        } else if id == 8 {
            fixture
                .write(
                    operator_session(),
                    None,
                    Mutation::ReleaseEphemeral {
                        project,
                        request_id: target.request_id,
                        generation: target.generation,
                    },
                )
                .await;
        }
        requests.push(target);
    }
    for id in 70..79 {
        fixture.enqueue(project, id).await;
    }
    let due = requests[8];
    let deadline = fixture.request(due).await.1.unwrap().deadline;
    tick_to(&fixture.store, deadline).await;

    let mut scheduler = Scheduler::default();
    let first = scheduler.step(&fixture).await.unwrap();
    assert_eq!((first.examined, first.expired), (16, 0));
    assert_eq!(fixture.request(due).await.0, EphemeralState::Admitted);
    fixture.store.shutdown().await.unwrap();

    let store = SqliteStore::open(&path, OpenOptions::default())
        .await
        .unwrap();
    let fixture = Fixture::with_store(store);
    let mut scheduler = Scheduler::default();
    assert_eq!(scheduler.step(&fixture).await.unwrap(), first);
    fixture.lose_commit_reply.store(true, Ordering::Relaxed);
    assert_eq!(
        scheduler.step(&fixture).await,
        Err(Failure::Store(StoreError::Unavailable))
    );
    let second = scheduler.step(&fixture).await.unwrap();
    assert_eq!((second.examined, second.expired), (2, 0));
    assert_eq!(fixture.request(due).await.0, EphemeralState::Expired);
    assert_eq!(
        fixture.request(requests[7]).await.0,
        EphemeralState::Released
    );

    tick_to(&fixture.store, later).await;
    let wrapped = scheduler.step(&fixture).await.unwrap();
    assert_eq!((wrapped.examined, wrapped.expired), (16, 7));
    assert_eq!(scheduler.step(&fixture).await.unwrap().expired, 0);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 8);
    fixture.store.shutdown().await.unwrap();
}

#[tokio::test]
async fn expires_a_waiting_generation_beyond_clock_maintenance_batch() {
    let mut scheduler = Scheduler::default();
    let fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    for id in 1..=32 {
        fixture.enqueue(project, id).await;
    }
    let waiting = fixture.enqueue(project, 33).await;
    let deadline = fixture.committed_request(waiting).await.spec.queue_deadline;
    advance_memory_fixture_clock(&fixture.store, deadline);
    assert_eq!(fixture.request(waiting).await.0, EphemeralState::Waiting);

    let result = scheduler.step(&fixture).await.unwrap();
    assert_eq!(result.expired, 1);
    assert_eq!(result.admission, Admission::NoCandidate);
    assert_eq!(
        fixture.request(waiting).await.0,
        EphemeralState::DeadlinePassed
    );
}

#[tokio::test]
async fn unavailable_clock_or_stale_control_refuses_scheduler_writes() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    fixture.offer_for(first).await;
    fixture.gate = Err(ErrorCode::EphemeralClockUnavailable);
    assert_eq!(
        scheduler.step(&fixture).await,
        Err(Failure::Rejected(ErrorCode::EphemeralClockUnavailable))
    );
    fixture.gate = Ok(());
    assert_eq!(
        read(
            &fixture,
            Actor::Internal,
            QueryKind::ScanEphemeralExpiry(EphemeralExpiryCursor::default()),
        )
        .await,
        Err(Failure::Rejected(ErrorCode::Unauthenticated))
    );
    fixture.actor.incarnation += 1;
    assert_eq!(
        scheduler.step(&fixture).await,
        Err(Failure::Rejected(ErrorCode::StaleIncarnation))
    );
    assert!(fixture.proposals.lock().unwrap().is_empty());
    assert_eq!(fixture.request(first).await.0, EphemeralState::Waiting);
}

#[tokio::test]
async fn expired_ios_lease_holds_capacity_until_native_removal_is_confirmed() {
    use crate::compute::ios::{assignment_context, remove_ended, remove_with};
    use canaveral_mobile::{
        Arch, Assignment, Code, Ended, IosConfig, IosDevice, IosDriver, MobileError,
    };

    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new_on(1, HostPlatform::Macos).await;
    let project = fixture.project(100).await;
    let View::Resource(Resource::Node(node)) = read(
        &fixture,
        operator_session(),
        QueryKind::Get(Subject::Object(Object {
            collection: Collection::Nodes,
            id: NODE.node_id,
        })),
    )
    .await
    .unwrap() else {
        panic!("missing host node");
    };
    fixture
        .write(
            operator_session(),
            Some(node.version),
            Mutation::ConfigureNode {
                node: NODE,
                name: None,
                tenancy: Some(NodeTenancy::Dedicated {
                    organisation_id: project.organisation_id,
                }),
                roles: Some(NodeRoles {
                    control: true,
                    host: [HostRole::MobileDevice].into(),
                }),
                budgets: None,
            },
        )
        .await;
    let first = fixture
        .enqueue_kind(
            project,
            50,
            EphemeralKind::MobileDevice,
            WorkloadKind::IosSimulator,
        )
        .await;
    let next = fixture
        .enqueue_kind(
            project,
            51,
            EphemeralKind::MobileDevice,
            WorkloadKind::IosSimulator,
        )
        .await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoVerifiedOffer
    );
    fixture.offer_for(first).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    let admitted = fixture.committed_request(first).await;
    let lease = admitted.lease.unwrap();
    let assignment = Assignment {
        machine_id: lease.id,
        lease: lease.id,
        context: assignment_context(&admitted),
        arch: Arch::Arm64,
        device: IosDevice {
            runtime: "com.apple.CoreSimulator.SimRuntime.iOS-27-2".into(),
            device_type: "com.apple.CoreSimulator.SimDeviceType.iPhone-17e".into(),
        },
        resources: canaveral_mobile::Resources {
            cpu: 1,
            memory_mib: 2048,
            disk_gib: 16,
        },
    };
    let untouched = |_: &Assignment<IosDevice>, _, _| panic!("the driver must stay untouched");
    assert!(remove_with(NODE, &admitted, &assignment, untouched)
        .unwrap()
        .is_none());
    tick_to(&fixture.store, lease.deadline).await;
    assert_eq!(scheduler.step(&fixture).await.unwrap().expired, 1);
    let expired = fixture.committed_request(first).await;
    assert_eq!(expired.state, EphemeralState::Expired);
    let different_node = NodeActor {
        incarnation: NODE.incarnation + 1,
        ..NODE
    };
    assert_eq!(
        remove_with(different_node, &expired, &assignment, untouched)
            .unwrap_err()
            .code,
        Code::Ownership
    );
    let mut different_assignment = assignment.clone();
    different_assignment.context = assignment_context(&fixture.committed_request(next).await);
    assert_eq!(
        remove_with(NODE, &expired, &different_assignment, untouched)
            .unwrap_err()
            .code,
        Code::Ownership
    );

    let pending = remove_with(NODE, &expired, &assignment, |device, id, ended| {
        assert_eq!((device, id, ended), (&assignment, lease.id, Ended::Expired));
        Err(MobileError::new(
            Code::RemovalIncomplete,
            "native deletion uncertain",
        ))
    });
    assert_eq!(pending.unwrap_err().code, Code::RemovalIncomplete);
    assert_eq!(fixture.request(first).await.0, EphemeralState::Expired);
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );

    // A lease that expired before starting still needs a durable receipt.
    // All tool paths are missing and this driver has no opted-in images.
    let root = tempfile::tempdir_in(std::fs::canonicalize("/tmp").unwrap()).unwrap();
    let missing_tool = root.path().join("missing");
    let config = IosConfig {
        storage: root.path().join("devices"),
        journals: root.path().join("receipts"),
        xcrun: missing_tool.clone(),
        idb: missing_tool.clone(),
        idb_companion: missing_tool.clone(),
        environment: Default::default(),
        images: Vec::new(),
    };
    let first_driver = IosDriver::native(config.clone(), missing_tool.clone()).unwrap();
    assert!(first_driver.offers().unwrap().is_empty());
    let destroy = remove_ended(&first_driver, NODE, &expired, &assignment)
        .unwrap()
        .unwrap();
    assert!(config.journals.join(lease.id.to_string()).is_dir());
    drop(first_driver);
    let restarted_driver = IosDriver::native(config, missing_tool).unwrap();
    let reopened_request = fixture.committed_request(first).await;
    let retry = remove_ended(&restarted_driver, NODE, &reopened_request, &assignment)
        .unwrap()
        .unwrap();
    assert_eq!(retry, destroy);
    assert!(matches!(
        fixture
            .commit(command(Actor::Node(NODE), None, destroy))
            .await
            .unwrap(),
        Outcome::V1(Applied::Recorded { .. })
    ));
    let destroyed = fixture.committed_request(first).await;
    assert_eq!(destroyed.state, EphemeralState::Destroyed);
    assert!(remove_with(NODE, &destroyed, &assignment, untouched)
        .unwrap()
        .is_none());
    fixture.offer_for(next).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
}
