//! The signed-in account, as the API's `getMe` and `listOrganisations`
//! describe it. Fields this version does not show are left out.

use std::collections::HashMap;

use serde::Deserialize;

/// The answer of `getMe`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Me {
    pub account: Account,
    pub memberships: Vec<Membership>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    pub display_name: String,
    /// Unix seconds.
    pub created_at: u64,
    /// Whether the account administers the installation.
    pub operator: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Membership {
    pub id: String,
    pub organisation_id: String,
    pub role: Role,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Member,
    /// A role that this version does not know.
    #[serde(other)]
    Other,
}

/// One organisation of the account, ready to show.
#[derive(Clone, Debug, PartialEq)]
pub struct MembershipRow {
    /// The organisation's name, or its ID when the API did not list it.
    pub organisation: String,
    pub role: Role,
}

/// The memberships in the order they are shown: by organisation name.
pub fn membership_rows(me: &Me, names: &HashMap<String, String>) -> Vec<MembershipRow> {
    let mut rows: Vec<_> = me
        .memberships
        .iter()
        .map(|membership| MembershipRow {
            organisation: names
                .get(&membership.organisation_id)
                .cloned()
                .unwrap_or_else(|| membership.organisation_id.clone()),
            role: membership.role,
        })
        .collect();
    rows.sort_by(|a, b| {
        a.organisation
            .to_lowercase()
            .cmp(&b.organisation.to_lowercase())
    });
    rows
}

/// The organisation names in a page of `listOrganisations`, by ID.
pub fn organisation_names(items: &[serde_json::Value]) -> HashMap<String, String> {
    items
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?;
            let name = item["name"].as_str()?;
            Some((id.to_owned(), name.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    pub fn me() -> serde_json::Value {
        json!({
            "account": {
                "id": "6f1c3c52-2d4e-4f4f-9b7a-1d2b3c4d5e6f", "createdAt": 1_765_756_800,
                "version": 3, "displayName": "Ada Example", "operator": true,
                "addedLater": "ignored",
            },
            "memberships": [
                { "id": "m1", "createdAt": 1, "version": 1, "organisationId": "o2",
                  "accountId": "a", "displayName": "Ada Example", "role": "member" },
                { "id": "m2", "createdAt": 1, "version": 1, "organisationId": "o1",
                  "accountId": "a", "displayName": "Ada Example", "role": "owner" },
                { "id": "m3", "createdAt": 1, "version": 1, "organisationId": "o3",
                  "accountId": "a", "displayName": "Ada Example", "role": "auditor" },
            ],
        })
    }

    #[test]
    fn reads_the_account_and_keeps_unknown_roles() {
        let me: Me = serde_json::from_value(me()).unwrap();
        assert_eq!(me.account.display_name, "Ada Example");
        assert!(me.account.operator);
        let roles: Vec<_> = me.memberships.iter().map(|m| m.role).collect();
        assert_eq!(roles, [Role::Member, Role::Owner, Role::Other]);
    }

    #[test]
    fn memberships_are_named_and_sorted() {
        let me: Me = serde_json::from_value(me()).unwrap();
        let names = organisation_names(&[
            json!({ "id": "o1", "name": "zeta Works" }),
            json!({ "id": "o2", "name": "Alpha Lab" }),
            json!({ "id": "o4", "name": "Not mine" }),
        ]);
        let rows = membership_rows(&me, &names);
        let shown: Vec<_> = rows.iter().map(|row| row.organisation.as_str()).collect();
        // An organisation the list did not include still shows, by its ID.
        assert_eq!(shown, ["Alpha Lab", "o3", "zeta Works"]);
    }
}
