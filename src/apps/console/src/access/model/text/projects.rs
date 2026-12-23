//! What the Projects screens say: the projects of an organisation, who has
//! access to one, and its keys.

use canaveral_sdk::types::{
    GrantCandidate, KeyAction, Project, ProjectKey, ProjectMember, ProjectRole,
};

use crate::model::format;

pub const ORGANISATION: &str = "Organisation";
pub const NO_ORGANISATION: &str =
    "You are not a member of any organisation, so there is no project to show.";
pub const LIST: &str = "Projects";
pub const LOADING: &str = "Loading projects…";
pub const EMPTY: &str = "This organisation has no project that you can see.";
pub const NEW: &str = "New project";
pub const NEW_INTRO: &str = "You become the first admin of the new project.";
pub const CREATE: &str = "Create";
pub const OPEN: &str = "Open";
pub const RENAME: &str = "Rename";
pub const RENAME_INTRO: &str = "Programs and people find the project by its ID, which stays.";
pub const SAVE: &str = "Save";
pub const DELETE: &str = "Delete";
pub const DELETE_TITLE: &str = "Delete project";
pub const DELETE_INTRO: &str =
    "Deleting a project cannot be undone. The installation refuses while the project still holds anything.";
pub const DELETE_SUBMIT: &str = "Delete project";

pub const DETAILS_SECTION: &str = "Details";
pub const PROJECT_LOADING: &str = "Loading the project…";
pub const PROJECT_ID: &str = "Project ID";
pub const ORGANISATION_ID: &str = "Organisation ID";

pub const GRANTS_SECTION: &str = "Access";
pub const GRANTS_LIST: &str = "People with access";
pub const GRANTS_LOADING: &str = "Loading who has access…";
pub const GRANTS_EMPTY: &str = "Nobody has access to this project.";
pub const GRANT: &str = "Grant access";
pub const MEMBER: &str = "Member";
pub const CANDIDATES_LOADING: &str = "Loading the members who can get access…";
pub const CANDIDATES_EMPTY: &str = "Every member of the organisation has access already.";
pub const ROLE: &str = "Role";
pub const CHANGE_ROLE: &str = "Change role";
pub const ROLE_INTRO: &str = "Members can use project apps and borrow environments within the project's limits. Admins can also build, read logs, and manage project access and keys.";
pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove access";
pub const REMOVE_INTRO: &str =
    "They can no longer use this project. They stay a member of the organisation.";
pub const REMOVE_SUBMIT: &str = "Remove access";

pub const KEYS_SECTION: &str = "Keys";
pub const KEYS_LIST: &str = "Project keys";
pub const KEYS_LOADING: &str = "Loading keys…";
pub const KEYS_EMPTY: &str = "This project has no key.";
pub const NEW_KEY: &str = "New key";
pub const NEW_KEY_INTRO: &str =
    "A program uses a project key to reach this project. The key is shown once, after the installation has registered it.";
pub const KEY_NAME: &str = "Key name";
pub const KEY_ACTIONS: &str = "What the key may do";
pub const KEY_CREATE: &str = "Create key";
/// The title of the dialog that shows a new key once.
pub const KEY_SHOWN: &str = "Project key";
pub const KEY_DETAILS: &str = "Details";
pub const KEY_SECTION: &str = "Key";
pub const KEY_LOADING: &str = "Loading the key…";
pub const KEY_ID: &str = "Key ID";
pub const REVOKE: &str = "Revoke";
pub const REVOKE_TITLE: &str = "Revoke key";
pub const REVOKE_INTRO: &str = "Programs that use this key stop working. This cannot be undone.";
pub const REVOKE_SUBMIT: &str = "Revoke key";

/// Roles that can be assigned from the Console, in picker order.
pub const ASSIGNABLE_ROLES: [ProjectRole; 2] = [ProjectRole::Owner, ProjectRole::Member];

/// What a key may be allowed to do, in order.
pub const ACTIONS: [KeyAction; 3] = [
    KeyAction::ProjectRead,
    KeyAction::EphemeralUse,
    KeyAction::PermanentWrite,
];

pub fn role(role: &ProjectRole) -> &'static str {
    match role {
        ProjectRole::Owner => "Admin",
        ProjectRole::Member => "Member",
        ProjectRole::Viewer => "Viewer",
        // A role that this version does not know.
        ProjectRole::Unknown(_) => "Unknown role",
    }
}

pub fn action(action: &KeyAction) -> &'static str {
    match action {
        KeyAction::ProjectRead => "Read the project",
        KeyAction::EphemeralUse => "Request ephemeral machines",
        KeyAction::PermanentWrite => "Change permanent workloads",
        KeyAction::Unknown(_) => "Something this version does not know",
    }
}

/// What a key may do, in a line.
pub fn actions(actions: &[KeyAction]) -> String {
    if actions.is_empty() {
        return "Nothing yet".into();
    }
    actions.iter().map(action).collect::<Vec<_>>().join(", ")
}

pub fn row_detail(project: &Project) -> String {
    format!("Created {}", format::date(project.created_at))
}

pub fn row_name(project: &Project) -> String {
    format!("{}, {}", project.name, row_detail(project))
}

pub fn open(project: &Project) -> String {
    format!("Open project {}", project.name)
}

pub fn grant_row(member: &ProjectMember) -> String {
    format!("{}, {}", member.display_name, role(&member.role))
}

pub fn change_role_name(member: &ProjectMember) -> String {
    format!("Change the role of {} in this project", member.display_name)
}

pub fn remove_name(member: &ProjectMember) -> String {
    format!("Remove the access of {}", member.display_name)
}

pub fn candidate(candidate: &GrantCandidate) -> String {
    candidate.display_name.clone()
}

pub fn key_detail(key: &ProjectKey) -> String {
    format!(
        "Created {} · {}",
        format::date(key.created_at),
        actions(&key.actions)
    )
}

pub fn key_row(key: &ProjectKey) -> String {
    format!("{}, {}", key.name, key_detail(key).replace(" · ", ", "))
}

pub fn key_details_name(key: &ProjectKey) -> String {
    format!("Details of key {}", key.name)
}

pub fn revoke_name(key: &ProjectKey) -> String {
    format!("Revoke key {}", key.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_actions_read_well() {
        assert_eq!(role(&ProjectRole::Owner), "Admin");
        assert_eq!(role(&ProjectRole::Member), "Member");
        assert_eq!(role(&ProjectRole::Viewer), "Viewer");
        assert_eq!(
            role(&ProjectRole::Unknown("auditor".into())),
            "Unknown role"
        );
        assert_eq!(actions(&[]), "Nothing yet");
        assert_eq!(
            actions(&[KeyAction::ProjectRead, KeyAction::PermanentWrite]),
            "Read the project, Change permanent workloads"
        );
        assert_eq!(
            action(&KeyAction::Unknown("future:thing".into())),
            "Something this version does not know"
        );
    }
}
