//! Network's ports onto Identity. This is the only Network file that reads
//! Identity's records or calls Identity's queries; the rest of Network takes
//! the decisions made here as inputs.

use super::*;
use crate::apply::identity;

/// A person allowed by policy to publish in `project`, with their project
/// membership. Whether they may publish a given route also depends on
/// Network's own ingress permission record; see [`may_publish`].
pub(in crate::apply::network) struct Publisher {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::apply::network) project: ProjectScope,
    pub(in crate::apply::network) member: Object,
    pub(in crate::apply::network) role: ProjectRole,
}

/// Identity's decision for a publish or withdraw: the policy check first,
/// then `Forbidden` for a caller that is not a person and `NotFound` for a
/// person without a membership of the project.
pub(in crate::apply::network) fn publisher(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
) -> Decision<Publisher> {
    check(
        reader,
        identity,
        Action::PublishIngress,
        Target::Project(project),
    )?;
    let (member, value) = identity::project_membership(reader, identity, project)?;
    Ok(Publisher {
        project,
        member,
        role: value.role,
    })
}

/// The publication rule (D46): a member needs the ingress permission to
/// publish or withdraw, except that a project owner may always withdraw.
pub(in crate::apply::network) fn may_publish(
    publisher: &Publisher,
    permitted: bool,
    withdrawing: bool,
) -> Decision<()> {
    if (withdrawing && publisher.role == ProjectRole::Owner) || permitted {
        Ok(())
    } else {
        Err(ErrorCode::Forbidden.into())
    }
}

/// Whether the organisation exists and is active.
pub(in crate::apply::network) fn organisation_active(
    reader: &impl Reader,
    organisation_id: Uuid,
) -> StorageResult<bool> {
    identity::organisation_active(reader, organisation_id)
}

/// The role of a project member: `NotFound` when the member is missing.
pub(in crate::apply::network) fn member_role(
    reader: &impl Reader,
    member: Object,
) -> Decision<ProjectRole> {
    identity::project_member_role(reader, member)
}

/// That the project exists: `NotFound` otherwise.
pub(in crate::apply::network) fn require_project(
    reader: &impl Reader,
    project: ProjectScope,
) -> Decision<()> {
    identity::require_project(reader, project)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: ProjectScope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };

    fn publisher_with(role: ProjectRole) -> Publisher {
        Publisher {
            project: PROJECT,
            member: obj(
                Collection::ProjectMembers { project: PROJECT },
                Uuid::from_u128(3),
            ),
            role,
        }
    }

    fn outcome(result: Decision<()>) -> Result<(), ErrorCode> {
        result.map_err(|failure| match failure {
            Failure::Rejected(code) => code,
            Failure::Store(error) => panic!("store error {error:?}"),
        })
    }

    #[test]
    fn may_publish_follows_the_permission_and_lets_owners_withdraw() {
        use ProjectRole::*;
        let cases = [
            (
                "owner withdraws without permission",
                Owner,
                false,
                true,
                Ok(()),
            ),
            (
                "owner publishes without permission",
                Owner,
                false,
                false,
                Err(ErrorCode::Forbidden),
            ),
            (
                "member with permission publishes",
                Member,
                true,
                false,
                Ok(()),
            ),
            (
                "member with permission withdraws",
                Member,
                true,
                true,
                Ok(()),
            ),
            (
                "member without permission publishes",
                Member,
                false,
                false,
                Err(ErrorCode::Forbidden),
            ),
            (
                "member without permission withdraws",
                Member,
                false,
                true,
                Err(ErrorCode::Forbidden),
            ),
            (
                "viewer publishes",
                Viewer,
                false,
                false,
                Err(ErrorCode::Forbidden),
            ),
            (
                "viewer withdraws",
                Viewer,
                false,
                true,
                Err(ErrorCode::Forbidden),
            ),
        ];
        for (case, role, permitted, withdrawing, expected) in cases {
            let publisher = publisher_with(role);
            assert_eq!(publisher.project, PROJECT);
            assert_eq!(
                outcome(may_publish(&publisher, permitted, withdrawing)),
                expected,
                "{case}"
            );
        }
    }
}
