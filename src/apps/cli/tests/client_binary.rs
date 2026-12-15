use axum::{
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use canaveral_sdk::{generate_credential, stored::SessionStore, ApiOrigin, CredentialKind};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output},
};

#[test]
fn version_uses_the_installed_command_name() {
    let output = Command::new(env!("CARGO_BIN_EXE_canaveral"))
        .arg("--version")
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        format!("canaveral {}\n", env!("CARGO_PKG_VERSION")).as_bytes()
    );
}

/// The contract of this checkout, as a daemon built from it serves it.
fn contract() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/api/openapi.json");
    std::fs::read_to_string(path).unwrap()
}

async fn canaveral(session_file: &Path, args: &[&str]) -> Output {
    let session_file = session_file.to_owned();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .args(["--output", "json"])
            .args(args)
            .env_clear()
            .env("CANAVERAL_CORE_SESSION_FILE", session_file)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn openapi_prints_the_served_contract() {
    let token = generate_credential(CredentialKind::Session).unwrap();
    let bearer = format!("Bearer {}", token.expose());
    let routes = Router::new().route(
        "/api/v1/openapi.json",
        get(move |headers: HeaderMap| async move {
            if headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                == Some(bearer.as_str())
            {
                ([(header::CONTENT_TYPE, "application/json")], contract()).into_response()
            } else {
                let problem =
                    r#"{"code":"unauthenticated","status":401,"title":"Authentication required"}"#;
                (StatusCode::UNAUTHORIZED, problem).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let signed_in = directory.path().join("session.json");
    SessionStore::new(signed_in.clone())
        .save(
            &ApiOrigin::new(api.parse().unwrap()).unwrap(),
            token.expose(),
        )
        .unwrap();
    let output = canaveral(&signed_in, &["--api", &api, "openapi"]).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let served: Value = serde_json::from_str(&contract()).unwrap();
    assert_eq!(printed, served);

    // A caller that never signed in gets the API's refusal, not a contract.
    let signed_out = directory.path().join("none.json");
    let output = canaveral(&signed_out, &["--api", &api, "openapi"]).await;
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    let problem: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(problem["code"], "unauthenticated");
}
