//! The signed-in account, as the API's `getMe` and `listOrganisations`
//! describe it. The values are the SDK's generated types: the Console has no
//! wire types of its own.

use std::collections::HashMap;

use canaveral_sdk::types::{Id, Me, OrganisationListItem, OrganisationRole};

/// One organisation of the account, ready to show.
#[derive(Clone, Debug, PartialEq)]
pub struct MembershipRow {
    /// The organisation's name, or its ID when the API did not list it.
    pub organisation: String,
    pub role: OrganisationRole,
}

/// The memberships in the order they are shown: by organisation name.
pub fn membership_rows(me: &Me, names: &HashMap<Id, String>) -> Vec<MembershipRow> {
    let mut rows: Vec<_> = me
        .memberships
        .iter()
        .map(|membership| MembershipRow {
            organisation: names
                .get(&membership.organisation_id)
                .cloned()
                .unwrap_or_else(|| membership.organisation_id.to_string()),
            role: membership.role.clone(),
        })
        .collect();
    rows.sort_by(|a, b| {
        a.organisation
            .to_lowercase()
            .cmp(&b.organisation.to_lowercase())
    });
    rows
}

/// The organisation names in the pages of `listOrganisations`, by ID.
pub fn organisation_names(items: &[OrganisationListItem]) -> HashMap<Id, String> {
    items
        .iter()
        .map(|item| (item.id, item.name.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const O1: &str = "7e000000-0000-4000-8000-000000000001";
    const O2: &str = "7e000000-0000-4000-8000-000000000002";
    const O3: &str = "7e000000-0000-4000-8000-000000000003";
    const O4: &str = "7e000000-0000-4000-8000-000000000004";

    fn membership(id: u8, organisation: &str, role: &str) -> serde_json::Value {
        json!({
            "id": format!("6a1b2c3d-0000-4000-8000-0000000000{id:02}"), "createdAt": 1,
            "version": 1, "organisationId": organisation,
            "accountId": "6f1c3c52-2d4e-4f4f-9b7a-1d2b3c4d5e6f",
            "displayName": "Ada Example", "role": role,
        })
    }

    fn me() -> Me {
        serde_json::from_value(json!({
            "account": {
                "id": "6f1c3c52-2d4e-4f4f-9b7a-1d2b3c4d5e6f", "createdAt": 1_765_756_800,
                "version": 3, "displayName": "Ada Example", "operator": true,
            },
            "memberships": [
                membership(1, O2, "member"),
                membership(2, O1, "owner"),
                membership(3, O3, "auditor"),
            ],
        }))
        .unwrap()
    }

    fn item(id: &str, name: &str) -> OrganisationListItem {
        serde_json::from_value(json!({
            "id": id, "name": name, "createdAt": 1, "version": 1, "state": "active",
            "ownerSetup": "complete", "memberCount": 1, "projectCount": 0,
        }))
        .unwrap()
    }

    #[test]
    fn reads_the_account_and_keeps_unknown_roles() {
        let me = me();
        assert_eq!(me.account.display_name, "Ada Example");
        assert!(me.account.operator);
        let roles: Vec<_> = me.memberships.iter().map(|m| m.role.clone()).collect();
        assert_eq!(
            roles,
            [
                OrganisationRole::Member,
                OrganisationRole::Owner,
                OrganisationRole::Unknown("auditor".into())
            ]
        );
    }

    #[test]
    fn memberships_are_named_and_sorted() {
        let names = organisation_names(&[
            item(O1, "zeta Works"),
            item(O2, "Alpha Lab"),
            item(O4, "Not mine"),
        ]);
        let rows = membership_rows(&me(), &names);
        let shown: Vec<_> = rows.iter().map(|row| row.organisation.as_str()).collect();
        // An organisation the list did not include still shows, by its ID.
        assert_eq!(shown, [O3, "Alpha Lab", "zeta Works"]);
    }
}
