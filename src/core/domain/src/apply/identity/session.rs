//! Sessions: signing in and out, and the signed-in person's own account.

use super::tenant::any_object;
use super::*;
use crate::apply::mutation::{bumped, expect_version, expiry, name};

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let at = command.at;
    let version = command.if_match;
    match &command.mutation {
        Mutation::EditMe { display_name } => {
            name(display_name)?;
            let account_id = person(identity)?;
            let subject = Subject::Account(account_id);
            let Some(Resource::Account(mut account)) = resource(reader, subject)? else {
                return Err(StoreError::Corrupt.into());
            };
            expect_version(account.version, version)?;
            let renamed = account.display_name != *display_name;
            account.display_name.clone_from(display_name);
            let mut plan = Plan::returning(subject, bumped(Resource::Account(account))?);
            if renamed {
                refresh_member_rows(reader, &mut plan, account_id)?;
            }
            Ok(plan)
        }
        Mutation::SignIn {
            account_id,
            checked_version,
            session_id,
            verifier,
            expires_at,
        } => {
            expiry(at, *expires_at, MAX_SESSION_LIFETIME)?;
            let account = resource(reader, Subject::Account(*account_id))?;
            if !matches!(account, Some(Resource::Account(account)) if account.version == *checked_version)
            {
                return Err(ErrorCode::InvalidCredentials.into());
            }
            let key = SessionKey::new(*verifier);
            let index = SessionIdKey::new(*account_id, *session_id);
            if records::contains(reader, key)? || records::contains(reader, index)? {
                return Err(ErrorCode::AlreadyExists.into());
            }
            let session = Session {
                id: *session_id,
                account_id: *account_id,
                created_at: at,
                expires_at: *expires_at,
            };
            let mut plan = Plan::new(Applied::Session(session.clone()));
            records::stage(
                &mut plan,
                key,
                SessionRow {
                    session,
                    revoked: false,
                },
            );
            records::stage(&mut plan, index, ());
            Ok(plan)
        }
        Mutation::SignOut => {
            let Actor::Session(verifier) = command.actor else {
                return Err(StoreError::Corrupt.into());
            };
            let key = SessionKey::new(verifier);
            let Some(SessionRow { session, .. }) = records::get(reader, key)? else {
                return Err(StoreError::Corrupt.into());
            };
            let mut plan = Plan::new(Applied::Empty);
            records::stage(
                &mut plan,
                key,
                SessionRow {
                    session,
                    revoked: true,
                },
            );
            Ok(plan)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(super) fn person(identity: Identity) -> Decision<Uuid> {
    match identity {
        Identity::Person { account, .. } => Ok(account),
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn refresh_member_rows(reader: &impl Reader, plan: &mut Plan, account: Uuid) -> Decision<()> {
    let upsert = |plan: &mut Plan, object: Object, member: Resource| -> Decision<()> {
        if plan.events.len() >= PHASE_ZERO_CHANGE_RETENTION {
            return Err(ErrorCode::MembershipFanoutExceeded.into());
        }
        plan.upsert(Subject::Object(object), bumped(member)?);
        Ok(())
    };
    for object in membership_objects(reader, account)? {
        let Some(member @ Resource::OrganisationMember(_)) = object_resource(reader, object)?
        else {
            return Err(StoreError::Corrupt.into());
        };
        let organisation_id = object
            .collection
            .organisation()
            .ok_or(StoreError::Corrupt)?;
        upsert(plan, object, member)?;
        any_object(
            reader,
            Collection::Projects { organisation_id },
            |project, _| {
                let scope = ProjectScope {
                    organisation_id,
                    project_id: project.id,
                };
                match records::get(reader, ProjectGrantKey::new(scope, object.id))? {
                    Some(GrantRow::Grant(grant)) => upsert(plan, grant, required(reader, grant)?)?,
                    None | Some(GrantRow::Tombstone) => {}
                }
                Ok(false)
            },
        )?;
    }
    Ok(())
}
