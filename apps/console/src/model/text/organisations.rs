//! What the Organisations screens say.

use canaveral_sdk::types::{OrganisationListItem, OrganisationState, OwnerSetup};

pub const LIST: &str = "Organisations";
pub const EMPTY: &str = "There is no organisation to show.";
pub const NEW: &str = "New organisation";
pub const NEW_INTRO: &str =
    "The first owner manages the organisation. Enter the account ID of someone who has an account on this installation.";
pub const FIRST_OWNER: &str = "First owner account ID";
pub const CREATE: &str = "Create";
pub const OPEN: &str = "Open";
pub const DETAILS_SECTION: &str = "Details";
pub const STATE: &str = "State";
pub const OWNER_SETUP: &str = "First owner";
pub const MEMBERS: &str = "Members";
pub const PROJECTS: &str = "Projects";
pub const ORGANISATION_ID: &str = "Organisation ID";
pub const LOADING: &str = "Loading the organisation…";

pub fn state(state: &OrganisationState) -> &str {
    match state {
        OrganisationState::Active => "Active",
        OrganisationState::Disabled => "Disabled",
        // A state that this version does not know, as the API names it.
        other => other.as_str(),
    }
}

pub fn owner_setup(setup: &OwnerSetup) -> &str {
    match setup {
        OwnerSetup::Complete => "Set up",
        OwnerSetup::Pending => "Not set up yet",
        other => other.as_str(),
    }
}

/// A count of members or projects.
pub fn count(count: u64, one: &str, many: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        count => format!("{count} {many}"),
    }
}

/// What a row of the list shows below the name.
pub fn row_detail(item: &OrganisationListItem) -> String {
    format!(
        "{} · {} · {}",
        state(&item.state),
        count(item.member_count, "member", "members"),
        count(item.project_count, "project", "projects")
    )
}

/// A row of the list, as it is read out.
pub fn row_name(item: &OrganisationListItem) -> String {
    format!(
        "{}, {}, {}, {}",
        item.name,
        state(&item.state),
        count(item.member_count, "member", "members"),
        count(item.project_count, "project", "projects")
    )
}

/// The name of the button that opens an organisation.
pub fn open(name: &str) -> String {
    format!("Open organisation {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_well() {
        assert_eq!(count(1, "member", "members"), "1 member");
        assert_eq!(count(0, "member", "members"), "0 members");
        assert_eq!(
            state(&OrganisationState::Unknown("archived".into())),
            "archived"
        );
    }
}
