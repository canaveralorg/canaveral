//! What the Installation screen says.

use canaveral_sdk::types::{InstallationDiagnostics, InstallationDiagnosticsRolesItem};

use super::super::format;

pub const SETTINGS_SECTION: &str = "Settings";
pub const DIAGNOSTICS_SECTION: &str = "Diagnostics";
pub const INSTALLATION_ID: &str = "Installation ID";
pub const REVISION: &str = "Revision";
pub const RENAME: &str = "Rename";
pub const RENAME_TITLE: &str = "Rename the installation";
pub const RENAME_INTRO: &str = "Every account of the installation sees this name.";
pub const NEW_NAME: &str = "Installation name";

/// What a person who is not an operator sees instead of the installation.
pub fn operator_only() -> Vec<String> {
    vec![
        "Only an operator of the installation can see its settings and diagnostics.".into(),
        "Ask the operator for what you need.".into(),
    ]
}

/// The diagnostics come from one control node, not from the installation as
/// a whole.
pub const DIAGNOSTICS_INTRO: &str =
    "These come from the control node that answered. Another control node may report different values.";

fn role(role: &InstallationDiagnosticsRolesItem) -> &str {
    match role {
        InstallationDiagnosticsRolesItem::Control => "Control",
        InstallationDiagnosticsRolesItem::Host => "Host",
        // A role that this version does not know, as the API names it.
        other => other.as_str(),
    }
}

/// Every field of the diagnostics, with a plain label, in the order shown.
pub fn diagnostics(diagnostics: &InstallationDiagnostics) -> Vec<(&'static str, String)> {
    let roles: Vec<_> = diagnostics.roles.iter().map(role).collect();
    let store = &diagnostics.store;
    let mut fields = vec![
        ("Node ID", diagnostics.node_id.to_string()),
        (
            "Roles",
            if roles.is_empty() {
                "None".into()
            } else {
                roles.join(", ")
            },
        ),
        ("Daemon version", diagnostics.daemon_version.clone()),
        ("Running for", format::duration(diagnostics.uptime_seconds)),
        ("Store schema", store.schema_version.to_string()),
        ("Store size", format::bytes(store.size_bytes)),
        (
            "Last applied entry",
            store
                .last_applied
                .map_or_else(|| "None yet".into(), |entry| entry.to_string()),
        ),
    ];
    match &diagnostics.loss_retention {
        None => fields.push(("Loss retention", "Not held".into())),
        Some(retention) => {
            let voters: Vec<_> = retention
                .voters_without_proof
                .iter()
                .map(ToString::to_string)
                .collect();
            fields.extend([
                ("Loss retention", "Held".into()),
                (
                    "Retained",
                    format!(
                        "{} of {}, in {} entries",
                        format::bytes(retention.bytes),
                        format::bytes(retention.max_bytes),
                        retention.entries
                    ),
                ),
                ("Warns at", format::bytes(retention.warning_bytes)),
                (
                    "Warning",
                    if retention.warning { "Yes" } else { "No" }.into(),
                ),
                (
                    "Oldest retained slot",
                    retention.oldest_retained_slot.to_string(),
                ),
                ("Resolving slot", retention.resolving_slot.to_string()),
                (
                    "Voters without proof",
                    if voters.is_empty() {
                        "None".into()
                    } else {
                        voters.join(", ")
                    },
                ),
            ]);
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_diagnostic_has_a_label() {
        let mut value = json!({
            "daemonVersion": "0.10.0", "nodeId": "4d000000-0000-4000-8000-000000000001",
            "roles": ["control", "host", "witness"], "uptimeSeconds": 93_784,
            "store": { "lastApplied": null, "schemaVersion": 3, "sizeBytes": 2_097_152 },
        });
        let without: InstallationDiagnostics = serde_json::from_value(value.clone()).unwrap();
        let fields = diagnostics(&without);
        assert!(fields.contains(&("Roles", "Control, Host, witness".into())));
        assert!(fields.contains(&("Running for", "1 day 2 hours".into())));
        assert!(fields.contains(&("Store size", "2.0 MiB".into())));
        assert!(fields.contains(&("Last applied entry", "None yet".into())));
        assert!(fields.contains(&("Loss retention", "Not held".into())));

        value["lossRetention"] = json!({
            "bytes": 512, "condition": "loss_retention_held", "entries": 4,
            "maxBytes": 1_048_576, "oldestRetainedSlot": 7, "resolvingSlot": 9,
            "votersWithoutProof": [], "warning": false, "warningBytes": 786_432,
        });
        let with: InstallationDiagnostics = serde_json::from_value(value).unwrap();
        let fields = diagnostics(&with);
        assert!(fields.contains(&("Retained", "512 bytes of 1.0 MiB, in 4 entries".into())));
        assert!(fields.contains(&("Voters without proof", "None".into())));
        let mut labels: Vec<_> = fields.iter().map(|(label, _)| *label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), fields.len(), "every label once");
    }
}
