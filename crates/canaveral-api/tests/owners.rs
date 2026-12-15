//! Every operation belongs to exactly one owner, the fragment that defines
//! it, and the owner groups together hold every operation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use canaveral_api::OPERATIONS;

fn api() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../api"))
}

/// The owner fragments, `api/<owner>.yaml`, by owner.
fn fragments() -> BTreeMap<String, String> {
    fs::read_dir(api())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "yaml"))
        .filter_map(|path| {
            let owner = path.file_stem()?.to_str()?.to_owned();
            (owner != "openapi").then(|| (owner, fs::read_to_string(&path).unwrap()))
        })
        .collect()
}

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
    let fragments = fragments();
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
            .map(|(name, _)| name.as_str())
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
            assert!(groups.contains_key(owner.as_str()), "{owner}");
        }
    }
}
