//! The layers of the application. See `docs/core/console.md`.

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

/// The files under `src` that satisfy `applies` and contain `forbidden`.
fn offenders(applies: impl Fn(&Path) -> bool, forbidden: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    files.retain(|path| applies(path.strip_prefix(&root).unwrap()));
    assert!(!files.is_empty());
    files.retain(|path| fs::read_to_string(path).unwrap().contains(forbidden));
    files
}

#[test]
fn the_model_does_not_use_gpui() {
    let found = offenders(|path| path.starts_with("model"), "gpui_kit");
    assert_eq!(found, Vec::<PathBuf>::new());
}

#[test]
fn only_the_kit_module_names_the_component_library() {
    let found = offenders(|path| !path.starts_with("kit"), "component::");
    assert_eq!(found, Vec::<PathBuf>::new());
}
