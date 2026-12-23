//! Tenants: organisations, projects, their members and keys, and deleting them.

use super::session::person;
use super::setup::{add_setup, link_membership};
use super::*;
use crate::apply::mutation::{bumped, expect_version, free, name};

/// Whether a project holds anything other owners keep for it: ephemeral
/// requests waiting or held, volumes or permanent resources. Composition reads
/// it from those owners before a tenant command, so Identity decides when to
/// refuse a project deletion without reading their records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum ProjectEmpty {
    /// The command does not delete a project.
    NotAsked,
    Empty,
    InUse,
}

/// What a tenant command removed or demoted, for the owners that keep
/// records about projects and project members to forget them in the same
/// transaction.
#[derive(Debug, Default, Eq, PartialEq)]
pub(in crate::apply) struct TenantEffects {
    /// A deleted project.
    pub removed_project: Option<ProjectScope>,
    /// Deleted project members, in the order Identity deleted them.
    pub removed_members: Vec<Object>,
    /// A project member whose new role may not publish.
    pub no_longer_publisher: Option<Object>,
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    emptiness: ProjectEmpty,
) -> Decision<(Plan, TenantEffects)> {
    let mut effects = TenantEffects::default();
    let plan = plan(reader, identity, command, emptiness, &mut effects)?;
    Ok((plan, effects))
}

fn plan(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    emptiness: ProjectEmpty,
    effects: &mut TenantEffects,
) -> Decision<Plan> {
    let at = command.at;

    let version = command.if_match;
    match &command.mutation {
        Mutation::CreateOrganisation {
            organisation_id,
            name: new_name,
            first_owner_id,
            setup,
        } => {
            name(new_name)?;
            let org = obj(Collection::Organisations, *organisation_id);
            free(reader, org)?;
            let mut plan = Plan::returning(
                Subject::Object(org),
                Resource::Organisation(Organisation {
                    id: *organisation_id,
                    name: new_name.clone(),
                    state: OrganisationState::Active,
                    created_at: at,
                    version: 1,
                    member_count: 1,
                    project_count: 0,
                    owner_setup: if setup.is_some() {
                        OwnerSetup::Pending
                    } else {
                        OwnerSetup::Complete
                    },
                }),
            );
            let mut member = new_org_member(
                *organisation_id,
                *first_owner_id,
                OrganisationRole::Owner,
                at,
            );
            let object = obj(
                Collection::OrganisationMembers {
                    organisation_id: *organisation_id,
                },
                *first_owner_id,
            );
            if let Some(setup) = setup {
                add_setup(
                    reader,
                    &mut plan,
                    object,
                    setup,
                    person(identity)?,
                    at,
                    None,
                )?;
            } else {
                link_membership(reader, &mut plan, object, &mut member, person(identity)?)?;
            }
            plan.upsert(
                Subject::Object(object),
                Resource::OrganisationMember(member),
            );
            Ok(plan)
        }
        Mutation::EditOrganisation {
            organisation_id,
            state,
        } => {
            let mut org = live_organisation(reader, *organisation_id)?;
            expect_version(org.version, version)?;
            if org.state == *state {
                return Ok(Plan::new(Applied::Resource(Resource::Organisation(org))));
            }
            org.state = *state;
            let subject = Subject::Object(obj(Collection::Organisations, org.id));
            let mut plan = Plan::returning(subject, bumped(Resource::Organisation(org))?);
            bump_access(
                reader,
                &mut plan,
                OrganisationRevisionKey::new(*organisation_id),
            )?;
            Ok(plan)
        }
        Mutation::CreateOrganisationMember {
            organisation_id,
            member_id,
            role,
            setup,
        } => {
            let org = live_organisation(reader, *organisation_id)?;
            let object = obj(
                Collection::OrganisationMembers {
                    organisation_id: *organisation_id,
                },
                *member_id,
            );
            free(reader, object)?;
            let mut plan = Plan::returning(
                Subject::Object(object),
                Resource::OrganisationMember(new_org_member(
                    *organisation_id,
                    *member_id,
                    *role,
                    at,
                )),
            );
            add_setup(
                reader,
                &mut plan,
                object,
                setup,
                person(identity)?,
                at,
                None,
            )?;
            change_org_count(&mut plan, org, 1, 0)?;
            Ok(plan)
        }
        Mutation::EditOrganisationMember {
            organisation_id,
            member_id,
            role,
        } => {
            let object = obj(
                Collection::OrganisationMembers {
                    organisation_id: *organisation_id,
                },
                *member_id,
            );
            let Resource::OrganisationMember(mut member) = required(reader, object)? else {
                return Err(StoreError::Corrupt.into());
            };
            expect_version(member.version, version)?;
            if *role != OrganisationRole::Owner {
                other_org_owner(reader, object, &member)?;
            }
            let account = if member.role != *role {
                member.account_id
            } else {
                None
            };
            member.role = *role;
            let mut plan = Plan::returning(
                Subject::Object(object),
                bumped(Resource::OrganisationMember(member))?,
            );
            if let Some(account) = account {
                bump_access(
                    reader,
                    &mut plan,
                    OrganisationWatchRevisionKey::new(*organisation_id, account),
                )?;
            }
            Ok(plan)
        }
        Mutation::CreateProject {
            project,
            name: new_name,
            first_owner_id,
        } => {
            name(new_name)?;
            let org = live_organisation(reader, project.organisation_id)?;
            let object = project_object(*project);
            free(reader, object)?;
            let Some(Resource::OrganisationMember(owner)) = grant(
                reader,
                OrganisationGrantKey::new(project.organisation_id, person(identity)?),
            )?
            else {
                return Err(StoreError::Corrupt.into());
            };
            let mut plan = Plan::returning(
                Subject::Object(object),
                Resource::Project(Project {
                    id: project.project_id,
                    project: *project,
                    name: new_name.clone(),
                    created_at: at,
                    version: 1,
                }),
            );
            let first_owner =
                new_project_member(*project, *first_owner_id, owner.id, ProjectRole::Owner, at);
            put_project_member(&mut plan, first_owner);
            change_org_count(&mut plan, org, 0, 1)?;
            Ok(plan)
        }
        Mutation::EditProject {
            project,
            name: new_name,
        } => {
            name(new_name)?;
            let object = project_object(*project);
            let Resource::Project(mut value) = required(reader, object)? else {
                return Err(StoreError::Corrupt.into());
            };
            expect_version(value.version, version)?;
            value.name.clone_from(new_name);
            Ok(Plan::returning(
                Subject::Object(object),
                bumped(Resource::Project(value))?,
            ))
        }
        Mutation::CreateProjectMember {
            project,
            member_id,
            organisation_member_id,
            role,
        } => {
            required(reader, project_object(*project))?;
            let membership = obj(
                Collection::OrganisationMembers {
                    organisation_id: project.organisation_id,
                },
                *organisation_member_id,
            );
            let Resource::OrganisationMember(OrganisationMember {
                account_id: Some(account),
                role: org_role,
                ..
            }) = required(reader, membership)?
            else {
                return Err(ErrorCode::NotFound.into());
            };
            let object = obj(Collection::ProjectMembers { project: *project }, *member_id);
            free(reader, object)?;
            if grant(
                reader,
                ProjectGrantKey::new(*project, *organisation_member_id),
            )?
            .is_some()
            {
                return Err(ErrorCode::AlreadyExists.into());
            }
            let value =
                new_project_member(*project, *member_id, *organisation_member_id, *role, at);
            let mut plan = Plan::new(Applied::Resource(Resource::ProjectMember(value.clone())));
            put_project_member(&mut plan, value);
            if org_role != OrganisationRole::Owner || *role == ProjectRole::Owner {
                bump_access(
                    reader,
                    &mut plan,
                    OrganisationWatchRevisionKey::new(project.organisation_id, account),
                )?;
            }
            Ok(plan)
        }
        Mutation::EditProjectMember {
            project,
            member_id,
            role,
        } => {
            let object = obj(Collection::ProjectMembers { project: *project }, *member_id);
            let Resource::ProjectMember(mut value) = required(reader, object)? else {
                return Err(StoreError::Corrupt.into());
            };
            expect_version(value.version, version)?;
            if *role != ProjectRole::Owner {
                other_project_owner(reader, object, &value)?;
            }
            let changed = value.role != *role;
            let membership = value.organisation_member_id;
            value.role = *role;
            let mut plan = Plan::returning(
                Subject::Object(object),
                bumped(Resource::ProjectMember(value))?,
            );
            // Under the earlier rule a member could hold the permission.
            if *role == ProjectRole::Viewer
                || (*role == ProjectRole::Member && identity.rules() == ProjectRules::OwnersBuild)
            {
                effects.no_longer_publisher = Some(object);
            }
            if changed {
                touch_project_member(reader, &mut plan, *project, membership)?;
            }
            Ok(plan)
        }
        Mutation::CreateProjectKey {
            project,
            key_id,
            name: new_name,
            actions,
            verifier,
        } => {
            name(new_name)?;
            if actions.len() > 3
                || actions
                    .iter()
                    .enumerate()
                    .any(|(i, action)| actions[..i].contains(action))
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
            required(reader, project_object(*project))?;
            let object = obj(Collection::ProjectKeys { project: *project }, *key_id);
            free(reader, object)?;
            let binding = ProjectKeyKey::new(*verifier);
            if records::contains(reader, binding)? {
                return Err(ErrorCode::AlreadyExists.into());
            }
            let mut plan = Plan::returning(
                Subject::Object(object),
                Resource::ProjectKey(ProjectKey {
                    id: *key_id,
                    project: *project,
                    name: new_name.clone(),
                    actions: actions.clone(),
                    created_at: at,
                    version: 1,
                }),
            );
            records::stage(&mut plan, binding, GrantRow::Grant(object));
            Ok(plan)
        }
        Mutation::Delete { object } => delete(reader, *object, version, emptiness, effects),
        Mutation::IssueLeaseKey {
            scope,
            generation,
            previous,
            verifier,
        } => lease_key::issue(
            reader,
            identity,
            at,
            *scope,
            *generation,
            *previous,
            *verifier,
        ),
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(super) fn live_organisation(reader: &impl Reader, id: Uuid) -> Decision<Organisation> {
    organisation(reader, id)?.ok_or(ErrorCode::NotFound.into())
}

fn change_org_count(
    plan: &mut Plan,
    mut org: Organisation,
    members: i64,
    projects: i64,
) -> Decision<()> {
    org.member_count = org
        .member_count
        .checked_add_signed(members)
        .ok_or(StoreError::Corrupt)?;
    org.project_count = org
        .project_count
        .checked_add_signed(projects)
        .ok_or(StoreError::Corrupt)?;
    let subject = Subject::Object(obj(Collection::Organisations, org.id));
    plan.upsert(subject, bumped(Resource::Organisation(org))?);
    Ok(())
}

fn new_org_member(
    organisation_id: Uuid,
    id: Uuid,
    role: OrganisationRole,
    at: Timestamp,
) -> OrganisationMember {
    OrganisationMember {
        id,
        organisation_id,
        account_id: None,
        display_name: None,
        role,
        created_at: at,
        version: 1,
    }
}

fn new_project_member(
    project: ProjectScope,
    id: Uuid,
    organisation_member_id: Uuid,
    role: ProjectRole,
    at: Timestamp,
) -> ProjectMember {
    ProjectMember {
        id,
        project,
        organisation_member_id,
        display_name: None,
        role,
        created_at: at,
        version: 1,
    }
}

fn bump_access<K: scope::OwnedKey<Value = Cursor>>(
    reader: &impl Reader,
    plan: &mut Plan,
    key: K,
) -> Decision<()> {
    let next = reader
        .change_bounds()?
        .1
         .0
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    records::stage(plan, key, Cursor(next));
    Ok(())
}

fn touch_project_member(
    reader: &impl Reader,
    plan: &mut Plan,
    project: ProjectScope,
    member_id: Uuid,
) -> Decision<()> {
    let membership = obj(
        Collection::OrganisationMembers {
            organisation_id: project.organisation_id,
        },
        member_id,
    );
    let Resource::OrganisationMember(OrganisationMember {
        account_id: Some(account),
        ..
    }) = required(reader, membership)?
    else {
        return Err(StoreError::Corrupt.into());
    };
    bump_access(
        reader,
        plan,
        OrganisationWatchRevisionKey::new(project.organisation_id, account),
    )?;
    bump_access(reader, plan, ProjectWatchRevisionKey::new(account, project))
}

fn put_project_member(plan: &mut Plan, value: ProjectMember) {
    let object = obj(
        Collection::ProjectMembers {
            project: value.project,
        },
        value.id,
    );
    records::stage(
        plan,
        ProjectGrantKey::new(value.project, value.organisation_member_id),
        GrantRow::Grant(object),
    );
    plan.upsert(Subject::Object(object), Resource::ProjectMember(value));
}

pub(in crate::apply) fn any_object(
    reader: &impl Reader,
    collection: Collection,
    mut predicate: impl FnMut(Object, Resource) -> Decision<bool>,
) -> Decision<bool> {
    let mut after = None;
    loop {
        let rows = reader.objects(collection, after, MAX_PAGE_SIZE.into())?;
        let done = rows.len() < MAX_PAGE_SIZE.into();
        for (object, row) in rows {
            after = Some(object.id);
            if let Record::Resource(resource) = row {
                if predicate(object, resource)? {
                    return Ok(true);
                }
            }
        }
        if done {
            return Ok(false);
        }
    }
}

fn other_org_owner(
    reader: &impl Reader,
    object: Object,
    member: &OrganisationMember,
) -> Decision<()> {
    if member.role != OrganisationRole::Owner {
        return Ok(());
    }
    let active_required = member.account_id.is_some();
    let another = any_object(reader, object.collection, |candidate, resource| {
        Ok(candidate != object
            && matches!(resource, Resource::OrganisationMember(value)
            if value.role == OrganisationRole::Owner && (!active_required || value.account_id.is_some())))
    })?;
    if !another {
        return Err(ErrorCode::LastOwner.into());
    }
    Ok(())
}

fn other_project_owner(
    reader: &impl Reader,
    object: Object,
    member: &ProjectMember,
) -> Decision<()> {
    if member.role != ProjectRole::Owner {
        return Ok(());
    }
    let another = any_object(reader, object.collection, |candidate, resource| {
        Ok(candidate != object
            && matches!(resource, Resource::ProjectMember(value) if value.role == ProjectRole::Owner))
    })?;
    if !another {
        return Err(ErrorCode::LastOwner.into());
    }
    Ok(())
}

fn delete(
    reader: &impl Reader,
    object: Object,
    version: Option<Version>,
    emptiness: ProjectEmpty,
    effects: &mut TenantEffects,
) -> Decision<Plan> {
    let value = required(reader, object)?;
    let actual_version = value.version();
    expect_version(actual_version, version)?;
    let mut plan = Plan::new(Applied::Empty);
    match value {
        Resource::OrganisationMember(member) => {
            other_org_owner(reader, object, &member)?;
            let projects = Collection::Projects {
                organisation_id: member.organisation_id,
            };
            if any_object(reader, projects, |project, _| {
                let scope = ProjectScope {
                    organisation_id: member.organisation_id,
                    project_id: project.id,
                };
                Ok(grant(reader, ProjectGrantKey::new(scope, member.id))?.is_some())
            })? {
                return Err(ErrorCode::ParentNotEmpty.into());
            }
            if let Some(account) = member.account_id {
                records::stage(
                    &mut plan,
                    OrganisationGrantKey::new(member.organisation_id, account),
                    GrantRow::Tombstone,
                );
                let mut memberships = membership_objects(reader, account)?;
                memberships.retain(|member| *member != object);
                records::stage(&mut plan, MembershipsKey::new(account), memberships);
                bump_access(
                    reader,
                    &mut plan,
                    MembershipRevisionKey::new(member.organisation_id, account),
                )?;
            }
            records::stage_prune(&mut plan, PendingSetupKey::new(object));
            change_org_count(
                &mut plan,
                live_organisation(reader, member.organisation_id)?,
                -1,
                0,
            )?;
        }
        Resource::Project(project) => {
            let scope = project.project;
            match emptiness {
                ProjectEmpty::Empty => {}
                ProjectEmpty::InUse => return Err(ErrorCode::ParentNotEmpty.into()),
                ProjectEmpty::NotAsked => return Err(StoreError::Corrupt.into()),
            }
            if any_object(
                reader,
                Collection::ProjectKeys { project: scope },
                |_, _| Ok(true),
            )? {
                return Err(ErrorCode::ParentNotEmpty.into());
            }
            let mut sole_owner = None;
            let nonempty = any_object(
                reader,
                Collection::ProjectMembers { project: scope },
                |object, member| {
                    if sole_owner.is_some() {
                        return Ok(true);
                    }
                    let Resource::ProjectMember(member) = member else {
                        return Err(StoreError::Corrupt.into());
                    };
                    if member.role != ProjectRole::Owner {
                        return Ok(true);
                    }
                    sole_owner = Some((object, member.organisation_member_id, member.version));
                    Ok(false)
                },
            )?;
            if nonempty {
                return Err(ErrorCode::ParentNotEmpty.into());
            }
            if let Some((owner, organisation_member_id, version)) = sole_owner {
                records::stage(
                    &mut plan,
                    ProjectGrantKey::new(scope, organisation_member_id),
                    GrantRow::Tombstone,
                );
                touch_project_member(reader, &mut plan, scope, organisation_member_id)?;
                effects.removed_members.push(owner);
                plan.delete(owner, version)?;
            }
            effects.removed_project = Some(scope);
            change_org_count(
                &mut plan,
                live_organisation(reader, scope.organisation_id)?,
                0,
                -1,
            )?;
        }
        Resource::ProjectMember(member) => {
            effects.removed_members.push(object);
            other_project_owner(reader, object, &member)?;
            records::stage(
                &mut plan,
                ProjectGrantKey::new(member.project, member.organisation_member_id),
                GrantRow::Tombstone,
            );
            touch_project_member(
                reader,
                &mut plan,
                member.project,
                member.organisation_member_id,
            )?;
        }
        Resource::ProjectKey(_) => { /* Keep the verifier index reserved permanently. */ }
        _ => return Err(ErrorCode::NotFound.into()),
    }
    plan.delete(object, actual_version)?;
    Ok(plan)
}
