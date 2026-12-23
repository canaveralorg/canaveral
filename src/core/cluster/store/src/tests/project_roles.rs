//! Opening a store from before only project owners could build (schema 57).
//! Its log entries keep the rule they were written under.

use super::*;
use crate::format::{before_gate, SCHEMA_VERSION, SNAPSHOT_FORMAT};
use crate::raft::Prepared;
use canaveral_domain::{
    ImageRef, PermanentConfig, PermanentManager, PermanentSpec, PermanentState, ProjectRole,
    ProjectRules, Resources, RestartPolicy, ServiceContainer, ServiceSpec,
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

pub(crate) fn create_service(project: ProjectScope, id: u128) -> Mutation {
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

/// Signs in a new project member with `role`, in an organisation and project
/// that the operator owns.
pub(crate) async fn seed_member(
    store: &SqliteStore,
    project: ProjectScope,
    role: ProjectRole,
) -> Actor {
    let member = Actor::Session(mark(82));
    let setup = SetupGrant {
        id: Uuid::from_u128(811),
        verifier: mark(81),
        expires_at: AT + 1000,
    };
    let account_id = setup.verifier.setup_account_id();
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
                role,
            },
        ),
    ] {
        resource(store, command(actor, seq, version, mutation)).await;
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
    member
}

pub(crate) async fn seed_project(store: &SqliteStore) -> ProjectScope {
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(801),
        project_id: Uuid::from_u128(802),
    };
    for (seq, mutation) in [
        (
            7000,
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Fixture organisation".into(),
                first_owner_id: Uuid::from_u128(803),
                setup: None,
            },
        ),
        (
            7001,
            Mutation::CreateProject {
                project,
                name: "Fixture project".into(),
                first_owner_id: Uuid::from_u128(804),
            },
        ),
    ] {
        resource(store, command(operator(), seq, None, mutation)).await;
    }
    project
}

/// A log entry as a version before schema 58 proposed it.
pub(crate) fn earlier_entry(command: Command) -> Prepared {
    Prepared::Command {
        command: Box::new(command),
        forwarded_by: None,
        rules: ProjectRules::MembersBuild,
    }
}

/// Copies the closed store at `from`, with nothing left in its WAL.
pub(crate) fn copy_closed(from: &Path, to: &Path) {
    let db = Connection::open(from).unwrap();
    let busy: i64 = db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .unwrap();
    assert_eq!(busy, 0);
    drop(db);
    for suffix in ["-wal", "-shm"] {
        let mut stale = to.as_os_str().to_owned();
        stale.push(suffix);
        let _ = std::fs::remove_file(stale);
    }
    std::fs::copy(from, to).unwrap();
}

/// Gives the closed store at `rows` the log and vote of the one at `log`.
/// Appends and votes are flushed before they are answered; the rows an apply
/// wrote after them are not, so a power cut can leave exactly this.
pub(crate) fn keep_only_the_log(rows: &Path, log: &Path) {
    let db = Connection::open(rows).unwrap();
    db.execute("ATTACH DATABASE ?1 AS durable", [log.to_str().unwrap()])
        .unwrap();
    db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO raft_log SELECT * FROM durable.raft_log
             WHERE position > (SELECT max(position) FROM raft_log);
         INSERT OR REPLACE INTO raft_state
             SELECT * FROM durable.raft_state WHERE key = 'vote';
         COMMIT;",
    )
    .unwrap();
    let applied = raft::last_applied(&db).unwrap().unwrap();
    let tail = raft::durable_tail(&db).unwrap().unwrap();
    assert!(applied.index < tail.index, "nothing is left to replay");
}

pub(crate) fn set_schema(path: &Path, version: u32) {
    Connection::open(path)
        .unwrap()
        .pragma_update(None, "user_version", version)
        .unwrap();
}

/// The stored entry that names `id`, as text.
pub(crate) fn logged(path: &Path, id: u128) -> Option<String> {
    let db = Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT entry FROM raft_log ORDER BY position")
        .unwrap();
    let entries: Vec<Vec<u8>> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    entries
        .into_iter()
        .map(|entry| String::from_utf8(entry).unwrap())
        .find(|entry| entry.contains(&Uuid::from_u128(id).to_string()))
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
    let member = seed_member(&store, project, ProjectRole::Owner).await;
    let member_grant = |role| Mutation::EditProjectMember {
        project,
        member_id: MEMBER,
        role,
    };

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

/// Schema 57 answered a member's build once its log entry was flushed, before
/// its rows were. When a power cut takes the rows and the store is upgraded,
/// replaying that entry still gives the acknowledged result, while the member's
/// new commands are refused, also when those are replayed in turn.
#[tokio::test]
async fn an_acknowledged_build_survives_an_upgrade_that_lost_its_rows() {
    let directory = tempdir().unwrap();
    let path = |name: &str| {
        let directory = directory.path().join(name);
        std::fs::create_dir_all(&directory).unwrap();
        directory.join("store.db")
    };
    let (kept, lost, lost_again) = (path("kept"), path("lost"), path("lost-again"));
    let store = create(&kept).await;
    bootstrap(&store).await;
    let project = seed_project(&store).await;
    let member = seed_member(&store, project, ProjectRole::Member).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&kept, &lost);
    copy_closed(&kept, &lost_again);

    let store = SqliteStore::open(&kept, marker).await.unwrap();
    let built = command(member, 8100, None, create_service(project, 820));
    let acknowledged = store
        .raft
        .client_write(earlier_entry(built.clone()))
        .await
        .unwrap()
        .data
        .unwrap();
    assert!(
        matches!(acknowledged, Outcome::V1(Applied::Resource(_))),
        "{acknowledged:?}"
    );
    // The earlier rule also let a member hold the permission to publish.
    let permission = Mutation::SetIngressPermission {
        member: Object {
            collection: Collection::ProjectMembers { project },
            id: MEMBER,
        },
        allowed: true,
    };
    let permitted = store
        .raft
        .client_write(earlier_entry(command(
            operator(),
            8101,
            None,
            permission.clone(),
        )))
        .await
        .unwrap()
        .data
        .unwrap();
    assert!(
        !matches!(permitted, Outcome::V1(Applied::Rejected(_))),
        "{permitted:?}"
    );
    let expected = committed_rows(&store).await;
    store.shutdown().await.unwrap();
    assert!(!logged(&kept, 820).unwrap().contains("owners_build"));

    keep_only_the_log(&lost, &kept);
    set_schema(&lost, before_gate::SCHEMA_VERSION);
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    let forbidden = Outcome::from(Applied::Rejected(ErrorCode::Forbidden));
    let service = Query {
        actor: member,
        at: AT,
        kind: QueryKind::Get(Subject::Object(service(project, 820))),
    };
    assert!(store.read(service).await.unwrap().is_ok());
    assert_eq!(committed_rows(&store).await, expected);

    for (seq, refused) in [(8100, 820), (8102, 822)] {
        let build = command(member, seq, None, create_service(project, refused));
        assert_eq!(store.propose(build).await.unwrap(), forbidden);
    }
    let grant = command(operator(), 8103, None, permission);
    assert_eq!(
        store.propose(grant).await.unwrap(),
        Applied::Rejected(ErrorCode::IngressInvalid).into()
    );
    let upgraded = committed_rows(&store).await;
    store.shutdown().await.unwrap();
    assert!(logged(&lost, 822).unwrap().contains("owners_build"));

    // Both kinds of entry replayed together, after a cut on schema 58.
    keep_only_the_log(&lost_again, &lost);
    let store = SqliteStore::open(&lost_again, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, upgraded);
    store.shutdown().await.unwrap();
}
