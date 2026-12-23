//! Identity's typed decisions for other owners: a `Grant` proves that one
//! caller may take one action on one target, and the queries other owners use
//! instead of reading Identity's records themselves.

use super::*;
use std::marker::PhantomData;

/// Who a grant was decided for. It names the caller but carries no verifier,
/// so a grant can be passed to another owner without leaking a credential.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum GrantActor {
    Anonymous,
    Revoked,
    Account { id: Uuid, operator: bool },
    ProjectKey { object: Object, read: bool },
    Node(NodeActor),
    Setup,
    Internal,
}

/// A positive policy decision. The lifetime ties it to the reader it was made
/// on, so a grant cannot outlive the snapshot it was checked against.
#[derive(Clone, Copy)]
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::apply) struct Grant<'r> {
    actor: GrantActor,
    action: Action,
    target: Target,
    _snapshot: PhantomData<&'r ()>,
}

#[cfg(any(test, feature = "testing"))]
impl Grant<'_> {
    /// A grant a scripted Identity decided, for other owners' tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::apply) fn scripted(actor: GrantActor, action: Action, target: Target) -> Self {
        Self {
            actor,
            action,
            target,
            _snapshot: PhantomData,
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl Grant<'_> {
    pub(in crate::apply) fn actor(&self) -> GrantActor {
        self.actor
    }

    pub(in crate::apply) fn action(&self) -> Action {
        self.action
    }

    pub(in crate::apply) fn target(&self) -> Target {
        self.target
    }
}

impl Identity {
    pub(in crate::apply) fn grant_actor(self) -> GrantActor {
        match self {
            Identity::Anonymous | Identity::Join(_) => GrantActor::Anonymous,
            Identity::Revoked => GrantActor::Revoked,
            Identity::Node(node) => GrantActor::Node(node),
            Identity::Internal => GrantActor::Internal,
            Identity::Setup { .. } => GrantActor::Setup,
            Identity::Key { object, read, .. } => GrantActor::ProjectKey { object, read },
            Identity::Person {
                account, operator, ..
            } => GrantActor::Account {
                id: account,
                operator,
            },
        }
    }

    /// The account behind a signed-in person, `None` for any other caller.
    pub(in crate::apply) fn account(self) -> Option<Uuid> {
        match self {
            Identity::Person { account, .. } => Some(account),
            _ => None,
        }
    }

    /// True for a project key that may write but cannot read the project,
    /// so a write answers with a receipt and not the resource.
    pub(in crate::apply) fn write_only(self) -> bool {
        matches!(self, Identity::Key { read: false, .. })
    }

    /// The project rule that decides this caller's command. Only a person's
    /// rights depend on it.
    pub(in crate::apply) fn rules(self) -> ProjectRules {
        match self {
            Identity::Person { rules, .. } => rules,
            _ => ProjectRules::OwnersBuild,
        }
    }

    /// True for a signed-in person who is an operator.
    pub(in crate::apply) fn is_operator(self) -> bool {
        matches!(self, Identity::Person { operator: true, .. })
    }

    /// The principal a public route's receipt is stored under, for callers
    /// whose identity alone names it. A project key's verifier lives on the
    /// actor, and internal commands use their own receipt method, so both
    /// answer `None` here.
    pub(in crate::apply) fn receipt_principal(self) -> Option<ReceiptPrincipal> {
        match self {
            Identity::Person { account, .. } => Some(ReceiptPrincipal::Account(account)),
            Identity::Setup { verifier, .. } => Some(ReceiptPrincipal::Setup(verifier)),
            Identity::Node(node) => Some(ReceiptPrincipal::Node(node)),
            Identity::Join(verifier) => Some(ReceiptPrincipal::Join(verifier)),
            Identity::Anonymous | Identity::Revoked | Identity::Internal | Identity::Key { .. } => {
                None
            }
        }
    }
}

/// Decide whether `identity` may take `action` on `target`, on `reader`.
pub(in crate::apply) fn authorize<'r>(
    reader: &'r impl Reader,
    identity: Identity,
    action: Action,
    target: Target,
) -> Decision<Grant<'r>> {
    let actor = identity.grant_actor();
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
        Identity::Person {
            account, operator, ..
        } => {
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
                        grant(reader, OrganisationGrantKey::new(org_id, account))?
                    {
                        organisation_role = Some(member.role);
                        if let Some(project) = project {
                            if let Some(Resource::ProjectMember(grant)) =
                                grant(reader, ProjectGrantKey::new(project, member.id))?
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
                                | Collection::Databases { .. }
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
    authorise_under(
        identity.rules(),
        principal,
        action,
        if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        },
    )?;
    Ok(Grant {
        actor,
        action,
        target,
        _snapshot: PhantomData,
    })
}

/// The caller's own membership of `project`: only a person can hold one.
/// A non-person is refused with `Forbidden`, a missing membership with
/// `NotFound`.
pub(in crate::apply) fn project_membership(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
) -> Decision<(Object, ProjectMember)> {
    let Identity::Person { account, .. } = identity else {
        return Err(ErrorCode::Forbidden.into());
    };
    let Some(Resource::OrganisationMember(member)) = grant(
        reader,
        OrganisationGrantKey::new(project.organisation_id, account),
    )?
    else {
        return Err(ErrorCode::NotFound.into());
    };
    let Some(GrantRow::Grant(object)) =
        records::get(reader, ProjectGrantKey::new(project, member.id))?
    else {
        return Err(ErrorCode::NotFound.into());
    };
    let Some(Resource::ProjectMember(member)) = object_resource(reader, object)? else {
        return Err(ErrorCode::NotFound.into());
    };
    Ok((object, member))
}

/// Whether the organisation exists and is active.
pub(in crate::apply) fn organisation_active(
    reader: &impl Reader,
    organisation_id: Uuid,
) -> StorageResult<bool> {
    Ok(organisation(reader, organisation_id)?
        .is_some_and(|org| org.state == OrganisationState::Active))
}

/// The role of a project member object. A missing member is `NotFound`; an
/// object that is not a project member is corrupt.
pub(in crate::apply) fn project_member_role(
    reader: &impl Reader,
    member: Object,
) -> Decision<ProjectRole> {
    let Resource::ProjectMember(value) = required(reader, member)? else {
        return Err(StoreError::Corrupt.into());
    };
    Ok(value.role)
}

/// That the project exists; `NotFound` otherwise.
pub(in crate::apply) fn require_project(
    reader: &impl Reader,
    project: ProjectScope,
) -> Decision<()> {
    required(reader, project_object(project))?;
    Ok(())
}
