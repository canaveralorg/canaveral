//! Setup credentials: the operator's bootstrap setup, invitations and their redemption.

use super::session::person;
use super::tenant::live_organisation;
use super::*;
use crate::apply::mutation::{bumped, expiry, free, name};

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let at = command.at;
    match &command.mutation {
        Mutation::RefreshOperatorSetup { setup } => {
            if !matches!(
                reader.get(&RecordKey::BootstrapSetup)?,
                Some(Record::PendingSetup(_))
            ) {
                return Err(ErrorCode::Forbidden.into());
            }
            expiry(at, setup.expires_at, MAX_SETUP_LIFETIME)?;
            if reader.get(&RecordKey::Setup(setup.verifier))?.is_some() {
                return Err(ErrorCode::AlreadyExists.into());
            }
            let mut plan = Plan::new(Applied::Empty);
            put_bootstrap_setup(&mut plan, setup);
            Ok(plan)
        }
        Mutation::IssueSetup {
            organisation_id,
            member_id,
            setup,
            note,
        } => {
            let object = obj(
                Collection::OrganisationMembers {
                    organisation_id: *organisation_id,
                },
                *member_id,
            );
            issue_setup(reader, identity, object, setup, note.as_deref(), at)
        }
        Mutation::IssueFirstOwnerSetup {
            organisation_id,
            setup,
            note,
        } => {
            let org = live_organisation(reader, *organisation_id)?;
            if org.owner_setup == OwnerSetup::Complete {
                return Err(ErrorCode::FirstOwnerSetupComplete.into());
            }
            // Until the first owner redeems, there is no active owner who
            // could add another seat or remove the initial one.
            let collection = Collection::OrganisationMembers {
                organisation_id: *organisation_id,
            };
            let members = reader.objects(collection, None, 2)?;
            let [(object, Record::Resource(Resource::OrganisationMember(member)))] =
                members.as_slice()
            else {
                return Err(StoreError::Corrupt.into());
            };
            if member.role != OrganisationRole::Owner || member.account_id.is_some() {
                return Err(StoreError::Corrupt.into());
            }
            issue_setup(reader, identity, *object, setup, note.as_deref(), at)
        }
        Mutation::RedeemSetup {
            account_id,
            display_name,
            password,
        } => {
            let Identity::Setup {
                verifier,
                usable: true,
            } = identity
            else {
                return Err(StoreError::Corrupt.into());
            };
            redeem(
                reader,
                at,
                verifier,
                *account_id,
                Some((display_name, password)),
            )
        }
        Mutation::AcceptSetup { verifier } => {
            redeem(reader, at, *verifier, person(identity)?, None)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn issue_setup(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    setup: &SetupGrant,
    note: Option<&str>,
    at: Timestamp,
) -> Decision<Plan> {
    if let Some(note) = note {
        validate_setup_note(note)?;
    }
    let Resource::OrganisationMember(member) = required(reader, object)? else {
        return Err(StoreError::Corrupt.into());
    };
    if member.account_id.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let mut plan = Plan::new(Applied::Empty);
    add_setup(
        reader,
        &mut plan,
        object,
        setup,
        person(identity)?,
        at,
        note.map(str::to_owned),
    )?;
    Ok(plan)
}

pub(super) fn add_setup(
    reader: &impl Reader,
    plan: &mut Plan,
    member: Object,
    setup: &SetupGrant,
    creator: Uuid,
    at: Timestamp,
    note: Option<String>,
) -> Decision<()> {
    expiry(at, setup.expires_at, MAX_SETUP_LIFETIME)?;
    let organisation_id = member
        .collection
        .organisation()
        .ok_or(StoreError::Corrupt)?;
    let audit = obj(Collection::SetupCredentials { organisation_id }, setup.id);
    free(reader, audit)?;
    let key = RecordKey::Setup(setup.verifier);
    if reader.get(&key)?.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    plan.upsert(
        Subject::Object(audit),
        Resource::SetupAudit(SetupAudit {
            id: setup.id,
            organisation_id,
            member_id: member.id,
            created_by: creator,
            redeemed_by: None,
            created_at: at,
            expires_at: setup.expires_at,
            redeemed_at: None,
            note,
            version: 1,
        }),
    );
    plan.put(
        key,
        Record::Setup(SetupRecord {
            expires_at: setup.expires_at,
            member: Some(member),
            audit: Some(audit),
            redeemed: false,
        }),
    );
    plan.put(
        RecordKey::PendingSetup(member),
        Record::PendingSetup(setup.verifier),
    );
    Ok(())
}

pub(in crate::apply) fn put_bootstrap_setup(plan: &mut Plan, setup: &SetupGrant) {
    plan.put(
        RecordKey::Setup(setup.verifier),
        Record::Setup(SetupRecord {
            expires_at: setup.expires_at,
            member: None,
            audit: None,
            redeemed: false,
        }),
    );
    plan.put(
        RecordKey::BootstrapSetup,
        Record::PendingSetup(setup.verifier),
    );
}

fn redeem(
    reader: &impl Reader,
    at: Timestamp,
    verifier: Verifier,
    id: Uuid,
    new_account: Option<(&str, &PasswordHash)>,
) -> Decision<Plan> {
    let subject = Subject::Account(id);
    let key = RecordKey::Setup(verifier);
    let Some(Record::Setup(mut setup)) = reader.get(&key)? else {
        return Err(StoreError::Corrupt.into());
    };
    setup.redeemed = true;
    let mut plan = if let Some((display_name, password)) = new_account {
        name(display_name)?;
        // The daemon derives this ID from the credential before proposal.
        if reader.get(&RecordKey::Subject(subject))?.is_some() {
            return Err(ErrorCode::InvalidCredentials.into());
        }
        let mut plan = Plan::returning(
            subject,
            Resource::Account(Account {
                id,
                display_name: display_name.to_owned(),
                operator: setup.member.is_none(),
                created_at: at,
                version: 1,
            }),
        );
        plan.put(RecordKey::Password(id), Record::Password(password.clone()));
        plan
    } else {
        let Some(account @ Resource::Account(_)) = resource(reader, subject)? else {
            return Err(StoreError::Corrupt.into());
        };
        Plan::new(Applied::Resource(account))
    };
    if let (Some(member), Some(audit)) = (setup.member, setup.audit) {
        let Resource::OrganisationMember(mut membership) = required(reader, member)? else {
            return Err(StoreError::Corrupt.into());
        };
        let mut org = live_organisation(reader, membership.organisation_id)?;
        if org.owner_setup == OwnerSetup::Pending {
            org.owner_setup = OwnerSetup::Complete;
            org.version = org.version.checked_add(1).ok_or(StoreError::Corrupt)?;
            let subject = Subject::Object(obj(Collection::Organisations, org.id));
            plan.put(
                RecordKey::Subject(subject),
                Record::Resource(Resource::Organisation(org.clone())),
            );
            plan.events
                .push((subject, Change::OwnerSetupCompleted { organisation: org }));
        }
        link_membership(reader, &mut plan, member, &mut membership, id)?;
        plan.put(RecordKey::PendingSetup(member), Record::Pruned);
        plan.upsert(
            Subject::Object(member),
            bumped(Resource::OrganisationMember(membership))?,
        );
        let Resource::SetupAudit(mut entry) = required(reader, audit)? else {
            return Err(StoreError::Corrupt.into());
        };
        entry.redeemed_by = Some(id);
        entry.redeemed_at = Some(at);
        plan.upsert(Subject::Object(audit), bumped(Resource::SetupAudit(entry))?);
    } else {
        plan.put(RecordKey::BootstrapSetup, Record::Tombstone);
    }
    plan.put(key, Record::Setup(setup));
    Ok(plan)
}

pub(super) fn link_membership(
    reader: &impl Reader,
    plan: &mut Plan,
    object: Object,
    member: &mut OrganisationMember,
    account: Uuid,
) -> Decision<()> {
    let key = RecordKey::OrganisationGrant(member.organisation_id, account);
    if grant(reader, key.clone())?.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let mut memberships = membership_objects(reader, account)?;
    memberships.push(object);
    memberships.sort_unstable();
    member.account_id = Some(account);
    plan.put(key, Record::Grant(object));
    plan.put(
        RecordKey::AccountMemberships(account),
        Record::Memberships(memberships),
    );
    Ok(())
}
