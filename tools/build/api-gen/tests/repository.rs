//! The repository's generated contract matches its sources, so `cargo test`
//! catches a manual edit of `src/core/api/openapi.yaml` or `src/core/api/openapi.json` and stale
//! output after a source change.

use std::path::{Path, PathBuf};
use std::process::Command;

use canaveral_api_gen::{load, Layout};
use serde_json::Value;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

#[test]
fn generated_contract_is_current() {
    let output = Command::new(env!("CARGO_BIN_EXE_canaveral-api-gen"))
        .arg("check")
        .arg("--repo")
        .arg(repo())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "canaveral-api-gen check failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn parse(text: &str) -> Value {
    serde_yaml_ng::from_str(text).unwrap()
}

/// Merges the fragments into the root with plain JSON values, independently
/// of the generator, and compares the result with both generated files.
#[test]
fn generated_contract_is_the_root_plus_its_fragments() {
    let layout = Layout::default();
    let (root, fragments) = load(&repo(), &layout).unwrap();
    let mut expected = parse(&root.text);
    for fragment in &fragments {
        let fragment = parse(&fragment.text);
        if let Some(paths) = fragment.get("paths").and_then(Value::as_object) {
            let target = &mut expected["paths"];
            if target.is_null() {
                *target = Value::Object(Default::default());
            }
            target.as_object_mut().unwrap().extend(paths.clone());
        }
        let sections = fragment.get("components").and_then(Value::as_object);
        for (section, entries) in sections.into_iter().flatten() {
            let target = &mut expected["components"][section];
            if target.is_null() {
                *target = Value::Object(Default::default());
            }
            target
                .as_object_mut()
                .unwrap()
                .extend(entries.as_object().unwrap().clone());
        }
    }

    let yaml = std::fs::read_to_string(repo().join(&layout.yaml)).unwrap();
    let json = std::fs::read_to_string(repo().join(&layout.json)).unwrap();
    assert_eq!(parse(&yaml), expected);
    assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), expected);
}

/// Each owner defines its operations in its own area,
/// and the root holds no path of its own.
#[test]
fn every_owner_has_a_fragment_in_its_area() {
    let layout = Layout::default();
    let (root, fragments) = load(&repo(), &layout).unwrap();
    let names: Vec<_> = fragments
        .iter()
        .map(|source| source.name.as_str())
        .collect();
    let mut owners: Vec<_> = names
        .iter()
        .map(|name| {
            assert!(name.starts_with("src/core/") && name.contains("/api/"));
            Path::new(name).file_stem().unwrap().to_str().unwrap()
        })
        .collect();
    owners.sort_unstable();
    assert_eq!(
        owners,
        [
            "access",
            "cluster",
            "compute",
            "container",
            "environment",
            "foundation",
            "identity",
            "network",
            "storage"
        ]
    );
    assert!(parse(&root.text).get("paths").is_none());
    for fragment in &fragments {
        let paths = parse(&fragment.text)["paths"]
            .as_object()
            .map_or(0, |paths| paths.len());
        assert!(paths > 0, "{} defines no operation", fragment.name);
    }
}
