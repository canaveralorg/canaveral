use super::*;
use canaveral_domain::{
    testing::{
        advance_memory_fixture_clock,
        journal::{first_release_journal, operator_session, NODE_ID, START},
        tick_to,
    },
    Collection, EphemeralKind, EphemeralLease, EphemeralSpec, HostRole, ImageSource, MemoryStore,
    NodeBudgets, NodeRoles, Object, Resources, Store, Subject, WorkloadKind,
};
use std::sync::Mutex;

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

struct Fixture {
    store: MemoryStore,
    actor: NodeActor,
    gate: Result<(), ErrorCode>,
    offer: Option<EphemeralAdmission>,
    before_commit: Mutex<Option<Command>>,
    proposals: Mutex<Vec<Mutation>>,
}

impl Control for Fixture {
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
        self.store.propose(command).await
    }
}

impl Fixture {
    async fn new(slots: u64) -> Self {
        let fixture = Self {
            store: MemoryStore::default(),
            actor: NODE,
            gate: Ok(()),
            offer: None,
            before_commit: Mutex::default(),
            proposals: Mutex::default(),
        };
        for entry in first_release_journal().into_iter().take(3) {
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

    async fn enqueue(&self, project: ProjectScope, id: u128) -> ExpiryTarget {
        let request_id = Uuid::from_u128(id);
        let Resource::Ephemeral(request) = self
            .write(
                operator_session(),
                None,
                Mutation::SubmitEphemeral {
                    project,
                    request_id,
                    spec: EphemeralSpec {
                        kind: EphemeralKind::LinuxSandbox,
                        image: "fixture:1".into(),
                        image_source: ImageSource::Installation,
                        architecture: "aarch64".into(),
                        workload_kind: WorkloadKind::General,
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
        ExpiryTarget {
            project,
            request_id,
            generation: request.generation,
            deadline: request.spec.queue_deadline,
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

    async fn request(&self, target: ExpiryTarget) -> (EphemeralState, Option<EphemeralLease>) {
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
        (request.state, request.lease)
    }

    async fn offer_for(&mut self, target: ExpiryTarget) {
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
    use EphemeralState::{Admitted, Waiting};
    let mut fixture = Fixture::new(4).await;
    let a = fixture.project(100).await;
    let b = fixture.project(200).await;
    let first = fixture.enqueue(a, 50).await;
    let second = fixture.enqueue(a, 51).await;
    let third = fixture.enqueue(b, 52).await;

    assert_eq!(
        step(&fixture, &[]).await.unwrap().admission,
        Admission::NoVerifiedOffer
    );
    assert!(fixture.proposals.lock().unwrap().is_empty());
    fixture.offer_for(first).await;
    assert_eq!(
        step(&fixture, &[]).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(first).await.0, Admitted);
    assert_eq!(fixture.request(second).await.0, Waiting);
    assert_eq!(fixture.request(third).await.0, Waiting);

    // The other organisation gets its turn before the first organisation's
    // older second request.
    fixture.offer_for(third).await;
    assert_eq!(
        step(&fixture, &[]).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(third).await.0, Admitted);
    assert_eq!(fixture.request(second).await.0, Waiting);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn changed_candidate_is_replanned_on_the_next_step() {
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
        step(&fixture, &[]).await.unwrap().admission,
        Admission::CandidateChanged
    );
    assert_eq!(fixture.request(first).await.0, EphemeralState::Cancelled);
    assert_eq!(fixture.request(second).await.0, EphemeralState::Waiting);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 1);
    fixture.offer_for(second).await;
    assert_eq!(
        step(&fixture, &[]).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn expiry_is_bounded_and_capacity_waits_for_confirmed_cleanup() {
    let mut fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    let second = fixture.enqueue(project, 51).await;
    fixture.offer_for(first).await;
    assert_eq!(
        step(&fixture, &[]).await.unwrap().admission,
        Admission::Admitted
    );
    let lease = fixture.request(first).await.1.unwrap();
    let first = ExpiryTarget {
        deadline: lease.deadline,
        ..first
    };
    tick_to(&fixture.store, lease.deadline - 1).await;
    let result = step(&fixture, &[first]).await.unwrap();
    assert_eq!(result.expired, 0);
    assert_eq!(result.admission, Admission::NoCandidate);
    assert_eq!(fixture.request(second).await.0, EphemeralState::Waiting);

    tick_to(&fixture.store, lease.deadline).await;
    let mut targets: Vec<_> = (0..EXPIRY_BATCH)
        .map(|offset| ExpiryTarget {
            request_id: Uuid::from_u128(1_000 + offset as u128),
            deadline: lease.deadline + 1,
            ..first
        })
        .collect();
    targets.push(first);
    let result = step(&fixture, &targets).await.unwrap();
    assert_eq!(result.examined, EXPIRY_BATCH);
    assert_eq!(result.expired, 0);
    assert_eq!(fixture.request(first).await.0, EphemeralState::Admitted);

    let stale = ExpiryTarget {
        generation: first.generation + 1,
        ..first
    };
    let result = step(&fixture, &[stale, first, first]).await.unwrap();
    assert_eq!(result.examined, 3);
    assert_eq!(result.expired, 1);
    assert_eq!(result.admission, Admission::NoCandidate);
    let expired = fixture.request(first).await;
    assert_eq!(expired.0, EphemeralState::Expired);
    assert_eq!(expired.1.unwrap().id, lease.id);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 4);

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
        step(&fixture, &[]).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn expires_a_waiting_generation_beyond_clock_maintenance_batch() {
    let fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    for id in 1..=32 {
        fixture.enqueue(project, id).await;
    }
    let waiting = fixture.enqueue(project, 33).await;
    advance_memory_fixture_clock(&fixture.store, waiting.deadline);
    assert_eq!(fixture.request(waiting).await.0, EphemeralState::Waiting);

    let result = step(&fixture, &[waiting]).await.unwrap();
    assert_eq!(result.expired, 1);
    assert_eq!(result.admission, Admission::NoCandidate);
    assert_eq!(
        fixture.request(waiting).await.0,
        EphemeralState::DeadlinePassed
    );
}

#[tokio::test]
async fn unavailable_clock_or_stale_control_refuses_scheduler_writes() {
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    fixture.offer_for(first).await;
    fixture.gate = Err(ErrorCode::EphemeralClockUnavailable);
    assert_eq!(
        step(&fixture, &[first]).await,
        Err(Failure::Rejected(ErrorCode::EphemeralClockUnavailable))
    );
    fixture.gate = Ok(());
    fixture.actor.incarnation += 1;
    assert_eq!(
        step(&fixture, &[first]).await,
        Err(Failure::Rejected(ErrorCode::StaleIncarnation))
    );
    assert!(fixture.proposals.lock().unwrap().is_empty());
    assert_eq!(fixture.request(first).await.0, EphemeralState::Waiting);
}
