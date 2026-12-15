//! Fixture tests for the assembler: deterministic output, equal YAML and JSON,
//! and one refusal per rule. Each negative case under `tests/fixtures` reuses
//! the valid root, unless it has a `root.yaml` of its own, and adds the
//! fragments that break one rule.

use std::fs;
use std::path::{Path, PathBuf};

use canaveral_api_gen::{
    assemble, check, discover, load, path_template, write, Error, ErrorKind, Layout, Source, HEADER,
};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The valid root has one reader component; a case's own root has none.
fn layout(case: &str) -> Layout {
    let own_root = format!("{case}/root.yaml");
    let (root, readers) = if case != "valid" && fixtures().join(&own_root).is_file() {
        (own_root, Vec::new())
    } else {
        ("valid/root.yaml".to_owned(), readers())
    };
    Layout {
        root,
        fragments: format!("{case}/fragments/*/api.yaml"),
        yaml: format!("{case}/openapi.yaml"),
        json: format!("{case}/openapi.json"),
        readers,
        rust: None,
    }
}

/// The valid root's component that only readers name.
fn readers() -> Vec<String> {
    vec!["schemas/InternalOnly".to_owned()]
}

fn sources(case: &str) -> (Source, Vec<Source>) {
    load(&fixtures(), &layout(case)).unwrap()
}

fn rendered(root: &Source, fragments: &[Source]) -> (String, String) {
    let contract = assemble(root, fragments, &readers()).unwrap();
    (contract.to_yaml(), contract.to_json())
}

fn refusals(case: &str) -> Vec<Error> {
    let (root, fragments) = sources(case);
    assemble(&root, &fragments, &layout(case).readers).unwrap_err()
}

fn kinds(errors: &[Error]) -> Vec<ErrorKind> {
    errors.iter().map(|error| error.kind).collect()
}

/// Every order of `items`: each item first, followed by every order of the
/// rest.
fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    (0..items.len())
        .flat_map(|first| {
            let mut rest = items.to_vec();
            let head = rest.remove(first);
            permutations(&rest).into_iter().map(move |mut tail| {
                tail.insert(0, head.clone());
                tail
            })
        })
        .collect()
}

#[test]
fn discovery_finds_fragments_in_path_order() {
    let found = discover(&fixtures(), "valid/fragments/*/api.yaml").unwrap();
    assert_eq!(
        found,
        [
            "valid/fragments/alpha/api.yaml",
            "valid/fragments/beta/api.yaml",
            "valid/fragments/gamma/api.yaml",
        ]
    );
    assert!(discover(&fixtures(), "missing/*/api.yaml")
        .unwrap()
        .is_empty());
    assert_eq!(
        discover(&fixtures(), "valid/root.yaml").unwrap(),
        ["valid/root.yaml"]
    );
}

#[test]
fn two_runs_give_identical_bytes() {
    let (root, fragments) = sources("valid");
    assert_eq!(rendered(&root, &fragments), rendered(&root, &fragments));
    let (again_root, again_fragments) = sources("valid");
    assert_eq!(
        rendered(&root, &fragments),
        rendered(&again_root, &again_fragments)
    );
}

#[test]
fn fragment_order_does_not_change_the_output() {
    let (root, fragments) = sources("valid");
    let expected = rendered(&root, &fragments);

    let mut reversed = fragments.clone();
    reversed.reverse();
    assert_eq!(rendered(&root, &reversed), expected);

    let orders = permutations(&fragments);
    let distinct: std::collections::BTreeSet<Vec<&str>> = orders
        .iter()
        .map(|order| order.iter().map(|source| source.name.as_str()).collect())
        .collect();
    assert_eq!(distinct.len(), 6);
    for order in orders {
        assert_eq!(rendered(&root, &order), expected);
    }
}

#[test]
fn yaml_and_json_parse_to_the_same_document() {
    let (root, fragments) = sources("valid");
    let (yaml, json) = rendered(&root, &fragments);
    assert!(yaml.starts_with(HEADER));
    let from_yaml: serde_json::Value = serde_yaml_ng::from_str(&yaml).unwrap();
    let from_json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(from_yaml, from_json);
    assert_eq!(
        from_json["components"]["schemas"]["Health"]["properties"]["uptime"]["minimum"],
        0.5
    );
    assert_eq!(
        from_json["info"]["description"],
        "A root with shared primitives and one route.\nThe fragments add the rest.\n"
    );
}

#[test]
fn json_is_sorted_with_a_two_space_indent() {
    let (root, fragments) = sources("valid");
    let (_, json) = rendered(&root, &fragments);
    assert!(json.starts_with("{\n  \"components\": {\n    \"parameters\": {\n"));
    assert!(json.ends_with("}\n"));
    let top: Vec<&str> = json
        .lines()
        .filter_map(|line| line.strip_prefix("  \"")?.split('"').next())
        .collect();
    assert_eq!(
        top,
        [
            "components",
            "info",
            "openapi",
            "paths",
            "security",
            "servers"
        ]
    );
}

#[test]
fn merged_document_holds_every_source() {
    let (root, fragments) = sources("valid");
    let (_, json) = rendered(&root, &fragments);
    let document: serde_json::Value = serde_json::from_str(&json).unwrap();
    let paths: Vec<&String> = document["paths"].as_object().unwrap().keys().collect();
    assert_eq!(paths, ["/gadgets", "/health", "/widgets/{widgetId}"]);
    for (section, name) in [
        ("schemas", "Gadget"),
        ("schemas", "InternalOnly"),
        ("schemas", "Part"),
        ("schemas", "Widget"),
        ("parameters", "Verbose"),
        ("responses", "Accepted"),
        ("securitySchemes", "widgetKey"),
    ] {
        assert!(
            document["components"][section][name].is_object(),
            "{section}/{name}"
        );
    }
}

#[test]
fn root_alone_keeps_its_document() {
    let (root, _) = sources("valid");
    let (yaml, _) = rendered(&root, &[]);
    let generated: serde_json::Value = serde_yaml_ng::from_str(&yaml).unwrap();
    let source: serde_json::Value = serde_yaml_ng::from_str(&root.text).unwrap();
    assert_eq!(generated, source);
}

#[test]
fn a_fragment_may_hold_only_paths_and_components() {
    let errors = refusals("fragment-key");
    assert_eq!(kinds(&errors), [ErrorKind::FragmentKey]);
    assert_eq!(errors[0].source, "fragment-key/fragments/one/api.yaml");
    assert_eq!(errors[0].pointer, "/info");
}

#[test]
fn duplicate_paths_are_refused() {
    let errors = refusals("duplicate-path");
    assert_eq!(kinds(&errors), [ErrorKind::DuplicatePath]);
    assert_eq!(errors[0].source, "duplicate-path/fragments/two/api.yaml");
    assert_eq!(errors[0].pointer, "/paths/~1things");
    assert!(
        errors[0]
            .detail
            .contains("duplicate-path/fragments/one/api.yaml"),
        "{}",
        errors[0]
    );
}

#[test]
fn paths_that_differ_only_in_parameter_names_are_refused() {
    let errors = refusals("duplicate-path-template");
    assert_eq!(kinds(&errors), [ErrorKind::DuplicatePath]);
    assert_eq!(
        errors[0].source,
        "duplicate-path-template/fragments/one/api.yaml"
    );
    assert_eq!(errors[0].pointer, "/paths/~1projects~1{projectId}");
    assert!(
        errors[0].detail.contains(
            "already defined as /projects/{project} in duplicate-path-template/root.yaml"
        ),
        "{}",
        errors[0]
    );
}

#[test]
fn path_templates_ignore_parameter_names_only() {
    assert_eq!(path_template("/projects/{project}"), "/projects/{}");
    assert_eq!(
        path_template("/projects/{project}"),
        path_template("/projects/{projectId}")
    );
    assert_ne!(
        path_template("/projects/{project}"),
        path_template("/projects/{project}/members")
    );
    assert_ne!(
        path_template("/projects/{project}"),
        path_template("/projects/default")
    );
    assert_eq!(path_template("/files/{name}.{ext}"), "/files/{}.{}");
    assert_eq!(path_template("/health"), "/health");
}

#[test]
fn duplicate_operation_ids_are_refused() {
    let errors = refusals("duplicate-operation-id");
    assert_eq!(kinds(&errors), [ErrorKind::DuplicateOperationId]);
    assert_eq!(
        errors[0].source,
        "duplicate-operation-id/fragments/one/api.yaml"
    );
    assert_eq!(errors[0].pointer, "/paths/~1one/get/operationId");
    assert_eq!(
        errors[0].detail,
        "the operationId getHealth is also used at valid/root.yaml#/paths/~1health/get/operationId"
    );
}

#[test]
fn duplicate_components_are_refused() {
    let errors = refusals("duplicate-component");
    assert_eq!(kinds(&errors), [ErrorKind::DuplicateComponent]);
    assert_eq!(
        errors[0].source,
        "duplicate-component/fragments/one/api.yaml"
    );
    assert_eq!(errors[0].pointer, "/components/schemas/Problem");
    assert!(
        errors[0].detail.contains("valid/root.yaml"),
        "{}",
        errors[0]
    );
}

#[test]
fn unresolved_and_external_references_are_refused() {
    let errors = refusals("unresolved-ref");
    assert_eq!(
        kinds(&errors),
        [ErrorKind::UnresolvedRef, ErrorKind::UnresolvedRef]
    );
    for error in &errors {
        assert_eq!(error.source, "unresolved-ref/fragments/one/api.yaml");
    }
    let pointers: Vec<&str> = errors.iter().map(|error| error.pointer.as_str()).collect();
    assert!(
        pointers.contains(&"/paths/~1one/get/responses/200/content/application~1json/schema/$ref")
    );
    assert!(pointers.contains(&"/paths/~1one/get/responses/500/$ref"));
}

#[test]
fn orphan_fragment_components_are_refused() {
    let errors = refusals("orphan-component");
    assert_eq!(kinds(&errors), [ErrorKind::OrphanComponent]);
    assert_eq!(errors[0].source, "orphan-component/fragments/one/api.yaml");
    assert_eq!(errors[0].pointer, "/components/schemas/Unused");
}

#[test]
fn orphan_root_components_are_refused() {
    let errors = refusals("orphan-root-component");
    assert_eq!(kinds(&errors), [ErrorKind::OrphanComponent]);
    assert_eq!(errors[0].source, "orphan-root-component/root.yaml");
    assert_eq!(errors[0].pointer, "/components/schemas/Leftover");
}

#[test]
fn only_listed_reader_components_need_no_path() {
    let (root, fragments) = sources("valid");
    let errors = assemble(&root, &fragments, &[]).unwrap_err();
    assert_eq!(kinds(&errors), [ErrorKind::OrphanComponent]);
    assert_eq!(errors[0].source, "valid/root.yaml");
    assert_eq!(errors[0].pointer, "/components/schemas/InternalOnly");

    let stale = vec![
        "schemas/InternalOnly".to_owned(),
        "schemas/Gone".to_owned(),
        "InternalOnly".to_owned(),
    ];
    let errors = assemble(&root, &fragments, &stale).unwrap_err();
    assert_eq!(
        kinds(&errors),
        [ErrorKind::UnresolvedRef, ErrorKind::UnresolvedRef]
    );
    for error in &errors {
        assert_eq!(error.source, "valid/root.yaml");
    }
}

#[test]
fn non_canonical_keys_are_refused() {
    let errors = refusals("non-canonical-key");
    assert_eq!(kinds(&errors), [ErrorKind::NonCanonicalKey; 3]);
    let found: Vec<(&str, &str)> = errors
        .iter()
        .map(|error| (error.source.as_str(), error.pointer.as_str()))
        .collect();
    assert!(found.contains(&("non-canonical-key/fragments/one/api.yaml", "/paths/one")));
    assert!(found.contains(&(
        "non-canonical-key/fragments/one/api.yaml",
        "/paths/one/get/responses"
    )));
    assert!(found.contains(&(
        "non-canonical-key/fragments/two/api.yaml",
        "/components/schemas/Bad Name"
    )));
}

#[test]
fn errors_name_the_source_and_pointer() {
    let errors = refusals("duplicate-path");
    assert_eq!(
        errors[0].to_string(),
        "duplicate-path/fragments/two/api.yaml#/paths/~1things: \
         the path /things is already defined in duplicate-path/fragments/one/api.yaml"
    );
    let broken = Source::new("broken.yaml", "paths: [unterminated");
    let errors = assemble(&broken, &[], &[]).unwrap_err();
    assert_eq!(kinds(&errors), [ErrorKind::Parse]);
    assert!(
        errors[0].to_string().starts_with("broken.yaml: "),
        "{}",
        errors[0]
    );
}

#[test]
fn check_reports_drift_that_write_repairs() {
    let repo = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-gen-check");
    let _ = fs::remove_dir_all(&repo);
    let copy = |from: &str| {
        let target = repo.join(from);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(fixtures().join(from), target).unwrap();
    };
    copy("valid/root.yaml");
    for name in discover(&fixtures(), "valid/fragments/*/api.yaml").unwrap() {
        copy(&name);
    }
    let layout = layout("valid");

    assert_eq!(
        check(&repo, &layout).unwrap(),
        ["valid/openapi.yaml", "valid/openapi.json"]
    );
    assert_eq!(
        write(&repo, &layout).unwrap(),
        ["valid/openapi.yaml", "valid/openapi.json"]
    );
    assert!(check(&repo, &layout).unwrap().is_empty());
    assert!(write(&repo, &layout).unwrap().is_empty());

    let yaml = repo.join("valid/openapi.yaml");
    let edited = fs::read_to_string(&yaml)
        .unwrap()
        .replace("Fixture API", "Edited API");
    fs::write(&yaml, edited).unwrap();
    assert_eq!(check(&repo, &layout).unwrap(), ["valid/openapi.yaml"]);

    fs::write(
        repo.join("valid/fragments/beta/api.yaml"),
        "components:\n  schemas:\n    Extra: {type: string}\n",
    )
    .unwrap();
    let failure = check(&repo, &layout).unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("valid/fragments/beta/api.yaml#/components/schemas/Extra"),
        "{failure}"
    );

    fs::remove_dir_all(&repo).unwrap();
}

#[test]
fn fragments_beside_the_root_exclude_the_root_and_the_generated_files() {
    let repo = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-gen-flat");
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(repo.join("api")).unwrap();
    fs::copy(
        fixtures().join("valid/root.yaml"),
        repo.join("api/root.yaml"),
    )
    .unwrap();
    for name in discover(&fixtures(), "valid/fragments/*/api.yaml").unwrap() {
        let owner = name.split('/').nth(2).unwrap();
        fs::copy(
            fixtures().join(&name),
            repo.join(format!("api/{owner}.yaml")),
        )
        .unwrap();
    }
    let layout = Layout {
        root: "api/root.yaml".to_owned(),
        fragments: "api/*.yaml".to_owned(),
        yaml: "api/openapi.yaml".to_owned(),
        json: "api/openapi.json".to_owned(),
        readers: readers(),
        rust: None,
    };

    assert_eq!(
        write(&repo, &layout).unwrap(),
        ["api/openapi.yaml", "api/openapi.json"]
    );
    // Once written, the generated YAML matches the pattern but is no fragment.
    let (_, fragments) = load(&repo, &layout).unwrap();
    let names: Vec<_> = fragments
        .iter()
        .map(|source| source.name.as_str())
        .collect();
    assert_eq!(names, ["api/alpha.yaml", "api/beta.yaml", "api/gamma.yaml"]);
    assert!(check(&repo, &layout).unwrap().is_empty());

    let (root, fragments) = sources("valid");
    let nested = assemble(&root, &fragments, &readers()).unwrap();
    assert_eq!(
        fs::read_to_string(repo.join("api/openapi.yaml")).unwrap(),
        nested.to_yaml()
    );
    fs::remove_dir_all(&repo).unwrap();
}
