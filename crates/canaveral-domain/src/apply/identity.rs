//! Identity inside apply: who the caller is, the policy check every read and
//! mutation passes, and the Identity handlers.

use super::*;

pub(super) mod session;
pub(super) mod setup;
pub(super) mod tenant;

/// Validate before proposal so a pasted Canaveral token never enters the log.
pub fn validate_setup_note(note: &str) -> Result<(), ErrorCode> {
    if mutation::name(note).is_err()
        || [
            CredentialKind::Setup,
            CredentialKind::Join,
            CredentialKind::Session,
            CredentialKind::ProjectKey,
        ]
        .iter()
        .any(|kind| note.contains(kind.prefix()))
    {
        return Err(ErrorCode::InvalidRequest);
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum Identity {
    Anonymous,
    Node(NodeActor),
    Join(Verifier),
    Revoked,
    Internal,
    Setup {
        verifier: Verifier,
        usable: bool,
    },
    Person {
        account: Uuid,
        operator: bool,
    },
    Key {
        object: Object,
        read: bool,
        ephemeral_use: bool,
        permanent_write: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) enum Target {
    Public,
    Installation,
    Organisation(Uuid),
    Project(ProjectScope),
    Object(Object),
}

impl Target {
    pub(super) fn scopes(self) -> (Option<Uuid>, Option<ProjectScope>) {
        match self {
            Self::Organisation(org) => (Some(org), None),
            Self::Project(project) => (Some(project.organisation_id), Some(project)),
            Self::Object(object) => match object.collection {
                Collection::Organisations => (Some(object.id), None),
                Collection::Projects { organisation_id } => (
                    Some(organisation_id),
                    Some(ProjectScope {
                        organisation_id,
                        project_id: object.id,
                    }),
                ),
                collection => (collection.organisation(), collection.project()),
            },
            _ => (None, None),
        }
    }
}

pub(super) fn grant(reader: &impl Reader, key: RecordKey) -> StorageResult<Option<Resource>> {
    match reader.get(&key)? {
        Some(Record::Grant(object)) => object_resource(reader, object),
        None | Some(Record::Tombstone) => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn setup_usable(
    reader: &impl Reader,
    verifier: Verifier,
    setup: &SetupRecord,
    at: Timestamp,
) -> StorageResult<bool> {
    if setup.redeemed || at >= setup.expires_at {
        return Ok(false);
    }
    let Some(member) = setup.member else {
        return Ok(reader.get(&RecordKey::BootstrapSetup)? == Some(Record::PendingSetup(verifier)));
    };
    let Some(Resource::OrganisationMember(value)) = object_resource(reader, member)? else {
        return Ok(false);
    };
    let Some(org) = organisation(reader, value.organisation_id)? else {
        return Ok(false);
    };
    Ok(value.account_id.is_none()
        && org.state == OrganisationState::Active
        && reader.get(&RecordKey::PendingSetup(member))? == Some(Record::PendingSetup(verifier)))
}

pub(super) fn identify(
    reader: &impl Reader,
    actor: Actor,
    at: Timestamp,
) -> StorageResult<Identity> {
    Ok(match actor {
        Actor::Anonymous => Identity::Anonymous,
        Actor::Node(node) => Identity::Node(node),
        Actor::Join(verifier) => Identity::Join(verifier),
        Actor::Internal => Identity::Internal,
        Actor::Setup(verifier) => {
            let usable = match reader.get(&RecordKey::Setup(verifier))? {
                Some(Record::Setup(setup)) => setup_usable(reader, verifier, &setup, at)?,
                None => false,
                _ => return Err(StoreError::Corrupt),
            };
            Identity::Setup { verifier, usable }
        }
        Actor::Session(verifier) => match reader.get(&RecordKey::Session(verifier))? {
            Some(Record::Session {
                session,
                revoked: false,
            }) if at < session.expires_at => {
                match resource(reader, Subject::Account(session.account_id))? {
                    Some(Resource::Account(account)) => Identity::Person {
                        account: account.id,
                        operator: account.operator,
                    },
                    _ => return Err(StoreError::Corrupt),
                }
            }
            Some(Record::Session { .. }) | None => Identity::Revoked,
            _ => return Err(StoreError::Corrupt),
        },
        Actor::ProjectKey(verifier) => match reader.get(&RecordKey::ProjectKey(verifier))? {
            Some(Record::Grant(object)) => match object_resource(reader, object)? {
                Some(Resource::ProjectKey(key)) => {
                    let active = organisation(reader, key.project.organisation_id)?
                        .is_some_and(|org| org.state == OrganisationState::Active)
                        && object_resource(reader, project_object(key.project))?.is_some();
                    if !active {
                        Identity::Revoked
                    } else {
                        Identity::Key {
                            object,
                            read: key.actions.contains(&KeyAction::ProjectRead),
                            ephemeral_use: key.actions.contains(&KeyAction::EphemeralUse),
                            permanent_write: key.actions.contains(&KeyAction::PermanentWrite),
                        }
                    }
                }
                None => Identity::Revoked,
                _ => return Err(StoreError::Corrupt),
            },
            Some(Record::Tombstone) | None => Identity::Revoked,
            _ => return Err(StoreError::Corrupt),
        },
    })
}

pub(super) fn membership_objects(
    reader: &impl Reader,
    account: Uuid,
) -> StorageResult<Vec<Object>> {
    match reader.get(&RecordKey::AccountMemberships(account))? {
        None => Ok(Vec::new()),
        Some(Record::Memberships(objects)) => Ok(objects),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn account_name(reader: &impl Reader, id: Uuid) -> StorageResult<String> {
    match resource(reader, Subject::Account(id))? {
        Some(Resource::Account(account)) => Ok(account.display_name),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn project_member_account(
    reader: &impl Reader,
    member: &ProjectMember,
) -> StorageResult<Option<Uuid>> {
    let object = obj(
        Collection::OrganisationMembers {
            organisation_id: member.project.organisation_id,
        },
        member.organisation_member_id,
    );
    match object_resource(reader, object)? {
        Some(Resource::OrganisationMember(member)) => {
            member.account_id.map(Some).ok_or(StoreError::Corrupt)
        }
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn project_member_name(reader: &impl Reader, value: &mut Resource) -> Decision<()> {
    match value {
        Resource::OrganisationMember(member) if member.display_name.is_none() => {
            member.display_name = member
                .account_id
                .map(|id| account_name(reader, id))
                .transpose()?;
        }
        Resource::ProjectMember(member) if member.display_name.is_none() => {
            let account = project_member_account(reader, member)?.ok_or(ErrorCode::NotFound)?;
            member.display_name = Some(account_name(reader, account)?);
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn me(reader: &impl Reader, account_id: Uuid) -> Decision<Me> {
    let Some(Resource::Account(account)) = resource(reader, Subject::Account(account_id))? else {
        return Err(StoreError::Corrupt.into());
    };
    let memberships = membership_objects(reader, account_id)?
        .into_iter()
        .map(|object| match object_resource(reader, object)? {
            Some(Resource::OrganisationMember(mut member))
                if member.account_id == Some(account_id) =>
            {
                member.display_name = Some(account.display_name.clone());
                Ok(member)
            }
            _ => Err(StoreError::Corrupt),
        })
        .collect::<StorageResult<_>>()?;
    Ok(Me {
        account,
        memberships,
    })
}

pub(super) fn check(
    reader: &impl Reader,
    identity: Identity,
    action: Action,
    target: Target,
) -> Decision<()> {
    let (org, project) = target.scopes();
    let mut visible = matches!(target, Target::Public | Target::Installation);
    let principal = match identity {
        Identity::Anonymous | Identity::Join(_) => Principal::Anonymous,
        Identity::Node(_) => Principal::Node,
        Identity::Revoked => Principal::RevokedSession,
        Identity::Internal => Principal::Internal,
        Identity::Setup { usable, .. } => Principal::Setup { usable },
        Identity::Key {
            object,
            read,
            ephemeral_use,
            permanent_write,
        } => {
            let in_project = project.is_some() && project == object.collection.project();
            visible |= in_project
                && read
                && matches!(
                    target,
                    Target::Project(_)
                        | Target::Object(Object {
                            collection: Collection::Projects { .. },
                            ..
                        })
                );
            Principal::ProjectKey {
                in_project,
                project_read: read,
                ephemeral_use,
                permanent_write,
            }
        }
        Identity::Person { account, operator } => {
            let mut organisation_role = None;
            let mut project_role = None;
            visible |= operator
                && matches!(
                    target,
                    Target::Object(Object {
                        collection: Collection::Nodes,
                        ..
                    })
                );
            if let Some(org_id) = org {
                if operator {
                    visible |= matches!(
                        target,
                        Target::Organisation(_)
                            | Target::Object(Object {
                                collection: Collection::Organisations,
                                ..
                            })
                    );
                }
                if organisation(reader, org_id)?
                    .is_some_and(|org| org.state == OrganisationState::Active)
                {
                    if let Some(Resource::OrganisationMember(member)) =
                        grant(reader, RecordKey::OrganisationGrant(org_id, account))?
                    {
                        organisation_role = Some(member.role);
                        if let Some(project) = project {
                            if let Some(Resource::ProjectMember(grant)) =
                                grant(reader, RecordKey::ProjectGrant(project, member.id))?
                            {
                                project_role = Some(grant.role);
                            }
                        }
                        visible |= match target {
                            Target::Organisation(_) => true,
                            Target::Project(_) => {
                                project_role.is_some() || member.role == OrganisationRole::Owner
                            }
                            Target::Object(object) => match object.collection {
                                Collection::Organisations => true,
                                Collection::Projects { .. } => {
                                    project_role.is_some() || member.role == OrganisationRole::Owner
                                }
                                Collection::OrganisationMembers { .. }
                                | Collection::SetupCredentials { .. } => {
                                    member.role == OrganisationRole::Owner
                                }
                                Collection::ProjectMembers { .. }
                                | Collection::ProjectKeys { .. } => {
                                    project_role == Some(ProjectRole::Owner)
                                }
                                Collection::Permanent { .. }
                                | Collection::Volumes { .. }
                                | Collection::Ephemeral { .. } => project_role.is_some(),
                                Collection::LiveVolumes { .. }
                                | Collection::VolumeReferences { .. }
                                | Collection::VolumeEngineFloors { .. }
                                | Collection::PermanentLive { .. }
                                | Collection::PermanentReconcile
                                | Collection::HostnameReconcile
                                | Collection::PermanentRuns { .. } => false,
                                Collection::Nodes
                                | Collection::JoinTokens
                                | Collection::EphemeralWaiting
                                | Collection::EphemeralHoldDeadline
                                | Collection::EphemeralTerminal
                                | Collection::EphemeralRank { .. }
                                | Collection::EphemeralShapes { .. }
                                | Collection::EphemeralShapeQueue { .. }
                                | Collection::EphemeralPriority { .. } => false,
                            },
                            _ => false,
                        };
                    }
                }
            }
            Principal::Session {
                operator,
                organisation: organisation_role,
                project: project_role,
            }
        }
    };
    // Do not distinguish a missing named object from a foreign one on denial.
    if visible && action != Action::ListOrganisations {
        visible = match target {
            Target::Object(object) => object_resource(reader, object)?.is_some(),
            Target::Organisation(id) => organisation(reader, id)?.is_some(),
            Target::Project(project) => object_resource(reader, project_object(project))?.is_some(),
            _ => true,
        };
    }
    authorise(
        principal,
        action,
        if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        },
    )?;
    Ok(())
}

pub(super) fn grant_candidates(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    mut after: Option<Uuid>,
    limit: u16,
) -> Decision<GrantCandidatePage> {
    check(
        reader,
        identity,
        LIST_GRANT_CANDIDATES.action(),
        Target::Project(project),
    )?;
    required(reader, project_object(project))?;
    let limit = page_size(limit)?;
    let collection = Collection::OrganisationMembers {
        organisation_id: project.organisation_id,
    };
    let mut items: Vec<GrantCandidate> = Vec::new();
    loop {
        let rows = reader.objects(collection, after, MAX_PAGE_SIZE.into())?;
        let done = rows.len() < MAX_PAGE_SIZE.into();
        for (object, row) in rows {
            after = Some(object.id);
            let Record::Resource(Resource::OrganisationMember(OrganisationMember {
                account_id: Some(account_id),
                ..
            })) = row
            else {
                continue;
            };
            if items.len() == limit {
                return Ok(GrantCandidatePage {
                    next_after: items.last().map(|item| item.membership_id),
                    items,
                });
            }
            items.push(GrantCandidate {
                membership_id: object.id,
                display_name: account_name(reader, account_id)?,
            });
        }
        if done {
            return Ok(GrantCandidatePage {
                next_after: None,
                items,
            });
        }
    }
}

pub(super) fn check_watch(
    reader: &impl Reader,
    identity: Identity,
    scope: WatchScope,
) -> Decision<WatchGrant> {
    let (action, target) = match scope {
        WatchScope::Installation => (WATCH_RESOURCES.actions[0], Target::Installation),
        WatchScope::Organisation { organisation_id } => (
            WATCH_RESOURCES.actions[1],
            Target::Organisation(organisation_id),
        ),
        WatchScope::Project { project } => (WATCH_RESOURCES.actions[2], Target::Project(project)),
    };
    check(reader, identity, action, target)?;
    if let WatchScope::Project { project } = scope {
        required(reader, project_object(project))?;
    }
    let (membership_revision, scope_revision) = match (identity, scope) {
        (Identity::Person { account, .. }, WatchScope::Organisation { organisation_id }) => (
            access_revision(
                reader,
                RecordKey::MembershipRevision(organisation_id, account),
            )?,
            access_revision(
                reader,
                RecordKey::OrganisationWatchRevision(organisation_id, account),
            )?,
        ),
        (Identity::Person { account, .. }, WatchScope::Project { project }) => (
            access_revision(
                reader,
                RecordKey::MembershipRevision(project.organisation_id, account),
            )?,
            access_revision(reader, RecordKey::ProjectWatchRevision(account, project))?,
        ),
        _ => (Cursor::default(), Cursor::default()),
    };
    let organisation_revision = match target.scopes().0 {
        Some(id) => access_revision(reader, RecordKey::OrganisationRevision(id))?,
        None => Cursor::default(),
    };
    Ok(WatchGrant {
        membership_revision,
        scope_revision,
        organisation_revision,
    })
}

pub(super) fn access_revision(reader: &impl Reader, key: RecordKey) -> StorageResult<Cursor> {
    match reader.get(&key)? {
        None => Ok(Cursor::default()),
        Some(Record::AccessRevision(revision)) => Ok(revision),
        _ => Err(StoreError::Corrupt),
    }
}

/// Identity's own admission: a setup credential is usable only by the caller
/// it was issued to, before any other owner's guard runs.
pub(super) fn guard(tx: &impl Reader, identity: Identity, command: &CommandV2) -> Decision<()> {
    match command.mutation {
        Mutation::AcceptSetup { verifier } => {
            if !matches!(identity, Identity::Person { .. })
                || !matches!(tx.get(&RecordKey::Setup(verifier))?, Some(Record::Setup(ref setup))
                    if setup.member.is_some() && setup_usable(tx, verifier, setup, command.at)?)
            {
                return Err(ErrorCode::InvalidCredentials.into());
            }
        }
        Mutation::RedeemSetup { .. }
            if !matches!(identity, Identity::Setup { usable: true, .. }) =>
        {
            return Err(ErrorCode::InvalidCredentials.into());
        }
        _ => {}
    }
    Ok(())
}

/// Identity's reads: the caller's own account, setup and session, the
/// accounts a project may grant to, and a lease key's previous grant.
pub(super) fn read(
    reader: &impl Reader,
    identity: Identity,
    actor: Actor,
    kind: QueryKind,
) -> Decision<View> {
    Ok(match kind {
        QueryKind::GrantCandidates {
            project,
            after,
            limit,
        } => View::GrantCandidates(grant_candidates(reader, identity, project, after, limit)?),
        QueryKind::LeaseKeyPrevious { scope } => {
            View::LeaseKeyPrevious(lease_key::previous(reader, identity, scope)?)
        }
        QueryKind::Me => {
            check(reader, identity, GET_ME.action(), Target::Public)?;
            let Identity::Person { account, .. } = identity else {
                return Err(StoreError::Corrupt.into());
            };
            View::Me(me(reader, account)?)
        }
        QueryKind::CheckSetup => match identity {
            Identity::Setup { usable: true, .. } => View::SetupUsable,
            _ => return Err(ErrorCode::InvalidCredentials.into()),
        },
        QueryKind::Login { account_id } => {
            check(reader, identity, Action::Internal, Target::Public)?;
            match (
                resource(reader, Subject::Account(account_id))?,
                reader.get(&RecordKey::Password(account_id))?,
            ) {
                (Some(Resource::Account(account)), Some(Record::Password(password))) => {
                    View::Login {
                        account_id,
                        version: account.version,
                        password,
                    }
                }
                (None, None) => return Err(ErrorCode::InvalidCredentials.into()),
                _ => return Err(StoreError::Corrupt.into()),
            }
        }
        QueryKind::Session => {
            check(reader, identity, GET_ME.action(), Target::Public)?;
            let Actor::Session(verifier) = actor else {
                return Err(StoreError::Corrupt.into());
            };
            let Some(Record::Session { session, .. }) =
                reader.get(&RecordKey::Session(verifier))?
            else {
                return Err(StoreError::Corrupt.into());
            };
            View::Session(session)
        }
        _ => return Err(StoreError::Corrupt.into()),
    })
}

#[cfg(test)]
mod tests;
