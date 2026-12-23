//! Opening a store from before only project owners could build (schema 57).

use super::*;
use crate::format::{before_gate, SCHEMA_VERSION, SNAPSHOT_FORMAT};
use canaveral_domain::{
    ImageRef, PermanentConfig, PermanentManager, PermanentSpec, PermanentState, ProjectRole,
    Resources, RestartPolicy, ServiceContainer, ServiceSpec,
};

const MEMBER: Uuid = Uuid::from_u128(810);

fn mark(value: u8) -> Verifier {
    serde_json::from_value(serde_json::to_value([value; 32]).unwrap()).unwrap()
}

fn service(project: ProjectScope, id: u128) -> Object {
    Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(id),
    }
}

fn create_service(project: ProjectScope, id: u128) -> Mutation {
    Mutation::CreatePermanent {
        object: service(project, id),
        spec: Box::new(PermanentSpec {
            schema_version: 1,
            name: format!("app-{id}"),
            workload: PermanentConfig::Service(ServiceSpec {
                architecture: "aarch64".into(),
                replicas: 1,
                containers: vec![ServiceContainer {
                    name: "web".into(),
                    image: ImageRef {
                        id: Uuid::from_u128(840),
                    },
                    resources: Resources {
                        cpu_millicores: 100,
                        ..Resources::default()
                    },
                    ports: vec![],
                    health_check: None,
                    restart_policy: RestartPolicy::Never,
                    volumes: vec![],
                    secrets: vec![],
                    command: None,
                    args: None,
                }],
            }),
        }),
        manager: PermanentManager::Direct,
    }
}

async fn resource(store: &SqliteStore, command: Command) -> Outcome {
    let outcome = store.propose(command).await.unwrap();
    assert!(
        matches!(outcome, Outcome::V1(Applied::Resource(_))),
        "{outcome:?}"
    );
    outcome
}

/// The state a member left at schema 57 is kept: what they built, their
/// receipts and their role. From schema 58 on they can read and borrow, and
/// neither a retry of an earlier build nor a new one is accepted from them.
#[tokio::test]
async fn an_upgrade_keeps_a_members_work_and_ends_their_right_to_build() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let (_, project, _, spec) = seed_ephemeral_queue(&store).await;
    let member = Actor::Session(mark(82));
    let setup = SetupGrant {
        id: Uuid::from_u128(811),
        verifier: mark(81),
        expires_at: AT + 1000,
    };
    let account_id = setup.verifier.setup_account_id();
    let member_grant = |role| Mutation::EditProjectMember {
        project,
        member_id: MEMBER,
        role,
    };
    for (seq, actor, version, mutation) in [
        (
            8000,
            operator(),
            None,
            Mutation::CreateOrganisationMember {
                organisation_id: project.organisation_id,
                member_id: MEMBER,
                role: canaveral_domain::OrganisationRole::Member,
                setup: setup.clone(),
            },
        ),
        (
            8001,
            Actor::Setup(setup.verifier),
            None,
            Mutation::RedeemSetup {
                account_id,
                display_name: "Member".into(),
                password: PasswordHash::prepare(PASSWORD).unwrap(),
            },
        ),
        (
            8002,
            operator(),
            None,
            Mutation::CreateProjectMember {
                project,
                member_id: MEMBER,
                organisation_member_id: MEMBER,
                role: ProjectRole::Owner,
            },
        ),
    ] {
        resource(&store, command(actor, seq, version, mutation)).await;
    }
    let signed_in = store
        .propose(command(
            Actor::Internal,
            8003,
            None,
            Mutation::SignIn {
                account_id,
                checked_version: 1,
                session_id: Uuid::from_u128(812),
                verifier: mark(82),
                expires_at: AT + 1000,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(signed_in, Outcome::V1(Applied::Session(_))));

    // The rows a member's build left at schema 57, which allowed it.
    let theirs = command(member, 8004, None, create_service(project, 820));
    resource(&store, theirs.clone()).await;
    let admins = command(operator(), 8005, None, create_service(project, 821));
    let admins_receipt = resource(&store, admins.clone()).await;
    let demote = command(operator(), 8006, Some(1), member_grant(ProjectRole::Member));
    resource(&store, demote).await;
    snapshot::build(&store.database).await.unwrap();
    let marker = store.marker();
    store.shutdown().await.unwrap();

    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", before_gate::SCHEMA_VERSION)
        .unwrap();
    drop(db);

    let store = SqliteStore::open(&path, marker).await.unwrap();
    let forbidden = Outcome::from(Applied::Rejected(ErrorCode::Forbidden));
    let bounds = |store: &SqliteStore| {
        let database = store.database.clone();
        async move {
            database
                .snapshot(|rows| rows.change_bounds())
                .await
                .unwrap()
        }
    };
    let before = bounds(&store).await;
    assert_eq!(store.propose(admins).await.unwrap(), admins_receipt);
    assert_eq!(store.propose(theirs).await.unwrap(), forbidden);
    assert_eq!(
        store
            .propose(command(member, 8007, None, create_service(project, 822)))
            .await
            .unwrap(),
        forbidden
    );
    assert_eq!(bounds(&store).await, before);
    let read = |kind| {
        store.read(Query {
            actor: member,
            at: AT,
            kind,
        })
    };
    let kept = service(project, 820);
    let View::Resource(Resource::Permanent(value)) = read(QueryKind::Get(Subject::Object(kept)))
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("the member's service is gone");
    };
    assert_eq!(value.state, PermanentState::Desired);
    assert_eq!(
        read(QueryKind::ServiceOutput(kept)).await.unwrap().err(),
        Some(ErrorCode::Forbidden)
    );
    resource(
        &store,
        command(
            member,
            8008,
            None,
            Mutation::SubmitEphemeral {
                project,
                request_id: Uuid::from_u128(830),
                spec,
            },
        ),
    )
    .await;
    let current = snapshot::current(&store.database).await.unwrap();
    assert!(current.is_some());
    store.shutdown().await.unwrap();

    // The earlier binary, which would let the member build, stays out.
    let version: u32 = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(
        database::require_supported_schema(version, before_gate::SCHEMA_VERSION),
        Err(OpenError::NewerSchema {
            found: SCHEMA_VERSION,
            supported: before_gate::SCHEMA_VERSION,
        })
    );
    assert_ne!(SNAPSHOT_FORMAT, before_gate::SNAPSHOT_FORMAT);
}
