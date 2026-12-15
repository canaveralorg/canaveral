//! The layers of the application. See `src/apps/console/guide.md`.

use std::{
    fs,
    path::{Path, PathBuf},
};

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn in_layer(path: &Path, layer: &str) -> bool {
    path.parent().is_some_and(|parent| {
        parent
            .components()
            .any(|component| component.as_os_str() == layer)
    })
}

/// The files under `src` that satisfy `applies`, with their text.
fn files(applies: impl Fn(&Path) -> bool) -> Vec<(PathBuf, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    sources(&root, &mut paths);
    let files: Vec<_> = paths
        .into_iter()
        .filter(|path| applies(path.strip_prefix(&root).unwrap()))
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            (path, text)
        })
        .collect();
    assert!(!files.is_empty());
    files
}

/// The files under `src` that satisfy `applies` and contain `forbidden`.
fn offenders(applies: impl Fn(&Path) -> bool, forbidden: &str) -> Vec<PathBuf> {
    files(applies)
        .into_iter()
        .filter(|(_, text)| text.contains(forbidden))
        .map(|(path, _)| path)
        .collect()
}

#[test]
fn the_model_does_not_use_gpui() {
    let found = offenders(|path| in_layer(path, "model"), "gpui_kit");
    assert_eq!(found, Vec::<PathBuf>::new());
}

#[test]
fn only_the_kit_module_names_the_component_library() {
    let found = offenders(|path| !path.starts_with("kit"), "component::");
    assert_eq!(found, Vec::<PathBuf>::new());
}

/// What the rest of the application may name of the SDK: what went wrong and
/// the generated wire types, which are plain data, never what sends.
const OUTSIDE_THE_API: &[&str] = &[
    "ApiError",
    "ConfigError",
    "Error",
    "ErrorCode",
    "InvalidResponseError",
    "Problem",
    // A credential to show once, which wipes its memory when it is dropped:
    // src/access/screens/secret_dialog.rs holds one only while its dialog is open.
    "Secret",
    "UncertainMutationError",
    "UncertainReason",
    "stored::StoreError",
];

/// Every path named after `canaveral_sdk::`, with groups expanded:
/// `canaveral_sdk::{a, b::{c, d}}` names `a`, `b::c` and `b::d`.
fn sdk_paths(text: &str) -> Vec<String> {
    fn expand(prefix: &str, text: &str, found: &mut Vec<String>) {
        let mut depth = 0;
        let mut start = 0;
        let mut parts = Vec::new();
        for (index, character) in text.char_indices() {
            match character {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&text[start..index]);
                    start = index + 1;
                }
                _ => {}
            }
        }
        parts.push(&text[start..]);
        for part in parts
            .into_iter()
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            match part.find('{') {
                Some(open) => {
                    let inner = &part[open + 1..part.rfind('}').unwrap()];
                    expand(&format!("{prefix}{}", &part[..open]), inner, found);
                }
                None => found.push(format!("{prefix}{part}")),
            }
        }
    }
    let mut found = Vec::new();
    for (index, _) in text.match_indices("canaveral_sdk::") {
        let rest = &text[index + "canaveral_sdk::".len()..];
        // The length of a group that starts right after its `{`.
        let group_length = |group: &str| {
            let mut depth = 1;
            group
                .char_indices()
                .find(|&(_, character)| {
                    depth += match character {
                        '{' => 1,
                        '}' => -1,
                        _ => 0,
                    };
                    depth == 0
                })
                .unwrap()
                .0
        };
        let named = if let Some(group) = rest.strip_prefix('{') {
            &group[..group_length(group)]
        } else {
            let end = rest
                .find(|character: char| !(character.is_alphanumeric() || "_:".contains(character)))
                .unwrap_or(rest.len());
            match rest[end..].strip_prefix('{') {
                // `canaveral_sdk::a::{b, c}`
                Some(group) if rest[..end].ends_with("::") => {
                    &rest[..end + 1 + group_length(group) + 1]
                }
                _ => rest[..end].trim_end_matches(':'),
            }
        };
        expand("", named, &mut found);
    }
    found
        .into_iter()
        .map(|path| path.split(" as ").next().unwrap().trim().to_owned())
        .collect()
}

#[test]
fn only_the_api_module_names_what_reaches_the_api() {
    let mut named = Vec::new();
    for (path, text) in files(|path| !in_layer(path, "api")) {
        for sdk_path in sdk_paths(&text) {
            let plain_data = sdk_path.starts_with("types::");
            if !plain_data && !OUTSIDE_THE_API.contains(&sdk_path.as_str()) {
                named.push(format!("{}: {sdk_path}", path.display()));
            }
        }
    }
    assert_eq!(named, Vec::<String>::new());
}

/// The Console reads the SDK's generated types and declares none of its own.
/// Only the `api/` layer may write JSON for the API, and it uses the SDK's types too.
#[test]
fn the_console_declares_no_wire_types() {
    let mut found = Vec::new();
    for (path, text) in files(|path| !in_layer(path, "api")) {
        for derive in ["Deserialize", "Serialize"] {
            if text.contains(&format!("derive({derive}"))
                || text.contains(&format!(", {derive}"))
                || text.contains(&format!("serde::{derive}"))
            {
                found.push(format!("{}: {derive}", path.display()));
            }
        }
    }
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn the_sdk_paths_are_read_with_their_groups() {
    let text = "use canaveral_sdk::{stored::{SessionStore, StoreError}, Error as Failure};\n\
                use canaveral_sdk::types::{Id, Me};\n\
                fn f(_: canaveral_sdk::Call) {}";
    assert_eq!(
        sdk_paths(text),
        [
            "stored::SessionStore",
            "stored::StoreError",
            "Error",
            "types::Id",
            "types::Me",
            "Call"
        ]
    );
}

/// HTTP and WebSocket clients. Only the SDK may bring them in.
const NETWORK_CLIENTS: &[&str] = &[
    "async-tungstenite",
    "attohttpc",
    "awc",
    "curl",
    "fastwebsockets",
    "h2",
    "h3",
    "hyper",
    "hyper-util",
    "isahc",
    "quinn",
    "reqwest",
    "surf",
    "tokio-tungstenite",
    "tokio-websockets",
    "tungstenite",
    "ureq",
    "websocket",
];

/// The packages that a manifest names in its dependency tables, including
/// one renamed with `package = "…"`.
fn direct_dependencies(manifest: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut in_dependencies = false;
    for line in manifest.lines().map(str::trim) {
        if let Some(table) = line.strip_prefix('[') {
            let table = table.trim_end_matches(']');
            // In a `[dependencies.name]` table the keys are its settings.
            in_dependencies = table.ends_with("dependencies");
            if let Some((_, name)) = table.split_once("dependencies.") {
                found.push(name.trim_matches('"').to_owned());
            }
            continue;
        }
        if line.starts_with("package") {
            if let Some(name) = line.split('"').nth(1) {
                found.push(name.to_owned());
            }
            continue;
        }
        if !in_dependencies || line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            found.push(
                key.trim()
                    .split('.')
                    .next()
                    .unwrap()
                    .trim_matches('"')
                    .to_owned(),
            );
            if let Some((_, rest)) = value.split_once("package") {
                if let Some(name) = rest.split('"').nth(1) {
                    found.push(name.to_owned());
                }
            }
        }
    }
    found
}

#[test]
fn only_the_sdk_brings_an_http_or_websocket_client() {
    let manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let dependencies = direct_dependencies(&manifest);
    assert!(dependencies.iter().any(|name| name == "canaveral-sdk"));
    let named: Vec<_> = dependencies
        .iter()
        .filter(|name| NETWORK_CLIENTS.contains(&name.as_str()))
        .collect();
    assert_eq!(named, Vec::<&String>::new());
}

#[test]
fn dependencies_are_read_in_every_form() {
    let manifest = "[dependencies]\nreqwest = \"0.12\"\nweb = { package = \"ureq\", version = \"2\" }\n\
                    [target.'cfg(unix)'.dependencies]\nhyper.version = \"1\"\n\
                    [dev-dependencies.tungstenite]\nversion = \"0.29\"\n[profile.release]\nstrip = true\n";
    assert_eq!(
        direct_dependencies(manifest),
        ["reqwest", "web", "ureq", "hyper", "tungstenite"]
    );
}
