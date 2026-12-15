//! `canaveral-api-gen write` regenerates the OpenAPI contract;
//! `canaveral-api-gen check` fails when the generated files are stale.

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use canaveral_api_gen::{check, write, Layout};

const USAGE: &str = "\
usage: canaveral-api-gen <write|check> [--repo DIR] [--root FILE] [--fragments PATTERN]
                                       [--out DIR] [--reader SECTION/NAME]...

  write   assemble the contract and write src/core/api/openapi.yaml and src/core/api/openapi.json
  check   assemble the contract and fail if either generated file differs

  --repo DIR           repository root (default: the nearest directory above
                       the working directory that holds the root file)
  --root FILE          root document, relative to the repository
  --fragments PATTERN  owner fragments, relative to the repository; * and ?
                       match within one path segment; ** traverses directories
  --out DIR            write the bundle and the Rust bindings into DIR, relative
                       to the repository or absolute, instead of src/core/api/ and
                       src/core/api/src/generated/
  --reader SECTION/NAME
                       a component that only readers of the contract name, so
                       no path needs to reach it; repeat for each, and the
                       first use replaces the default list";

const WRITE: &str = "cargo run --locked -p canaveral-api-gen -- write";

fn find_repo(start: &Path, root: &str) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(root).is_file())
        .map(Path::to_path_buf)
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let mut command = None;
    let mut repo = None;
    let mut layout = Layout::default();
    let mut readers: Option<Vec<String>> = None;
    let mut out: Option<String> = None;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        let parsed = match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--repo" => value("--repo").map(|v| repo = Some(PathBuf::from(v))),
            "--root" => value("--root").map(|v| layout.root = v),
            "--fragments" => value("--fragments").map(|v| layout.fragments = v),
            "--out" => value("--out").map(|v| out = Some(v)),
            "--reader" => value("--reader").map(|v| readers.get_or_insert_with(Vec::new).push(v)),
            "write" | "check" if command.is_none() => {
                command = Some(arg.clone());
                Ok(())
            }
            other => Err(format!("unexpected argument {other}")),
        };
        if let Err(message) = parsed {
            eprintln!("canaveral-api-gen: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    }
    if let Some(readers) = readers {
        layout.readers = readers;
    }
    if let Some(out) = out {
        layout = layout.in_dir(&out);
    }
    let Some(command) = command else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let repo = match repo {
        Some(repo) => repo,
        None => {
            let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            match find_repo(&cwd, &layout.root) {
                Some(repo) => repo,
                None => {
                    eprintln!(
                        "canaveral-api-gen: no {} above {}; pass --repo",
                        layout.root,
                        cwd.display()
                    );
                    return ExitCode::from(2);
                }
            }
        }
    };

    if command == "write" {
        match write(&repo, &layout) {
            Ok(changed) if changed.is_empty() => println!("The API contract is up to date."),
            Ok(changed) => changed.iter().for_each(|path| println!("wrote {path}")),
            Err(failure) => {
                eprintln!("{failure}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }

    match check(&repo, &layout) {
        Ok(drifted) if drifted.is_empty() => {
            println!("The API contract is up to date.");
            ExitCode::SUCCESS
        }
        Ok(drifted) => {
            for path in drifted {
                eprintln!("{path} is not the generated contract. Run `{WRITE}`.");
            }
            ExitCode::FAILURE
        }
        Err(failure) => {
            eprintln!("{failure}");
            ExitCode::FAILURE
        }
    }
}
