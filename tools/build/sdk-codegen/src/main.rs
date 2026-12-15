//! `canaveral-sdk-codegen` rewrites the SDK's generated code from
//! `src/core/api/openapi.yaml`; `canaveral-sdk-codegen --check` fails when it is stale.

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use canaveral_sdk_codegen::{check, write, CONTRACT, WRITE};

const USAGE: &str = "\
usage: canaveral-sdk-codegen [--check] [--repo DIR]

  without --check  write the SDK's generated files from src/core/api/openapi.yaml
  --check          write nothing; fail if a generated file is stale
  --repo DIR       repository root (default: the nearest directory above the
                   working directory that holds src/core/api/openapi.yaml)";

fn find_repo(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(CONTRACT).is_file())
        .map(Path::to_path_buf)
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let mut checking = false;
    let mut repo = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--check" => checking = true,
            "--repo" => match args.next() {
                Some(dir) => repo = Some(PathBuf::from(dir)),
                None => {
                    eprintln!("canaveral-sdk-codegen: --repo needs a value\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            other => {
                eprintln!("canaveral-sdk-codegen: unexpected argument {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let repo = match repo.or_else(|| env::current_dir().ok().as_deref().and_then(find_repo)) {
        Some(repo) => repo,
        None => {
            eprintln!("canaveral-sdk-codegen: no directory above this one holds {CONTRACT}");
            return ExitCode::from(2);
        }
    };
    if checking {
        match check(&repo) {
            Ok(stale) if stale.is_empty() => ExitCode::SUCCESS,
            Ok(stale) => {
                for file in stale {
                    let state = if file.missing { "missing" } else { "stale" };
                    eprintln!("{}: {state}", file.path.display());
                }
                eprintln!("The SDK's generated code is out of date: run {WRITE}");
                ExitCode::FAILURE
            }
            Err(error) => {
                eprintln!("canaveral-sdk-codegen: {error}");
                ExitCode::FAILURE
            }
        }
    } else {
        match write(&repo) {
            Ok(changed) => {
                for path in changed {
                    println!("wrote {}", path.display());
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("canaveral-sdk-codegen: {error}");
                ExitCode::FAILURE
            }
        }
    }
}
