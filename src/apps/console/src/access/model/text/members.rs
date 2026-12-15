//! What the Organisation screen says about its members, their setup
//! credentials and the audit of those credentials.

use canaveral_sdk::types::{OrganisationMember, OrganisationRole, SetupAudit};

use crate::model::format;

pub const SECTION: &str = "Members";
pub const LIST: &str = "Members";
pub const LOADING: &str = "Loading members…";
pub const EMPTY: &str = "This organisation has no member to show.";
/// Said instead of the members to someone who is not an owner.
pub const OWNERS_ONLY: &str =
    "Only an owner of this organisation sees its members, invitations and setup audit.";

pub const ADD: &str = "Add a member";
pub const ADD_INTRO: &str =
    "The new member gets a setup credential, which is shown once. Give it to them: with it they set up an account or, signed in, accept the invitation.";
pub const ADD_SUBMIT: &str = "Add member";
pub const ROLE: &str = "Role";
pub const CHANGE_ROLE: &str = "Change role";
pub const CHANGE_ROLE_INTRO: &str =
    "An owner manages the organisation, its members and its projects. A member uses the projects they are given access to.";
pub const SAVE: &str = "Save";
pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove member";
pub const REMOVE_INTRO: &str =
    "The member loses access to this organisation and its projects. Their account stays on the installation. An owner cannot be removed while they are the last one.";
pub const REMOVE_SUBMIT: &str = "Remove member";

pub const NEW_SETUP: &str = "New setup credential";
pub const NEW_SETUP_INTRO: &str =
    "A new setup credential replaces one that was not redeemed yet, which then stops working. It is shown once.";
pub const FIRST_OWNER_SETUP: &str = "First owner setup";
pub const FIRST_OWNER_SETUP_INTRO: &str =
    "This organisation has no owner yet. A setup credential for its first owner replaces any earlier one, which then stops working. It is shown once.";
pub const ISSUE: &str = "Issue credential";
/// The title of the dialog that shows a setup credential once.
pub const SETUP_CREDENTIAL: &str = "Setup credential";

pub const AUDIT_SECTION: &str = "Setup audit";
pub const AUDIT_LIST: &str = "Setup credentials issued";
pub const AUDIT_LOADING: &str = "Loading the setup audit…";
pub const AUDIT_EMPTY: &str = "No setup credential has been issued in this organisation.";
pub const AUDIT_DETAILS: &str = "Details";
pub const AUDIT_RECORD_SECTION: &str = "Setup credential";
pub const AUDIT_RECORD_LOADING: &str = "Loading the setup credential…";
pub const ISSUED_FOR: &str = "For";
pub const ISSUED_BY: &str = "Issued by";
pub const ISSUED: &str = "Issued";
pub const EXPIRES: &str = "Expires";
pub const OUTCOME: &str = "Outcome";
pub const NOTE: &str = "Note";
pub const SETUP_ID: &str = "Setup ID";

/// A member's name, or that their setup is still pending.
pub fn name(member: &OrganisationMember) -> String {
    match &member.display_name {
        Some(name) => name.clone(),
        None => "Member not set up yet".into(),
    }
}

/// Whether the member has yet to redeem a setup credential.
pub fn pending(member: &OrganisationMember) -> bool {
    member.account_id.is_none()
}

pub fn role(role: &OrganisationRole) -> &'static str {
    super::role(role)
}

/// What a row of the list shows below the name.
pub fn row_detail(member: &OrganisationMember) -> String {
    if pending(member) {
        format!("{} · Setup pending", role(&member.role))
    } else {
        role(&member.role).into()
    }
}

/// A row of the list, as it is read out.
pub fn row_name(member: &OrganisationMember) -> String {
    format!(
        "{}, {}",
        name(member),
        row_detail(member).replace(" · ", ", ")
    )
}

pub fn change_role_name(member: &OrganisationMember) -> String {
    format!("Change the role of {}", name(member))
}

pub fn remove_name(member: &OrganisationMember) -> String {
    format!("Remove {}", name(member))
}

pub fn new_setup_name(member: &OrganisationMember) -> String {
    format!("New setup credential for {}", name(member))
}

/// The options of a role in an organisation, in order.
pub const ROLES: [OrganisationRole; 2] = [OrganisationRole::Owner, OrganisationRole::Member];

/// Who a setup credential was for, by name when the member is known.
pub fn audit_for(record: &SetupAudit, members: &[OrganisationMember]) -> String {
    members
        .iter()
        .find(|member| member.id == record.member_id)
        .map(name)
        .unwrap_or_else(|| format!("Member {}", record.member_id))
}

/// Who issued a setup credential, by name when they are a member.
pub fn audit_by(record: &SetupAudit, members: &[OrganisationMember]) -> String {
    account(record.created_by, members)
}

fn account(id: canaveral_sdk::types::Id, members: &[OrganisationMember]) -> String {
    members
        .iter()
        .find(|member| member.account_id == Some(id))
        .and_then(|member| member.display_name.clone())
        .unwrap_or_else(|| format!("Account {id}"))
}

/// Whether, when and by whom a setup credential was redeemed.
pub fn outcome(record: &SetupAudit, members: &[OrganisationMember]) -> String {
    match (record.redeemed_at, record.redeemed_by) {
        (Some(at), Some(by)) => {
            format!(
                "Redeemed by {} on {}",
                account(by, members),
                format::date(at)
            )
        }
        (Some(at), None) => format!("Redeemed on {}", format::date(at)),
        _ => "Not redeemed".into(),
    }
}

/// What a row of the audit shows below its member.
pub fn audit_detail(record: &SetupAudit, members: &[OrganisationMember]) -> String {
    format!(
        "Issued {} by {} · {}",
        format::date(record.created_at),
        audit_by(record, members),
        outcome(record, members)
    )
}

/// A row of the audit, as it is read out.
pub fn audit_row(record: &SetupAudit, members: &[OrganisationMember]) -> String {
    format!(
        "Setup credential for {}, {}",
        audit_for(record, members),
        audit_detail(record, members).replace(" · ", ", ")
    )
}

pub fn audit_details_name(record: &SetupAudit, members: &[OrganisationMember]) -> String {
    format!(
        "Details of the setup credential for {}",
        audit_for(record, members)
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn member(display_name: Option<&str>) -> OrganisationMember {
        serde_json::from_value(json!({
            "id": "6a1b2c3d-0000-4000-8000-000000000009", "createdAt": 1,
            "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000001",
            "accountId": display_name.map(|_| "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5"),
            "displayName": display_name, "role": "member",
        }))
        .unwrap()
    }

    #[test]
    fn a_member_reads_well_set_up_or_not() {
        let ada = member(Some("Ada Example"));
        assert_eq!(row_name(&ada), "Ada Example, Member");
        let pending = member(None);
        assert_eq!(
            row_name(&pending),
            "Member not set up yet, Member, Setup pending"
        );
        let mut unknown = ada.clone();
        unknown.role = OrganisationRole::Unknown("auditor".into());
        assert_eq!(row_detail(&unknown), "Other role");
    }

    #[test]
    fn an_audit_record_names_people_it_knows() {
        let ada = member(Some("Ada Example"));
        let mut record: SetupAudit = serde_json::from_value(json!({
            "id": "5a000000-0000-4000-8000-000000000001", "createdAt": 1_765_756_800,
            "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000001",
            "memberId": ada.id, "createdBy": ada.account_id,
            "redeemedBy": null, "expiresAt": 1_765_843_200, "redeemedAt": null,
        }))
        .unwrap();
        assert_eq!(
            audit_row(&record, std::slice::from_ref(&ada)),
            "Setup credential for Ada Example, Issued 15 December 2025 by Ada Example, Not redeemed"
        );
        record.redeemed_at = Some(1_765_800_000);
        record.redeemed_by = ada.account_id;
        assert_eq!(
            outcome(&record, &[]),
            "Redeemed by Account 0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5 on 15 December 2025"
        );
        assert_eq!(
            super::super::dialogs::expiry(Some(1_765_843_200)),
            ["It expires on 16 December 2025, 00:00 UTC."]
        );
        assert!(super::super::dialogs::expiry(None).is_empty());
    }
}
