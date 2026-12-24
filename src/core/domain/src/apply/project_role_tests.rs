//! CVRL-308 through real apply: project owners build, members use what is
//! there and borrow environments, and a role counts in one project only.

use super::*;

const ORGANISATION: Uuid = Uuid::from_u128(130);

struct Projects {
    tx: MemoryTransaction,
    operator: Actor,
    /// Owns `first` and is a member of `second`.
    ada: Actor,
    /// Owns `second` and is a member of `first`.
    ben: Actor,
    /// Owns the organisation and has no role in either project.
    organisation_owner: Actor,
    foreign: Actor,
    first: ProjectScope,
    second: ProjectScope,
    ben_id: Uuid,
    sequence: u64,
}

impl Projects {
    fn new() -> Self {
        let (mut tx, operator) = fixture();
        let (ada, ada_id) = put_person(&mut tx, 20, false);
        let (ben, ben_id) = put_person(&mut tx, 21, false);
        let (foreign, foreign_id) = put_person(&mut tx, 22, false);
        let (organisation_owner, organisation_owner_id) = put_person(&mut tx, 23, false);
        let project = |organisation_id, project| ProjectScope {
            organisation_id,
            project_id: id(project),
        };
        let first = project(ORGANISATION, 131);
        let second = project(ORGANISATION, 132);
        let elsewhere = project(ORGANISATION, 133);
        let member = OrganisationRole::Member;
        for (project, people) in [
            (
                first,
                [
                    (ada_id, member, ProjectRole::Owner),
                    (ben_id, member, ProjectRole::Member),
                ],
            ),
            (
                second,
                [
                    (ada_id, member, ProjectRole::Member),
                    (ben_id, member, ProjectRole::Owner),
                ],
            ),
        ] {
            put_tenant(&mut tx, project, &people);
        }
        put_tenant(
            &mut tx,
            elsewhere,
            &[(
                organisation_owner_id,
                OrganisationRole::Owner,
                ProjectRole::Owner,
            )],
        );
        put_tenant(
            &mut tx,
            project(id(134), 135),
            &[(foreign_id, OrganisationRole::Owner, ProjectRole::Owner)],
        );
        Self {
            tx,
            operator,
            ada,
            ben,
            organisation_owner,
            foreign,
            first,
            second,
            ben_id,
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

    fn set_ben(&mut self, version: Version, role: ProjectRole) {
        let edit = Mutation::EditProjectMember {
            project: self.first,
            member_id: self.ben_id,
            role,
        };
        assert!(matches!(
            self.send(self.ada, Some(version), edit),
            Applied::Resource(Resource::ProjectMember(_))
        ));
    }
}

fn permanent(project: ProjectScope, resource_kind: PermanentKind, number: u128) -> Object {
    obj(
        Collection::Permanent {
            project,
            resource_kind,
        },
        id(number),
    )
}

fn create_service(project: ProjectScope, number: u128) -> Mutation {
    Mutation::CreatePermanent {
        object: permanent(project, PermanentKind::Service, number),
        manager: PermanentManager::Direct,
        spec: Box::new(permanent_tests::spec(PermanentKind::Service, 1)),
    }
}

/// Every way to build that is open to a signed-in person, with the version
/// each one names.
fn builds(project: ProjectScope) -> Vec<(Option<Version>, Mutation)> {
    let service = permanent(project, PermanentKind::Service, 700);
    let route = permanent(project, PermanentKind::Route, 701);
    let volume = volume_object(project, id(702));
    let database = database_object(project, id(703));
    vec![
        (None, create_service(project, 700)),
        (
            None,
            Mutation::CreatePermanent {
                object: permanent(project, PermanentKind::Vm, 704),
                manager: PermanentManager::Direct,
                spec: Box::new(permanent_tests::spec(PermanentKind::Vm, 1)),
            },
        ),
        (
            Some(1),
            Mutation::EditPermanent {
                object: service,
                patch: serde_json::json!({"name": "renamed"}),
                manager: PermanentManager::Direct,
            },
        ),
        (
            Some(1),
            Mutation::ManagePermanent {
                object: service,
                manager: PermanentManager::Direct,
            },
        ),
        (Some(1), Mutation::DeletePermanent { object: service }),
        (
            None,
            Mutation::PublishIngress {
                route,
                route_generation: 1,
                binds: vec![],
            },
        ),
        (Some(1), Mutation::WithdrawIngress { route }),
        (
            None,
            Mutation::CreateVolume {
                object: volume,
                spec: VolumeSpec {
                    size_bytes: 4096,
                    placement: VolumePlacement::Scheduled,
                },
            },
        ),
        (
            Some(1),
            Mutation::GrowVolume {
                object: volume,
                size_bytes: 8192,
            },
        ),
        (Some(1), Mutation::DeleteVolume { object: volume }),
        (
            None,
            Mutation::CreateDatabase {
                object: database,
                spec: DatabaseSpec {
                    name: "app".into(),
                    engine: DatabaseEngine::Sqlite,
                },
            },
        ),
        (
            Some(1),
            Mutation::BindDatabase {
                object: database,
                service_id: Some(service.id),
            },
        ),
        (
            None,
            Mutation::CreateProjectKey {
                project,
                key_id: id(705),
                name: "Build key".into(),
                actions: vec![KeyAction::PermanentWrite],
                verifier: verifier(60),
            },
        ),
    ]
}

fn borrow(project: ProjectScope, number: u128) -> Mutation {
    Mutation::SubmitEphemeral {
        project,
        request_id: id(number),
        spec: EphemeralSpec {
            kind: EphemeralKind::LinuxSandbox,
            image: "fixture:1".into(),
            image_source: ImageSource::Installation,
            architecture: "aarch64".into(),
            workload_kind: WorkloadKind::General,
            resources: Resources {
                cpu_millicores: 100,
                ..Resources::default()
            },
            duration_seconds: 100,
            access: BTreeSet::new(),
            priority: 1,
            preemptible: true,
            queue_deadline: AT + 100_000,
        },
    }
}

#[test]
fn a_role_builds_in_its_own_project_only() {
    let mut f = Projects::new();
    for (owner, member, project) in [(f.ada, f.ben, f.first), (f.ben, f.ada, f.second)] {
        // Every target exists, so a refusal is about the right to build.
        let route = Mutation::CreatePermanent {
            object: permanent(project, PermanentKind::Route, 701),
            manager: PermanentManager::Direct,
            spec: Box::new(permanent_tests::spec(PermanentKind::Route, 1)),
        };
        let creates = builds(project).into_iter().filter(|(_, build)| {
            matches!(
                build,
                Mutation::CreatePermanent { .. }
                    | Mutation::CreateVolume { .. }
                    | Mutation::CreateDatabase { .. }
            )
        });
        for (version, build) in creates.chain([(None, route)]).collect::<Vec<_>>() {
            let built = f.send(owner, version, build);
            assert!(matches!(built, Applied::Resource(_)), "{built:?}");
        }
        let before = f.tx.change_bounds().unwrap();
        for (version, build) in builds(project) {
            assert_eq!(
                f.send(member, version, build.clone()),
                Applied::Rejected(ErrorCode::Forbidden),
                "{build:?}"
            );
            // Owning the organisation shows that the project exists, no more.
            let refused = f.send(f.organisation_owner, version, build.clone());
            assert!(
                matches!(
                    refused,
                    Applied::Rejected(ErrorCode::Forbidden | ErrorCode::NotFound)
                ),
                "{build:?}: {refused:?}"
            );
            for actor in [f.operator, f.foreign] {
                assert_eq!(
                    f.send(actor, version, build.clone()),
                    Applied::Rejected(ErrorCode::NotFound),
                    "{build:?}"
                );
            }
        }
        assert_eq!(f.tx.change_bounds().unwrap(), before, "a refusal wrote");
    }
}

#[test]
fn members_use_apps_and_borrow_environments_without_reading_output() {
    let mut f = Projects::new();
    let service = permanent(f.first, PermanentKind::Service, 700);
    assert!(matches!(
        f.send(f.ada, None, create_service(f.first, 700)),
        Applied::Resource(Resource::Permanent(_))
    ));
    assert!(matches!(
        f.send(f.ben, None, borrow(f.first, 720)),
        Applied::Resource(Resource::Ephemeral(_))
    ));
    let key = |f: &mut Projects, number: u128, mark, actions| {
        let create = Mutation::CreateProjectKey {
            project: f.first,
            key_id: id(number),
            name: "Reader".into(),
            actions,
            verifier: verifier(mark),
        };
        assert!(matches!(
            f.send(f.ada, None, create),
            Applied::Resource(Resource::ProjectKey(_))
        ));
        Actor::ProjectKey(verifier(mark))
    };
    let reader = key(&mut f, 730, 61, vec![KeyAction::ProjectRead]);
    let writer = key(&mut f, 731, 62, vec![KeyAction::PermanentWrite]);

    let get = QueryKind::Get(Subject::Object(service));
    let output = QueryKind::ServiceOutput(service);
    let expected = read_as(&f.tx, f.ada, get.clone());
    assert!(expected.is_ok());
    for actor in [f.ada, reader] {
        assert_eq!(read_as(&f.tx, actor, get.clone()), expected);
        assert_eq!(read_as(&f.tx, actor, output.clone()), expected);
    }
    assert_eq!(read_as(&f.tx, f.ben, get.clone()), expected);
    assert_eq!(
        read_as(&f.tx, f.ben, output.clone()),
        Err(ErrorCode::Forbidden)
    );
    for actor in [f.organisation_owner, f.operator, f.foreign, writer] {
        for query in [&get, &output] {
            assert_eq!(
                read_as(&f.tx, actor, query.clone()),
                Err(ErrorCode::NotFound)
            );
        }
    }
    // A key keeps the actions an owner gave it.
    assert!(!matches!(
        f.send(writer, None, create_service(f.first, 701)),
        Applied::Rejected(_)
    ));
}

#[test]
fn a_role_change_counts_from_the_next_command_and_keeps_what_was_built() {
    let mut f = Projects::new();
    let refused = Applied::Rejected(ErrorCode::Forbidden);
    assert_eq!(f.send(f.ben, None, create_service(f.first, 700)), refused);
    f.set_ben(1, ProjectRole::Owner);
    let build = command(f.ben, 15_000, None, create_service(f.first, 700));
    let built = run(&mut f.tx, build.clone());
    assert!(matches!(built, Applied::Resource(Resource::Permanent(_))));
    assert_eq!(run(&mut f.tx, build.clone()), built);

    f.set_ben(2, ProjectRole::Member);
    let before = f.tx.change_bounds().unwrap();
    // Not even the receipt of the earlier success answers a member.
    assert_eq!(run(&mut f.tx, build), refused);
    assert_eq!(f.send(f.ben, None, create_service(f.first, 701)), refused);
    assert_eq!(f.tx.change_bounds().unwrap(), before);
    let service = permanent(f.first, PermanentKind::Service, 700);
    assert!(read_as(&f.tx, f.ben, QueryKind::Get(Subject::Object(service))).is_ok());
}

/// A command logged before schema 58 gives what it was answered with then,
/// with its receipt. It gives nobody but a member more than the current rule.
#[test]
fn an_entry_logged_under_the_earlier_rule_keeps_its_result() {
    let mut f = Projects::new();
    let logged = |f: &mut Projects, actor, version, mutation, rules| {
        f.sequence += 1;
        let entry = command(actor, f.sequence, version, mutation);
        let Outcome::V1(outcome) = apply_under(&mut f.tx, Command::V2(entry), rules).unwrap();
        outcome
    };
    let earlier = CommandRules::MembersBuild;
    let forbidden = Applied::Rejected(ErrorCode::Forbidden);
    let build = create_service(f.first, 700);
    for actor in [f.operator, f.foreign] {
        let outcome = logged(&mut f, actor, None, build.clone(), earlier);
        assert_eq!(outcome, Applied::Rejected(ErrorCode::NotFound));
    }
    f.set_ben(1, ProjectRole::Viewer);
    let ben = f.ben;
    let viewer = logged(&mut f, ben, None, build.clone(), earlier);
    assert_eq!(viewer, forbidden);
    f.set_ben(2, ProjectRole::Member);

    let entry = Command::V2(command(ben, 15_000, None, build));
    let built = apply_under(&mut f.tx, entry.clone(), earlier).unwrap();
    assert!(matches!(
        built,
        Outcome::V1(Applied::Resource(Resource::Permanent(_)))
    ));
    // The receipt is there for a repeat in the log, not for a new request.
    assert_eq!(apply_under(&mut f.tx, entry.clone(), earlier), Ok(built));
    assert_eq!(apply(&mut f.tx, entry), Ok(forbidden.into()));

    // A member could hold the permission to publish, also once an owner
    // stopped being one. Each edit follows the rule of its own entry.
    let project = f.first;
    let member_id = f.ben_id;
    let member = obj(Collection::ProjectMembers { project }, member_id);
    let holds = |f: &Projects| {
        matches!(
            f.tx.get(&RecordKey::IngressPermission(member)),
            Ok(Some(Record::IngressPermission))
        )
    };
    let permit = Mutation::SetIngressPermission {
        member,
        allowed: true,
    };
    let ada = f.ada;
    let outcome = logged(&mut f, ada, None, permit.clone(), earlier);
    assert!(!matches!(outcome, Applied::Rejected(_)), "{outcome:?}");
    assert!(holds(&f));
    f.set_ben(3, ProjectRole::Owner);
    let demote = Mutation::EditProjectMember {
        project,
        member_id,
        role: ProjectRole::Member,
    };
    logged(&mut f, ada, Some(4), demote.clone(), earlier);
    assert!(holds(&f));
    f.set_ben(5, ProjectRole::Owner);
    logged(&mut f, ada, Some(6), demote, CommandRules::OwnersBuild);
    assert!(!holds(&f));
    assert_eq!(
        logged(&mut f, ada, None, permit, CommandRules::OwnersBuild),
        Applied::Rejected(ErrorCode::IngressInvalid)
    );
}
