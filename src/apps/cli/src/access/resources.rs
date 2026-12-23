use super::{token, Api, Failure};
use crate::local;
use canaveral_sdk::{
    types::KeyAction, Body, CredentialKind, ErrorCode, ListGrantCandidatesOptions, ListOptions,
};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Args, Default)]
pub(super) struct Page {
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=200))]
    limit: Option<u16>,
    #[arg(long)]
    cursor: Option<String>,
}

impl From<Page> for ListOptions {
    fn from(Page { limit, cursor }: Page) -> Self {
        Self { cursor, limit }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum State {
    Active,
    Disabled,
}

#[derive(Subcommand)]
pub(super) enum Org {
    Create {
        name: String,
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        first_owner: Option<Uuid>,
        #[arg(long)]
        self_owner: bool,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    Update {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(value_enum)]
        state: State,
    },
    ReplaceSetup {
        id: Uuid,
        /// Target a pending member as an organisation owner.
        member: Option<Uuid>,
    },
    #[command(flatten)]
    Ephemeral(super::ephemeral::OrgPolicy),
}

impl Org {
    pub async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        match self {
            Self::Create {
                name,
                id,
                first_owner,
                self_owner,
            } => {
                let id = id.unwrap_or_else(Uuid::new_v4);
                let owner = first_owner.unwrap_or_else(Uuid::new_v4);
                if self_owner {
                    let body = json!({"name": name, "firstOwnerId": owner, "setup": null});
                    let organisation = api
                        .send(client.create_organisation(id, Body::raw(body)))
                        .await?;
                    return Ok(json!({"organisation": organisation, "firstOwnerId": owner}));
                }
                let setup = token(CredentialKind::Setup)?;
                let body = json!({
                    "name": name, "firstOwnerId": owner, "setup": {
                        "id": Uuid::new_v4(), "token": setup.expose(),
                    },
                });
                let result = api
                    .send(client.create_organisation(id, Body::raw(body)))
                    .await?;
                Ok(json!({
                    "organisation": result, "firstOwnerId": owner,
                    "setupCredential": setup.expose(),
                }))
            }
            Self::List(page) => api.send(client.list_organisations(page.into())).await,
            Self::Show { id } => api.send(client.get_organisation(id)).await,
            Self::Update { id, version, state } => {
                let state = match state {
                    State::Active => "active",
                    State::Disabled => "disabled",
                };
                let body = json!({"state": state});
                api.send(client.edit_organisation(id, version, Body::raw(body)))
                    .await
            }
            Self::ReplaceSetup { id, member } => {
                let setup_id = Uuid::new_v4();
                let setup = token(CredentialKind::Setup)?;
                let call = if let Some(member) = member {
                    let body = json!({"memberId": member, "token": setup.expose()});
                    client.issue_setup_credential(id, setup_id, Body::raw(body))
                } else {
                    let body = json!({"id": setup_id, "token": setup.expose()});
                    client.issue_first_owner_setup(id, Body::raw(body))
                };
                api.send(call).await?;
                Ok(json!({"id": setup_id, "setupCredential": setup.expose()}))
            }
            Self::Ephemeral(command) => command.run(api).await,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Role {
    Admin,
    #[value(hide = true)]
    Owner,
    Member,
    #[value(hide = true)]
    Viewer,
}
impl Role {
    fn text(self, in_project: bool) -> Result<&'static str, Failure> {
        Ok(match self {
            Self::Admin if !in_project => {
                return Err(local(
                    "admin requires --project. Use owner for an organisation",
                ));
            }
            Self::Owner | Self::Admin => "owner",
            Self::Member => "member",
            Self::Viewer if in_project => "viewer",
            Self::Viewer => return Err(local("viewer is a project role")),
        })
    }
}

#[derive(Subcommand)]
pub(super) enum Member {
    Create {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        organisation_member: Option<Uuid>,
        #[arg(value_enum, hide_possible_values = true)]
        /// Project role: admin or member. Organisation role: owner or member.
        role: Role,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    Update {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(value_enum, hide_possible_values = true)]
        /// Project role: admin or member. Organisation role: owner or member.
        role: Role,
    },
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    Audit(Page),
    /// Read one setup credential audit record.
    AuditShow {
        setup_id: Uuid,
    },
    /// List organisation members who could be granted a role in --project.
    Candidates(Page),
}

impl Member {
    pub async fn run(
        self,
        api: &Api,
        organisation: Uuid,
        project: Option<Uuid>,
    ) -> Result<Value, Failure> {
        let client = &api.client;
        let project_change =
            project.is_some() && matches!(self, Self::Update { .. } | Self::Delete { .. });
        let call = match (self, project) {
            (
                Self::Create {
                    id,
                    organisation_member,
                    role,
                },
                project,
            ) => {
                let role = role.text(project.is_some())?;
                let id = id.unwrap_or_else(Uuid::new_v4);
                let Some(project) = project else {
                    if organisation_member.is_some() {
                        return Err(local("--organisation-member is for project members"));
                    }
                    let setup = token(CredentialKind::Setup)?;
                    let body = json!({"role": role, "setup": {
                        "id": Uuid::new_v4(), "token": setup.expose(),
                    }});
                    let call = client.create_organisation_member(organisation, id, Body::raw(body));
                    let member = api.send(call).await?;
                    return Ok(json!({"member": member, "setupCredential": setup.expose()}));
                };
                let member = organisation_member
                    .ok_or(local("project members require --organisation-member"))?;
                let body = json!({"organisationMemberId": member, "role": role});
                client
                    .create_project_member(organisation, project, id, Body::raw(body))
                    .untyped()
                    .untyped()
                    .untyped()
                    .untyped()
            }
            (Self::List(page), Some(project)) => client
                .list_project_members(organisation, project, page.into())
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            (Self::List(page), None) => client
                .list_organisation_members(organisation, page.into())
                .untyped()
                .untyped()
                .untyped(),
            (Self::Show { id }, Some(project)) => client
                .get_project_member(organisation, project, id)
                .untyped()
                .untyped(),
            (Self::Show { id }, None) => client.get_organisation_member(organisation, id).untyped(),
            (Self::Update { id, version, role }, project) => {
                let body = json!({"role": role.text(project.is_some())?});
                match project {
                    Some(project) => client
                        .edit_project_member(organisation, project, id, version, Body::raw(body))
                        .untyped(),
                    None => client
                        .edit_organisation_member(organisation, id, version, Body::raw(body))
                        .untyped(),
                }
            }
            (Self::Delete { id, version }, Some(project)) => client
                .delete_project_member(organisation, project, id, version)
                .untyped(),
            (Self::Delete { id, version }, None) => client
                .delete_organisation_member(organisation, id, version)
                .untyped(),
            (Self::Audit(page), _) => client.list_setup_audit(organisation, page.into()).untyped(),
            (Self::AuditShow { setup_id }, _) => {
                client.get_setup_audit(organisation, setup_id).untyped()
            }
            (Self::Candidates(page), Some(project)) => {
                let options = ListGrantCandidatesOptions {
                    organisation_id: organisation,
                    cursor: page.cursor,
                    limit: page.limit,
                };
                client.list_grant_candidates(project, options).untyped()
            }
            (Self::Candidates(_), None) => return Err(local("candidates require --project")),
        };
        match api.send(call).await {
            Err(Failure::Api(refusal))
                if project_change && refusal.code == ErrorCode::LastOwner =>
            {
                Err(Failure::LastProjectAdmin(refusal))
            }
            result => result,
        }
    }
}

#[derive(Subcommand)]
pub(super) enum Project {
    Create {
        name: String,
        #[arg(long)]
        id: Option<Uuid>,
        /// ID for your initial project admin grant. Defaults to a new ID.
        #[arg(long, alias = "first-owner")]
        first_admin: Option<Uuid>,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    Update {
        id: Uuid,
        #[arg(long)]
        version: u64,
        name: String,
    },
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

impl Project {
    pub async fn run(self, api: &Api, org: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Create {
                name,
                id,
                first_admin,
            } => {
                let id = id.unwrap_or_else(Uuid::new_v4);
                let admin = first_admin.unwrap_or_else(Uuid::new_v4);
                let body = json!({"name": name, "firstOwnerId": admin});
                client
                    .create_project(org, id, Body::raw(body))
                    .untyped()
                    .untyped()
                    .untyped()
                    .untyped()
            }
            Self::List(page) => client
                .list_projects(org, page.into())
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            Self::Show { id } => client.get_project(org, id).untyped(),
            Self::Update { id, version, name } => client
                .edit_project(org, id, version, Body::raw(json!({"name": name})))
                .untyped()
                .untyped(),
            Self::Delete { id, version } => client.delete_project(org, id, version).untyped(),
        };
        api.send(call).await
    }
}

#[derive(Subcommand)]
pub(super) enum Key {
    Create {
        name: String,
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        project_read: bool,
        #[arg(long)]
        permanent_write: bool,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

impl Key {
    pub async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Create {
                name,
                id,
                project_read,
                permanent_write,
            } => {
                let id = id.unwrap_or_else(Uuid::new_v4);
                let token = token(CredentialKind::ProjectKey)?;
                let actions = [
                    project_read.then_some(KeyAction::ProjectRead),
                    permanent_write.then_some(KeyAction::PermanentWrite),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
                let body = json!({"name": name, "actions": actions, "token": token.expose()});
                let call = client.create_project_key(org, project, id, Body::raw(body));
                let key = api.send(call).await?;
                return Ok(json!({"key": key, "token": token.expose()}));
            }
            Self::List(page) => client
                .list_project_keys(org, project, page.into())
                .untyped()
                .untyped(),
            Self::Show { id } => client.get_project_key(org, project, id).untyped(),
            Self::Delete { id, version } => client
                .delete_project_key(org, project, id, version)
                .untyped(),
        };
        api.send(call).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Args, Operation};
    use clap::Parser;

    const ID: &str = "00000000-0000-0000-0000-000000000001";

    #[test]
    fn project_creation_names_the_first_admin() {
        let command = ["canaveral", "project", "--organisation", ID, "create"];
        for flag in ["--first-admin", "--first-owner"] {
            let args = Args::try_parse_from(command.into_iter().chain(["Example", flag, ID]))
                .unwrap_or_else(|error| panic!("{error}"));
            let Operation::Project {
                command: Project::Create { first_admin, .. },
                ..
            } = args.command
            else {
                panic!("expected project creation");
            };
            assert_eq!(first_admin.unwrap().to_string(), ID);
        }

        let Err(help) = Args::try_parse_from(command.into_iter().chain(["--help"])) else {
            panic!("expected help");
        };
        let help = help.to_string();
        assert!(help.contains("--first-admin"));
        assert!(!help.contains("--first-owner"));
    }

    #[test]
    fn member_role_options_keep_scope_and_compatible_spellings() {
        for (spelling, project, organisation) in [
            ("admin", "owner", None),
            ("owner", "owner", Some("owner")),
            ("member", "member", Some("member")),
            ("viewer", "viewer", None),
        ] {
            let role = Role::from_str(spelling, false).unwrap();
            assert_eq!(role.text(true).unwrap(), project);
            assert_eq!(role.text(false).ok(), organisation);
        }

        for verb in ["create", "update"] {
            let Err(help) =
                Args::try_parse_from(["canaveral", "member", "--organisation", ID, verb, "--help"])
            else {
                panic!("expected help");
            };
            let help = help.to_string();
            let text = help.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(text.contains("Project role: admin or member."), "{help}");
            assert!(
                text.contains("Organisation role: owner or member"),
                "{help}"
            );
            assert!(!text.contains("viewer"), "{help}");
        }
    }
}
