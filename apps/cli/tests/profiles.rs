//! Profiles and the shared sign-in, through the built command.

use axum::{
    http::{HeaderMap, StatusCode},
    routing::{delete, get, put},
    Json, Router,
};
use canaveral_sdk::{
    generate_credential,
    stored::{ProfileName, ProfileStore, SessionStore},
    ApiOrigin, CredentialKind,
};
use serde_json::{json, Value};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
};

/// The state directory below a home directory, as the SDK finds it.
fn state(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Canaveral Core/state")
    } else {
        home.join(".local/state/canaveral-core")
    }
}

fn token() -> String {
    generate_credential(CredentialKind::Session)
        .unwrap()
        .expose()
        .to_owned()
}

/// An API that signs in with `TOKEN` and knows only the latest session.
async fn serve(sessions: Arc<Mutex<Vec<String>>>) -> String {
    let issued = sessions.clone();
    let current = sessions;
    let signed_in = |headers: &HeaderMap, sessions: &Mutex<Vec<String>>| {
        let bearer = headers
            .get("authorization")?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        sessions
            .lock()
            .unwrap()
            .iter()
            .any(|token| token == bearer)
            .then_some(())
    };
    let routes = Router::new()
        .route(
            "/api/v1/auth/sessions/{id}",
            put(move || async move {
                let token = token();
                issued.lock().unwrap().push(token.clone());
                Json(json!({"token": token, "session": {"accountId": "a"}}))
            }),
        )
        .route(
            "/api/v1/me",
            get(move |headers: HeaderMap| async move {
                match signed_in(&headers, &current) {
                    Some(()) => (StatusCode::OK, Json(json!({"me": true}))),
                    None => (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"code": "unauthenticated", "status": 401})),
                    ),
                }
            }),
        )
        .route(
            "/api/v1/auth/sessions/current",
            delete(|| async { StatusCode::NO_CONTENT }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    format!("http://{address}")
}

async fn canaveral(home: &Path, args: &[&str]) -> Output {
    let home = home.to_owned();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .args(["--output", "json"])
            .args(args)
            .env_clear()
            .env("HOME", home)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

fn json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn profiles_keep_a_sign_in_per_installation() {
    let home = tempfile::tempdir().unwrap();
    let sessions = Arc::new(Mutex::new(Vec::new()));
    let api = serve(sessions.clone()).await;
    let origin = ApiOrigin::new(api.parse().unwrap()).unwrap();
    let password = home.path().join("password");
    std::fs::write(&password, "secret\n").unwrap();
    std::fs::set_permissions(&password, std::fs::Permissions::from_mode(0o600)).unwrap();
    let password = password.to_str().unwrap();
    let account = "00000000-0000-0000-0000-000000000007";

    // The single session file of an earlier version moves into `default`.
    let legacy = token();
    sessions.lock().unwrap().push(legacy.clone());
    SessionStore::new(state(home.path()).join("session.json"))
        .save(&origin, &legacy)
        .unwrap();
    let whoami = canaveral(home.path(), &["--api", &api, "whoami"]).await;
    assert_eq!(json(&whoami), json!({"me": true}));
    assert!(!state(home.path()).join("session.json").exists());

    // Without a profile and without --api the CLI keeps its old default.
    let unnamed = canaveral(home.path(), &["whoami"]).await;
    assert_eq!(
        unnamed.status.code(),
        Some(2),
        "a session of another origin"
    );

    // A named profile keeps the origin and account of its sign-in.
    let login = [
        "--profile",
        "lab",
        "--api",
        &api,
        "login",
        account,
        "--password-file",
        password,
    ];
    json(&canaveral(home.path(), &login).await);
    let whoami = canaveral(home.path(), &["--profile", "lab", "whoami"]).await;
    assert_eq!(json(&whoami), json!({"me": true}));
    let profiles = ProfileStore::new(state(home.path()).join("profiles"));
    let names: Vec<_> = profiles
        .list()
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        names,
        [
            ProfileName::default_profile(),
            ProfileName::new("lab").unwrap()
        ]
    );
    let lab = profiles
        .get(&ProfileName::new("lab").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        (lab.origin, lab.account.map(|id| id.to_string())),
        (origin.clone(), Some(account.into()))
    );

    // A sign-out forgets only the session it signed out, so another
    // program's newer sign-in to `lab` stays; the CLI then signs that out.
    let before = profiles.generation().unwrap();
    let lab = ProfileName::new("lab").unwrap();
    let newer = token();
    sessions.lock().unwrap().push(newer.clone());
    let signed_out = profiles.session(&lab).load(&origin).unwrap();
    profiles.session(&lab).save(&origin, &newer).unwrap();
    assert!(profiles.generation().unwrap() > before);
    assert!(!profiles.session(&lab).forget(&signed_out).unwrap());
    json(&canaveral(home.path(), &["--profile", "lab", "logout"]).await);
    assert!(profiles.session(&lab).load(&origin).is_err());

    // The profile itself stays, signed out, and other profiles are untouched.
    let whoami = canaveral(home.path(), &["--profile", "lab", "whoami"]).await;
    assert_eq!(whoami.status.code(), Some(3));
    let default = canaveral(home.path(), &["--api", &api, "whoami"]).await;
    assert_eq!(json(&default), json!({"me": true}));

    let invalid = canaveral(home.path(), &["--profile", "Lab", "whoami"]).await;
    assert_eq!(invalid.status.code(), Some(2));
    let both = canaveral(
        home.path(),
        &["--profile", "lab", "--session-file", "x", "whoami"],
    )
    .await;
    assert_eq!(both.status.code(), Some(2));
}
