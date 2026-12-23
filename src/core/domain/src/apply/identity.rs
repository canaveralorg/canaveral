//! Identity inside apply: who the caller is, the policy check every read and
//! mutation passes, and the Identity handlers.

use super::*;

pub(super) mod grant;
pub(in crate::apply) mod lease_key;
mod prune;
mod records;
#[cfg(any(test, feature = "testing"))]
pub(super) mod testing;
// Identity's own record keys; only Identity builds them.
use records::{
    BootstrapRow, BootstrapSetupKey, GrantRow, MembershipRevisionKey, MembershipsKey,
    OrganisationGrantKey, OrganisationRevisionKey, OrganisationWatchRevisionKey, PasswordKey,
    PendingSetupKey, ProjectGrantKey, ProjectKeyKey, ProjectWatchRevisionKey, SessionIdKey,
    SessionKey, SessionRow, SetupKey,
};
// The queries other owners use instead of reading Identity's records.
// Pruning Identity's expired records, for the receipt sweep and the
// coordinator.
pub(super) use grant::{
    authorize, organisation_active, project_member_role, project_membership, require_project, Grant,
};
pub(super) use prune::{bootstrap_setup_active, prune_session, prune_setup, prune_target};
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
        /// The project rule this person's command was logged under.
        rules: ProjectRules,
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

pub(super) fn grant<K: scope::OwnedKey<Value = GrantRow>>(
    reader: &impl Reader,
    key: K,
) -> StorageResult<Option<Resource>> {
    match records::get(reader, key)? {
        Some(GrantRow::Grant(object)) => object_resource(reader, object),
        None | Some(GrantRow::Tombstone) => Ok(None),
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
        return Ok(
            records::get(reader, BootstrapSetupKey)? == Some(BootstrapRow::Pending(verifier))
        );
    };
    let Some(Resource::OrganisationMember(value)) = object_resource(reader, member)? else {
        return Ok(false);
    };
    let Some(org) = organisation(reader, value.organisation_id)? else {
        return Ok(false);
    };
    Ok(value.account_id.is_none()
        && org.state == OrganisationState::Active
        && records::get(reader, PendingSetupKey::new(member))? == Some(verifier))
}

pub(super) fn identify(
    reader: &impl Reader,
    actor: Actor,
    at: Timestamp,
) -> StorageResult<Identity> {
    identify_under(reader, actor, at, ProjectRules::OwnersBuild)
}

/// [`identify`] for a command logged under `rules`.
pub(super) fn identify_under(
    reader: &impl Reader,
    actor: Actor,
    at: Timestamp,
    rules: ProjectRules,
) -> StorageResult<Identity> {
    Ok(match actor {
        Actor::Anonymous => Identity::Anonymous,
        Actor::Node(node) => Identity::Node(node),
        Actor::Join(verifier) => Identity::Join(verifier),
        Actor::Internal => Identity::Internal,
        Actor::Setup(verifier) => {
            let usable = match records::get(reader, SetupKey::new(verifier))? {
                Some(setup) => setup_usable(reader, verifier, &setup, at)?,
                None => false,
            };
            Identity::Setup { verifier, usable }
        }
        Actor::Session(verifier) => match records::get(reader, SessionKey::new(verifier))? {
            Some(SessionRow {
                session,
                revoked: false,
            }) if at < session.expires_at => {
                match resource(reader, Subject::Account(session.account_id))? {
                    Some(Resource::Account(account)) => Identity::Person {
                        account: account.id,
                        operator: account.operator,
                        rules,
                    },
                    _ => return Err(StoreError::Corrupt),
                }
            }
            Some(SessionRow { .. }) | None => Identity::Revoked,
        },
        Actor::ProjectKey(verifier) => match records::get(reader, ProjectKeyKey::new(verifier))? {
            Some(GrantRow::Grant(object)) => match object_resource(reader, object)? {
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
            Some(GrantRow::Tombstone) | None => Identity::Revoked,
        },
    })
}

pub(super) fn membership_objects(
    reader: &impl Reader,
    account: Uuid,
) -> StorageResult<Vec<Object>> {
    Ok(records::get(reader, MembershipsKey::new(account))?.unwrap_or_default())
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
    grant::authorize(reader, identity, action, target).map(drop)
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
        route(OperationId::ListGrantCandidates).action(),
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
        WatchScope::Installation => (
            route(OperationId::WatchResources).actions[0],
            Target::Installation,
        ),
        WatchScope::Organisation { organisation_id } => (
            route(OperationId::WatchResources).actions[1],
            Target::Organisation(organisation_id),
        ),
        WatchScope::Project { project } => (
            route(OperationId::WatchResources).actions[2],
            Target::Project(project),
        ),
    };
    check(reader, identity, action, target)?;
    if let WatchScope::Project { project } = scope {
        required(reader, project_object(project))?;
    }
    let (membership_revision, scope_revision) = match (identity, scope) {
        (Identity::Person { account, .. }, WatchScope::Organisation { organisation_id }) => (
            access_revision(reader, MembershipRevisionKey::new(organisation_id, account))?,
            access_revision(
                reader,
                OrganisationWatchRevisionKey::new(organisation_id, account),
            )?,
        ),
        (Identity::Person { account, .. }, WatchScope::Project { project }) => (
            access_revision(
                reader,
                MembershipRevisionKey::new(project.organisation_id, account),
            )?,
            access_revision(reader, ProjectWatchRevisionKey::new(account, project))?,
        ),
        _ => (Cursor::default(), Cursor::default()),
    };
    let organisation_revision = match target.scopes().0 {
        Some(id) => access_revision(reader, OrganisationRevisionKey::new(id))?,
        None => Cursor::default(),
    };
    Ok(WatchGrant {
        membership_revision,
        scope_revision,
        organisation_revision,
    })
}

pub(super) fn access_revision<K: scope::OwnedKey<Value = Cursor>>(
    reader: &impl Reader,
    key: K,
) -> StorageResult<Cursor> {
    Ok(records::get(reader, key)?.unwrap_or_default())
}

/// Identity's own admission: a setup credential is usable only by the caller
/// it was issued to, before any other owner's guard runs.
pub(super) fn guard(tx: &impl Reader, identity: Identity, command: &CommandV2) -> Decision<()> {
    match command.mutation {
        Mutation::AcceptSetup { verifier } => {
            if !matches!(identity, Identity::Person { .. })
                || !matches!(records::get(tx, SetupKey::new(verifier))?, Some(ref setup)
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
            check(
                reader,
                identity,
                route(OperationId::GetMe).action(),
                Target::Public,
            )?;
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
                records::get(reader, PasswordKey::new(account_id))?,
            ) {
                (Some(Resource::Account(account)), Some(password)) => View::Login {
                    account_id,
                    version: account.version,
                    password,
                },
                (None, None) => return Err(ErrorCode::InvalidCredentials.into()),
                _ => return Err(StoreError::Corrupt.into()),
            }
        }
        QueryKind::Session => {
            check(
                reader,
                identity,
                route(OperationId::GetMe).action(),
                Target::Public,
            )?;
            let Actor::Session(verifier) = actor else {
                return Err(StoreError::Corrupt.into());
            };
            let Some(SessionRow { session, .. }) = records::get(reader, SessionKey::new(verifier))?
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
