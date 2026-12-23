use crate::{ErrorCode, KeyAction, OrganisationRole, ProjectRole};
use serde::{Deserialize, Serialize};

/// Effective grants for the exact resource scope being evaluated. Resolve these
/// from the same snapshot used for the operation, never from client claims.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Principal {
    Anonymous,
    LeaseKey,
    RevokedSession,
    Node,
    Internal,
    Setup {
        usable: bool,
    },
    Session {
        operator: bool,
        organisation: Option<OrganisationRole>,
        project: Option<ProjectRole>,
    },
    ProjectKey {
        in_project: bool,
        project_read: bool,
        ephemeral_use: bool,
        permanent_write: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    SignIn,
    RedeemSetup,
    ReadMe,
    ReadEphemeral,
    ReadPermanent,
    /// Captured container output, which can carry application data.
    ReadServiceOutput,
    ReadVolume,
    WriteVolume,
    ReadDatabase,
    WriteDatabase,
    WritePermanent,
    PublishIngress,
    ConfigureIngress,
    ManagePermanent,
    UseEphemeral,
    InvokeCapability,
    ManageOrganisationEphemeral,
    ManageProjectEphemeral,
    EditMe,
    SignOut,
    ReadInstallation,
    ReadInstallationDiagnostics,
    EditInstallation,
    ReadNode,
    EditNode,
    ManageCluster,
    ListOrganisations,
    ReadOrganisation,
    CreateOrganisation,
    EditOrganisation,
    ReadOrganisationMembers,
    ManageOrganisationMembers,
    ReadSetupAudit,
    IssueSetup,
    IssueFirstOwnerSetup,
    ListProjects,
    ReadProject,
    UseProject,
    ManageProjects,
    ReadProjectMembers,
    ManageProjectMembers,
    ReadGrantCandidates,
    ReadProjectKeys,
    ManageProjectKeys,
    WatchInstallation,
    WatchOrganisation,
    WatchProject,
    Internal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Visibility {
    /// A route without an existing tenant object, or an already-visible object.
    Visible,
    /// The target is inside a tenant scope the actor cannot discover.
    Hidden,
}

pub const OPERATOR_ORGANISATION_FIELDS: &[&str] = &[
    "id",
    "name",
    "state",
    "createdAt",
    "memberCount",
    "projectCount",
    "ownerSetup",
];

/// The decision for a caller who is only known as an operator or not, with
/// no organisation or project role, as a failure reads to a hidden route.
pub fn operator_decision(operator: bool, action: Action) -> Result<(), ErrorCode> {
    authorise(
        Principal::Session {
            operator,
            organisation: None,
            project: None,
        },
        action,
        Visibility::Hidden,
    )
}

/// Who may build in a project. A rule belongs to the command it decided, so a
/// command logged under the earlier rule keeps its result when it is replayed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectRules {
    /// Members build too. Only for log entries from before store schema 58.
    MembersBuild,
    /// Only owners build (CVRL-308).
    OwnersBuild,
}

pub fn authorise(
    principal: Principal,
    action: Action,
    visibility: Visibility,
) -> Result<(), ErrorCode> {
    authorise_under(ProjectRules::OwnersBuild, principal, action, visibility)
}

/// [`authorise`] for a command that was logged under `rules`.
pub fn authorise_under(
    rules: ProjectRules,
    principal: Principal,
    action: Action,
    visibility: Visibility,
) -> Result<(), ErrorCode> {
    use Action::*;
    use Principal::*;

    if action == InvokeCapability || principal == LeaseKey {
        return if principal == LeaseKey && action == InvokeCapability {
            Ok(())
        } else {
            Err(ErrorCode::NotFound)
        };
    }

    if matches!(
        action,
        ManageCluster | ReadNode | EditNode | ConfigureIngress
    ) {
        return match principal {
            Session { operator: true, .. } => Ok(()),
            Anonymous | RevokedSession | Setup { .. } => Err(ErrorCode::Unauthenticated),
            _ => Err(ErrorCode::NotFound),
        };
    }
    if action == ReadGrantCandidates {
        return match principal {
            Session {
                organisation: Some(OrganisationRole::Owner),
                ..
            }
            | Session {
                project: Some(ProjectRole::Owner),
                ..
            } => Ok(()),
            _ => Err(ErrorCode::NotFound),
        };
    }

    if action == ReadInstallationDiagnostics {
        return if matches!(principal, Session { operator: true, .. }) {
            Ok(())
        } else {
            Err(ErrorCode::NotFound)
        };
    }

    let allowed = match (principal, action) {
        (Anonymous, SignIn)
        | (Setup { usable: true } | Session { .. }, RedeemSetup)
        | (Principal::Internal, Action::Internal) => true,
        (_, SignIn | RedeemSetup) => return Err(ErrorCode::InvalidCredentials),
        (Anonymous | RevokedSession | Setup { .. } | Node, _) => {
            return Err(ErrorCode::Unauthenticated)
        }
        (Session { operator: true, .. }, IssueFirstOwnerSetup) => true,
        (_, IssueFirstOwnerSetup) => return Err(ErrorCode::NotFound),
        (Session { .. }, ReadMe | EditMe | SignOut | ListOrganisations) => true,
        (
            Session { operator: true, .. },
            ReadInstallation | EditInstallation | ReadNode | EditNode | ReadOrganisation
            | CreateOrganisation | EditOrganisation | WatchInstallation,
        ) => true,
        (
            Session {
                organisation: Some(_),
                ..
            },
            ReadOrganisation | WatchOrganisation | ListProjects,
        ) => true,
        (
            Session {
                organisation: Some(OrganisationRole::Owner),
                ..
            },
            ManageOrganisationEphemeral
            | ReadOrganisationMembers
            | ManageOrganisationMembers
            | ReadSetupAudit
            | IssueSetup
            | ReadProject
            | ManageProjects,
        ) => true,
        (
            Session {
                project: Some(_), ..
            },
            ReadProject | WatchProject | ReadEphemeral | ReadPermanent | ReadVolume | ReadDatabase,
        ) => true,
        (
            Session {
                project: Some(ProjectRole::Owner | ProjectRole::Member),
                ..
            },
            UseProject | UseEphemeral,
        ) => true,
        (
            Session {
                project: Some(ProjectRole::Member),
                ..
            },
            WritePermanent | WriteVolume | WriteDatabase | PublishIngress,
        ) => rules == ProjectRules::MembersBuild,
        (
            Session {
                project: Some(ProjectRole::Owner),
                ..
            },
            WritePermanent
            | WriteVolume
            | WriteDatabase
            | PublishIngress
            | ReadServiceOutput
            | ReadProjectMembers
            | ManageProjectMembers
            | ReadProjectKeys
            | ManageProjectKeys
            | ManageProjectEphemeral
            | ManagePermanent,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                project_read: true,
                ..
            },
            ReadProject | WatchProject | ReadPermanent | ReadServiceOutput | ReadVolume,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                ephemeral_use: true,
                ..
            },
            ReadEphemeral | UseEphemeral,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                permanent_write: true,
                ..
            },
            WritePermanent | WriteVolume,
        ) => true,
        _ => false,
    };

    if allowed {
        Ok(())
    } else if visibility == Visibility::Hidden {
        Err(ErrorCode::NotFound)
    } else {
        Err(ErrorCode::Forbidden)
    }
}

impl KeyAction {
    pub fn allows(self, action: Action) -> bool {
        matches!(
            (self, action),
            (
                Self::ProjectRead,
                Action::ReadProject
                    | Action::WatchProject
                    | Action::ReadPermanent
                    | Action::ReadServiceOutput
                    | Action::ReadVolume
            ) | (
                Self::EphemeralUse,
                Action::ReadEphemeral | Action::UseEphemeral
            ) | (
                Self::PermanentWrite,
                Action::WritePermanent | Action::WriteVolume
            )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_decision_is_the_hidden_session_decision() {
        for operator in [true, false] {
            for action in [Action::ManageCluster, Action::ReadInstallation] {
                assert_eq!(
                    operator_decision(operator, action),
                    authorise(
                        Principal::Session {
                            operator,
                            organisation: None,
                            project: None,
                        },
                        action,
                        Visibility::Hidden,
                    ),
                    "operator {operator}, {action:?}"
                );
            }
        }
    }

    /// The table of CVRL-308, written out so that a slip made in both the
    /// contract and the policy still fails.
    #[test]
    fn project_owners_build_and_members_use() {
        let session = |project| Principal::Session {
            operator: false,
            organisation: Some(OrganisationRole::Member),
            project,
        };
        let use_actions = [
            Action::ReadProject,
            Action::UseProject,
            Action::WatchProject,
            Action::ReadPermanent,
            Action::ReadEphemeral,
            Action::UseEphemeral,
        ];
        let build_actions = [
            Action::WritePermanent,
            Action::WriteVolume,
            Action::WriteDatabase,
            Action::PublishIngress,
            Action::ManagePermanent,
            Action::ReadServiceOutput,
            Action::ReadProjectMembers,
            Action::ManageProjectMembers,
            Action::ReadProjectKeys,
            Action::ManageProjectKeys,
            Action::ManageProjectEphemeral,
        ];
        let decide = |project, action| authorise(session(project), action, Visibility::Visible);
        for action in use_actions {
            for role in [ProjectRole::Owner, ProjectRole::Member] {
                assert_eq!(decide(Some(role), action), Ok(()), "{role:?} {action:?}");
            }
        }
        for action in build_actions {
            assert_eq!(decide(Some(ProjectRole::Owner), action), Ok(()));
            for role in [Some(ProjectRole::Member), Some(ProjectRole::Viewer), None] {
                assert_eq!(
                    decide(role, action),
                    Err(ErrorCode::Forbidden),
                    "{role:?} {action:?}"
                );
            }
        }
        // The earlier rule differs in exactly the four build actions of a
        // member, and gives nobody else anything.
        for action in use_actions.into_iter().chain(build_actions) {
            for role in [
                Some(ProjectRole::Owner),
                Some(ProjectRole::Member),
                Some(ProjectRole::Viewer),
                None,
            ] {
                let earlier = authorise_under(
                    ProjectRules::MembersBuild,
                    session(role),
                    action,
                    Visibility::Visible,
                );
                let built = role == Some(ProjectRole::Member)
                    && matches!(
                        action,
                        Action::WritePermanent
                            | Action::WriteVolume
                            | Action::WriteDatabase
                            | Action::PublishIngress
                    );
                let expected = if built { Ok(()) } else { decide(role, action) };
                assert_eq!(earlier, expected, "{role:?} {action:?}");
            }
        }
    }

    #[test]
    fn operator_decision_admits_only_operators_to_cluster_actions() {
        assert_eq!(operator_decision(true, Action::ManageCluster), Ok(()));
        assert_eq!(
            operator_decision(false, Action::ManageCluster),
            Err(ErrorCode::NotFound)
        );
        assert_eq!(operator_decision(true, Action::ReadInstallation), Ok(()));
        assert_eq!(
            operator_decision(false, Action::ReadInstallation),
            Err(ErrorCode::NotFound)
        );
    }
}
