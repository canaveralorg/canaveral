//! Every operation belongs to exactly one owner, the fragment that defines
//! it, and the owner groups together hold every operation.

use canaveral_api::OPERATIONS;
use std::collections::{BTreeMap, BTreeSet};

#[path = "support/fragments.rs"]
mod fragments;

/// Whether the YAML `text` has the line `operationId: <id>`, quoted or not.
fn defines(text: &str, id: &str) -> bool {
    text.lines().any(|line| {
        line.trim()
            .strip_prefix("operationId:")
            .map(|value| value.trim().trim_matches(['"', '\'']))
            == Some(id)
    })
}

#[test]
fn each_operation_is_in_the_group_of_the_fragment_that_defines_it() {
    let fragments: BTreeMap<_, _> = fragments::FRAGMENTS.iter().copied().collect();
    let mut groups: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for entry in OPERATIONS {
        let owner = entry.owner();
        assert!(
            fragments.contains_key(owner),
            "{owner} names no api/{owner}.yaml"
        );
        let defined: Vec<&str> = fragments
            .iter()
            .filter(|(_, text)| defines(text, entry.id.as_str()))
            .map(|(&name, _)| name)
            .collect();
        assert_eq!(defined, [owner], "{}", entry.id.as_str());
        assert!(groups.entry(owner).or_default().insert(entry.id.as_str()));
    }
    let members: usize = groups.values().map(BTreeSet::len).sum();
    assert_eq!(members, OPERATIONS.len());
    let all: BTreeSet<&str> = groups.values().flatten().copied().collect();
    let table: BTreeSet<&str> = OPERATIONS.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(all, table);
    // Each fragment that defines an operation has a group.
    for (owner, text) in &fragments {
        if text.contains("operationId:") {
            assert!(groups.contains_key(owner), "{owner}");
        }
    }
}
