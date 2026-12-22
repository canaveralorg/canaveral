use super::*;
use mutation::Access;

fn scope(object: Object) -> Decision<ProjectScope> {
    match object.collection {
        Collection::Databases { project } => Ok(project),
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

pub(in crate::apply) fn access(object: Object, route: HttpRoute, create: bool) -> Decision<Access> {
    let project = scope(object)?;
    Ok(Access {
        action: route.action(),
        target: if create {
            Target::Project(project)
        } else {
            Target::Object(object)
        },
        method: Some(route.method),
        path: route.path(&[project.organisation_id, project.project_id, object.id]),
    })
}

pub(in crate::apply) fn prepare(reader: &impl Reader, command: &CommandV2) -> Decision<Plan> {
    match &command.mutation {
        Mutation::CreateDatabase { object, spec } => create(reader, *object, spec),
        Mutation::BindDatabase { object, service_id } => {
            bind(reader, *object, command.if_match, *service_id)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn create(reader: &impl Reader, object: Object, spec: &DatabaseSpec) -> Decision<Plan> {
    let project = scope(object)?;
    required(reader, project_object(project))?;
    if object.id.is_nil() || !canaveral_domain_foundation::label(&spec.name) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let subject = Subject::Object(object);
    let name = RecordKey::DatabaseName(project, spec.name.clone());
    if reader.get(&RecordKey::Subject(subject))?.is_some() || reader.get(&name)?.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let mut plan = Plan::returning(
        subject,
        Resource::Database(Box::new(Database {
            id: object.id,
            project,
            version: 1,
            spec: spec.clone(),
            service_id: None,
        })),
    );
    plan.put(name, Record::DatabaseName(object.id));
    Ok(plan)
}

fn bind(
    reader: &impl Reader,
    object: Object,
    expected: Option<Version>,
    service_id: Option<Uuid>,
) -> Decision<Plan> {
    let project = scope(object)?;
    let Resource::Database(mut database) = required(reader, object)? else {
        return Err(StoreError::Corrupt.into());
    };
    if expected.ok_or(ErrorCode::PreconditionRequired)? != database.version {
        return Ok(Plan::new(Applied::PermanentVersionConflict {
            version: database.version,
        }));
    }
    if database.service_id == service_id {
        return Ok(Plan::new(Applied::Resource(Resource::Database(database))));
    }

    let service = |id| {
        obj(
            Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            },
            id,
        )
    };
    let next_binding = if let Some(id) = service_id {
        if id.is_nil() {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let object = service(id);
        let Resource::Permanent(value) = required(reader, object)? else {
            return Err(StoreError::Corrupt.into());
        };
        if value.project != project
            || value.id != id
            || !matches!(value.spec.workload, PermanentConfig::Service(_))
        {
            return Err(StoreError::Corrupt.into());
        }
        if value.state != PermanentState::Desired {
            return Err(ErrorCode::PermanentBusy.into());
        }
        let count = bindings(reader, object)?
            .checked_add(1)
            .ok_or(StoreError::Corrupt)?;
        Some((object, count))
    } else {
        None
    };
    let previous_binding = database.service_id;
    database.service_id = service_id;
    database.version = database.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    let mut plan = Plan::returning(Subject::Object(object), Resource::Database(database));
    if let Some(previous_id) = previous_binding {
        let object = service(previous_id);
        let count = bindings(reader, object)?
            .checked_sub(1)
            .ok_or(StoreError::Corrupt)?;
        put_bindings(&mut plan, object, count);
    }
    if let Some((object, count)) = next_binding {
        put_bindings(&mut plan, object, count);
    }
    Ok(plan)
}

pub(in crate::apply) fn require_unbound(reader: &impl Reader, service: Object) -> Decision<()> {
    if bindings(reader, service)? != 0 {
        return Err(ErrorCode::ParentNotEmpty.into());
    }
    Ok(())
}

pub(in crate::apply) fn project_has_databases(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<bool> {
    Ok(reader
        .next_object_id(Collection::Databases { project }, None)?
        .is_some())
}

fn bindings(reader: &impl Reader, service: Object) -> StorageResult<u64> {
    match reader.get(&RecordKey::DatabaseService(service))? {
        None => Ok(0),
        Some(Record::DatabaseServiceCount(count)) if count > 0 => Ok(count),
        _ => Err(StoreError::Corrupt),
    }
}

fn put_bindings(plan: &mut Plan, service: Object, count: u64) {
    let record = if count == 0 {
        Record::Pruned
    } else {
        Record::DatabaseServiceCount(count)
    };
    plan.put(RecordKey::DatabaseService(service), record);
}
