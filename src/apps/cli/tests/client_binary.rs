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

/// `node drain` and `node undrain` send the versioned placement PUT with
/// the given Operation-Id, and print the current node the API returns.
#[tokio::test(flavor = "multi_thread")]
async fn node_drain_and_undrain_send_the_versioned_placement_put() {
    use axum::{body::Bytes, extract::Path as Segment, routing::put};
    use std::sync::{Arc, Mutex};

    let token = generate_credential(CredentialKind::Session).unwrap();
    let seen: Arc<Mutex<Vec<(String, Value, Value)>>> = Arc::default();
    let record = seen.clone();
    let routes = Router::new().route(
        "/api/v1/nodes/{node}/placement",
        put(
            move |Segment(node): Segment<String>, headers: HeaderMap, body: Bytes| async move {
                let header = |name: &str| {
                    headers
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned)
                };
                let request: Value = serde_json::from_slice(&body).unwrap();
                record.lock().unwrap().push((
                    node.clone(),
                    serde_json::json!({
                        "if-match": header("if-match"),
                        "operation-id": header("operation-id"),
                    }),
                    request.clone(),
                ));
                let node = serde_json::json!({
                    "id": node,
                    "version": 8,
                    "cluster": {"placement": {"fenced": false, "draining": request["draining"]}},
                });
                (
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (header::ETAG, "\"8\""),
                    ],
                    node.to_string(),
                )
                    .into_response()
            },
        ),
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

    let node = "00000000-0000-0000-0000-000000000926";
    let operation = "00000000-0000-0000-0000-0000000000d1";
    let output = canaveral(
        &signed_in,
        &[
            "--api",
            &api,
            "--operation-id",
            operation,
            "node",
            "drain",
            node,
            "--version",
            "7",
        ],
    )
    .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed["cluster"]["placement"]["draining"], true);
    assert_eq!(printed["version"], 8);
    let output = canaveral(
        &signed_in,
        &["--api", &api, "node", "undrain", node, "--version", "8"],
    )
    .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let seen = seen.lock().unwrap().clone();
    let [(drained, drain_headers, drain), (undrained, undrain_headers, undrain)] =
        <[_; 2]>::try_from(seen).unwrap();
    assert_eq!((drained.as_str(), undrained.as_str()), (node, node));
    assert_eq!(
        drain_headers,
        serde_json::json!({"if-match": "\"7\"", "operation-id": operation})
    );
    assert_eq!(drain, serde_json::json!({"draining": true}));
    assert_eq!(undrain_headers["if-match"], "\"8\"");
    let generated = undrain_headers["operation-id"].as_str().unwrap();
    assert!(generated.parse::<uuid::Uuid>().is_ok() && generated != operation);
    assert_eq!(undrain, serde_json::json!({"draining": false}));
}

/// `recovery-key approve` signs on an offline machine: with no profile, no
/// session, no home directory and no reachable installation.
#[cfg(unix)]
#[test]
fn recovery_key_approve_signs_offline() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use std::os::unix::fs::PermissionsExt;
    use uuid::Uuid;

    let key = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    let installation = Uuid::from_u128(10);
    let directory = tempfile::tempdir().unwrap();
    let key_file = directory.path().join("recovery.key");
    std::fs::write(
        &key_file,
        format!(
            "installation: {installation}\nprivate-key: {}\n",
            URL_SAFE_NO_PAD.encode(key.to_bytes())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let manifest = directory.path().join("manifest.json");
    let nodes = |ids: &[u128]| -> Vec<Uuid> { ids.iter().copied().map(Uuid::from_u128).collect() };
    std::fs::write(
        &manifest,
        serde_json::json!({
            "installationId": installation,
            "epoch": 1,
            "candidate": Uuid::from_u128(1),
            "activation": { "term": 2, "leader": Uuid::from_u128(1), "index": 4 },
            "voters": nodes(&[1, 2]),
            "lost": nodes(&[2]),
        })
        .to_string(),
    )
    .unwrap();
    let run = |minutes: &str| {
        Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .args(["--output", "json", "--api", "https://127.0.0.1:9"])
            .args(["recovery-key", "approve", "--key-file"])
            .arg(&key_file)
            .arg("--manifest")
            .arg(&manifest)
            .args(["--expires-in-minutes", minutes])
            .env_clear()
            .output()
            .unwrap()
    };
    let output = run("10");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let signed = canaveral_domain::SignedRecoveryApproval::from_json(&output.stdout).unwrap();
    assert!(canaveral_domain::verify_approval(
        &key.verifying_key().to_bytes(),
        &signed
    ));
    assert_eq!((signed.approval.epoch, signed.approval.new_epoch), (1, 2));
    assert_eq!(signed.approval.expires_at - signed.approval.created_at, 600);
    // The prompt states the risk of a false list, and no key material leaks.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("powered off or disconnected"), "{stderr}");
    let private = URL_SAFE_NO_PAD.encode(key.to_bytes());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&private));
    assert!(!stderr.contains(&private));
    // A refusal is reported without signing anything.
    let refused = run("61");
    assert!(!refused.status.success());
    assert!(!String::from_utf8_lossy(&refused.stdout).contains("\"signature\""));
}
