use super::*;

struct Fixture {
    tx: MemoryTransaction,
    owner: Actor,
    member: Actor,
    viewer: Actor,
    other: Actor,
    project: ProjectScope,
    foreign_project: ProjectScope,
    sequence: u64,
}

impl Fixture {
    fn new() -> Self {
        let (mut tx, _) = fixture();
        let (owner, owner_id) = put_person(&mut tx, 20, false);
        let (member, member_id) = put_person(&mut tx, 21, false);
        let (viewer, viewer_id) = put_person(&mut tx, 22, false);
        let (other, other_id) = put_person(&mut tx, 23, false);
        let project = ProjectScope {
            organisation_id: id(130),
            project_id: id(131),
        };
        let foreign_project = ProjectScope {
            organisation_id: id(132),
            project_id: id(133),
        };
        put_tenant(
            &mut tx,
            project,
            &[
                (owner_id, OrganisationRole::Owner, ProjectRole::Owner),
                (member_id, OrganisationRole::Member, ProjectRole::Member),
                (viewer_id, OrganisationRole::Member, ProjectRole::Viewer),
            ],
        );
        put_tenant(
            &mut tx,
            foreign_project,
            &[(other_id, OrganisationRole::Owner, ProjectRole::Owner)],
        );
        Self {
            tx,
            owner,
            member,
            viewer,
            other,
            project,
            foreign_project,
            sequence: 10_000,
        }
    }

    fn send(&mut self, actor: Actor, version: Option<Version>, mutation: Mutation) -> Applied {
        self.sequence += 1;
        run(
            &mut self.tx,
            command(actor, self.sequence, version, mutation),
        )
    }
}

fn create(object: Object, name: &str, engine: DatabaseEngine) -> Mutation {
    Mutation::CreateDatabase {
        object,
        spec: DatabaseSpec {
            name: name.into(),
            engine,
        },
    }
}

fn database_reply(reply: Applied) -> Database {
    let Applied::Resource(Resource::Database(value)) = reply else {
        panic!("expected database resource, got {reply:?}");
    };
    *value
}

#[test]
fn database_roles_scope_and_watch() {
    let mut f = Fixture::new();
    let object = database_object(f.project, id(770));
    let put = create(object, "watchlist", DatabaseEngine::Postgresql);
    let second = database_object(f.project, id(771));
    let second_put = create(second, "cache", DatabaseEngine::Sqlite);
    let verifier = verifier(5);
    let key_put = Mutation::CreateProjectKey {
        project: f.project,
        key_id: id(772),
        name: "Test key".into(),
        actions: vec![KeyAction::ProjectRead, KeyAction::PermanentWrite],
        verifier,
    };
    assert!(matches!(
        f.send(f.owner, None, key_put),
        Applied::Resource(Resource::ProjectKey(_))
    ));
    let key = Actor::ProjectKey(verifier);
    let scopes = [f.viewer, key].map(|actor| {
        let watch = WatchScope::Project { project: f.project };
        let point = read_view(
            &f.tx,
            Query {
                actor,
                at: AT,
                kind: QueryKind::WatchCheckpoint(watch),
            },
        )
        .unwrap()
        .unwrap();
        let View::WatchCheckpoint(grant) = point.value else {
            panic!("expected watch checkpoint");
        };
        (
            Scope {
                actor,
                watch,
                grant,
                at: AT,
                limit: 10,
            },
            point.cursor,
        )
    });
    for actor in [f.member, f.viewer] {
        assert_eq!(
            f.send(actor, None, put.clone()),
            Applied::Rejected(ErrorCode::Forbidden)
        );
    }
    assert_eq!(
        f.send(f.other, None, put.clone()),
        Applied::Rejected(ErrorCode::NotFound)
    );
    assert_eq!(
        f.send(key, None, put.clone()),
        Applied::Rejected(ErrorCode::Forbidden)
    );
    let committed = command(f.owner, 10_100, None, put);
    let created = database_reply(run(&mut f.tx, committed.clone()));
    assert_eq!(
        read_as(
            &f.tx,
            key,
            QueryKind::Replay(Box::new(CommandV2 {
                actor: key,
                ..committed
            }))
        ),
        Err(ErrorCode::Forbidden)
    );
    assert_eq!((created.version, created.service_id), (1, None));
    database_reply(f.send(f.owner, None, second_put));

    let get = QueryKind::Get(Subject::Object(object));
    assert_eq!(
        read_as(&f.tx, f.viewer, get.clone()),
        Ok(View::Resource(Resource::Database(Box::new(
            created.clone()
        ))))
    );
    for actor in [f.other, key] {
        assert_eq!(read_as(&f.tx, actor, get.clone()), Err(ErrorCode::NotFound));
    }
    let list = QueryKind::List {
        collection: object.collection,
        after: None,
        limit: 1,
    };
    let View::Page(page) = read_as(&f.tx, f.viewer, list.clone()).unwrap() else {
        panic!("expected database page");
    };
    assert_eq!(page.items, [Resource::Database(Box::new(created))]);
    assert_eq!(page.next_after, Some(object.id));
    assert_eq!(read_as(&f.tx, key, list), Err(ErrorCode::Forbidden));
    for (scope, cursor) in scopes {
        let batch = scan_changes(&f.tx, scope, cursor).unwrap().unwrap();
        if scope.actor == key {
            assert!(batch.records.is_empty());
        } else {
            assert_eq!(batch.records.len(), 2);
            assert_eq!(batch.records[0].subject, Subject::Object(object));
            assert_eq!(batch.records[1].subject, Subject::Object(second));
        }
    }
}

#[test]
fn database_intent_validates_scoped_names_and_replays_committed_operations() {
    let mut f = Fixture::new();
    let object = database_object(f.project, id(780));
    for name in [
        "",
        "-edge",
        "edge-",
        "Mixed",
        "with.dot",
        "ø",
        &"a".repeat(64),
    ] {
        assert_eq!(
            f.send(f.owner, None, create(object, name, DatabaseEngine::Sqlite)),
            Applied::Rejected(ErrorCode::InvalidRequest),
            "{name:?}"
        );
    }
    let spec = create(object, &"a".repeat(63), DatabaseEngine::Sqlite);
    let command = command(f.owner, 11_000, None, spec.clone());
    let created = run(&mut f.tx, command.clone());
    assert_eq!(database_reply(created.clone()).version, 1);
    let bounds = f.tx.change_bounds().unwrap();
    assert_eq!(run(&mut f.tx, command), created);
    assert_eq!(f.tx.change_bounds().unwrap(), bounds);
    assert_eq!(
        f.send(f.owner, None, spec),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );

    let same_name = |project| {
        create(
            database_object(project, id(781)),
            &"a".repeat(63),
            DatabaseEngine::Postgresql,
        )
    };
    assert_eq!(
        f.send(f.owner, None, same_name(f.project)),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    database_reply(f.send(f.other, None, same_name(f.foreign_project)));
    assert_eq!(
        f.send(
            f.owner,
            Some(1),
            Mutation::Delete {
                object: project_object(f.project)
            }
        ),
        Applied::Rejected(ErrorCode::ParentNotEmpty)
    );
}

#[test]
fn database_binding_requires_current_version_and_live_service_in_project() {
    let mut f = Fixture::new();
    let object = database_object(f.project, id(790));
    database_reply(f.send(
        f.owner,
        None,
        create(object, "app-db", DatabaseEngine::Postgresql),
    ));
    let app = |project, number| {
        obj(
            Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            },
            id(number),
        )
    };
    let service = app(f.project, 791);
    let other_service = app(f.project, 792);
    let foreign_service = app(f.foreign_project, 793);
    for (actor, app) in [
        (f.owner, service),
        (f.owner, other_service),
        (f.other, foreign_service),
    ] {
        let spec = permanent_tests::spec(PermanentKind::Service, 1);
        assert!(matches!(
            f.send(
                actor,
                None,
                Mutation::CreatePermanent {
                    object: app,
                    manager: PermanentManager::Direct,
                    spec: Box::new(spec),
                }
            ),
            Applied::Resource(Resource::Permanent(_))
        ));
    }
    let bind = |service_id| Mutation::BindDatabase { object, service_id };
    assert_eq!(
        f.send(f.owner, None, bind(Some(service.id))),
        Applied::Rejected(ErrorCode::PreconditionRequired)
    );
    for actor in [f.member, f.viewer] {
        assert_eq!(
            f.send(actor, Some(1), bind(Some(service.id))),
            Applied::Rejected(ErrorCode::Forbidden)
        );
    }
    for unavailable in [foreign_service.id, id(794)] {
        assert_eq!(
            f.send(f.owner, Some(1), bind(Some(unavailable))),
            Applied::Rejected(ErrorCode::NotFound)
        );
    }

    let bound = database_reply(f.send(f.owner, Some(1), bind(Some(service.id))));
    assert_eq!((bound.version, bound.service_id), (2, Some(service.id)));
    assert_eq!(
        f.send(f.owner, Some(1), bind(None)),
        Applied::PermanentVersionConflict { version: 2 }
    );
    assert_eq!(
        f.send(
            f.owner,
            Some(1),
            Mutation::DeletePermanent { object: service }
        ),
        Applied::Rejected(ErrorCode::ParentNotEmpty)
    );
    let bounds = f.tx.change_bounds().unwrap();
    assert_eq!(
        database_reply(f.send(f.owner, Some(2), bind(Some(service.id)))),
        bound
    );
    assert_eq!(f.tx.change_bounds().unwrap(), bounds);

    let rebound = database_reply(f.send(f.owner, Some(2), bind(Some(other_service.id))));
    assert_eq!(
        (rebound.version, rebound.service_id),
        (3, Some(other_service.id))
    );
    assert!(matches!(
        f.send(f.owner, Some(1), Mutation::DeletePermanent { object: service }),
        Applied::Resource(Resource::Permanent(value)) if value.state == PermanentState::Deleting
    ));
    assert_eq!(
        f.send(f.owner, Some(3), bind(Some(service.id))),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    let unbound = database_reply(f.send(f.owner, Some(3), bind(None)));
    assert_eq!((unbound.version, unbound.service_id), (4, None));
}
