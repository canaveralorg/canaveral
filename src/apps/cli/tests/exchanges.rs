//! The CLI and its MCP server replay the first-release exchange corpus that
//! the daemon's HTTP tests record. The SDK test proves that the SDK sends
//! exactly the recorded requests; here every command must send exactly those
//! requests too, so the CLI adds nothing to the wire beyond the SDK (D72).

#[path = "../../../sdk/rust/tests/support/replay.rs"]
mod replay;

use canaveral_sdk::{generate_credential, stored::SessionStore, ApiOrigin, CredentialKind, Uuid};
use replay::{exchange, Replay};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const CLI: &str = env!("CARGO_BIN_EXE_canaveral");

/// The IDs in the recorded path of `name`, in order.
fn ids(name: &str) -> Vec<String> {
    exchange(name)["request"]["path"]
        .as_str()
        .unwrap()
        .split('/')
        .filter(|segment| segment.parse::<Uuid>().is_ok())
        .map(str::to_owned)
        .collect()
}

fn operation(name: &str) -> String {
    exchange(name)["request"]["headers"]["operation-id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn body(name: &str) -> &'static Value {
    &exchange(name)["response"]["body"]
}

/// The body as the CLI prints it: the CLI adds the ETag's version to an
/// object that has none.
fn shown(name: &str) -> Value {
    let mut shown = body(name).clone();
    let etag = exchange(name)["response"]["headers"]["etag"].as_str();
    if let (Some(etag), Some(object)) = (etag, shown.as_object_mut()) {
        let version: u64 = etag.trim_matches('"').parse().unwrap();
        object.entry("version").or_insert(json!(version));
    }
    shown
}

struct Session {
    _dir: tempfile::TempDir,
    file: PathBuf,
    origin: String,
}

impl Session {
    fn new(api: &Replay) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session.json");
        let origin = ApiOrigin::new(api.origin.parse().unwrap()).unwrap();
        let token = generate_credential(CredentialKind::Session).unwrap();
        SessionStore::new(file.clone())
            .save(&origin, token.expose())
            .unwrap();
        Self {
            _dir: dir,
            file,
            origin: api.origin.clone(),
        }
    }

    async fn run(&self, args: &[&str]) -> Output {
        self.run_with_output("json", args).await
    }

    async fn run_with_output(&self, output: &str, args: &[&str]) -> Output {
        let mut command = Command::new(CLI);
        command
            .args(["--output", output, "--api", &self.origin, "--session-file"])
            .arg(&self.file)
            .args(args)
            .stdin(Stdio::null());
        tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap()
    }

    async fn ok(&self, args: &[&str]) -> Value {
        let output = self.run(args).await;
        assert!(
            output.status.success(),
            "canaveral {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

/// The requests of the named exchanges, as recorded.
fn recorded(names: &[&str]) -> Vec<Value> {
    names
        .iter()
        .map(|name| exchange(name)["request"].clone())
        .collect()
}

fn spec_file(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}.json"));
    let spec = &exchange(name)["request"]["body"]["spec"];
    std::fs::write(&path, serde_json::to_vec(spec).unwrap()).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cli_replays_the_first_release_corpus() {
    let api = Replay::start().await;
    let session = Session::new(&api);

    let status = session.ok(&["status"]).await;
    assert_eq!(
        api.requests(),
        recorded(&["getInstallation", "listNodes", "getInstallationDiagnostics"])
    );
    assert_eq!(status["installation"], shown("getInstallation"));
    assert_eq!(status["nodes"], body("listNodes")["items"]);
    assert_eq!(status["diagnostics"], shown("getInstallationDiagnostics"));

    // An organisation, and the same command again with its Operation-Id.
    let [organisation] = ids("createOrganisation").try_into().unwrap();
    let create = exchange("createOrganisation")["request"]["body"].clone();
    let id = operation("createOrganisation");
    let args = [
        "--operation-id",
        &id,
        "org",
        "create",
        create["name"].as_str().unwrap(),
        "--id",
        &organisation,
        "--first-owner",
        create["firstOwnerId"].as_str().unwrap(),
        "--self-owner",
    ];
    for name in ["createOrganisation", "createOrganisationRetry"] {
        let created = session.ok(&args).await;
        assert_eq!(api.requests(), recorded(&[name]), "{name}");
        assert_eq!(created["organisation"], shown(name));
    }
    let listed = session.ok(&["org", "list"]).await;
    assert_eq!(api.requests(), recorded(&["listOrganisations"]));
    assert_eq!(listed, shown("listOrganisations"));

    let [_, project] = ids("createProject").try_into().unwrap();
    let create = exchange("createProject")["request"]["body"].clone();
    let id = operation("createProject");
    let created = session
        .ok(&[
            "--operation-id",
            &id,
            "project",
            "--organisation",
            &organisation,
            "create",
            create["name"].as_str().unwrap(),
            "--id",
            &project,
            "--first-admin",
            create["firstOwnerId"].as_str().unwrap(),
        ])
        .await;
    assert_eq!(api.requests(), recorded(&["createProject"]));
    assert_eq!(created, shown("createProject"));

    // A versioned patch, then one against the superseded version.
    let [_, _, service] = ids("editService").try_into().unwrap();
    let specs = tempfile::tempdir().unwrap();
    for name in ["editService", "editServiceStale"] {
        let spec = spec_file(specs.path(), name);
        let id = operation(name);
        let output = session
            .run(&[
                "--operation-id",
                &id,
                "permanent",
                "--organisation",
                &organisation,
                "--project",
                &project,
                "service",
                "edit",
                &service,
                "--version",
                "1",
                "--spec",
                spec.to_str().unwrap(),
            ])
            .await;
        assert_eq!(api.requests(), recorded(&[name]), "{name}");
        if exchange(name)["response"]["status"] == 200 {
            assert!(output.status.success(), "{name}");
            let edited: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(edited, shown(name));
        } else {
            assert!(!output.status.success(), "{name}");
            let problem: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(problem["code"], body(name)["code"], "{name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn project_admin_and_member_commands_keep_the_existing_wire_roles() {
    use axum::{
        body::Bytes,
        http::{HeaderMap, Method, Uri},
        routing::any,
        Router,
    };

    let [organisation, project, member] = ids("createProjectMember").try_into().unwrap();
    let path = format!("/organisations/{organisation}/projects/{project}/members/{member}");
    let problem = json!({
        "type": "urn:canaveral:problem:last_owner",
        "title": "At least one owner is required",
        "status": 409,
        "code": "last_owner",
    });
    let api = Replay::start_with(|state| {
        let problem = problem.clone();
        let handler = move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
            state.take(&method, &uri, &headers, &bytes);
            let response = if headers
                .get("if-match")
                .is_some_and(|version| version == "\"3\"")
            {
                json!({
                    "status": 409,
                    "headers": {"content-type": "application/problem+json"},
                    "body": problem,
                })
            } else {
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                let mut answer = body("createProjectMember").clone();
                answer["role"] = request["role"].clone();
                json!({
                    "status": if method == Method::PUT { 201 } else { 200 },
                    "headers": {"content-type": "application/json"},
                    "body": answer,
                })
            };
            async move { replay::respond(&json!({"response": response})) }
        };
        Router::new().route(&format!("/api/v1{path}"), any(handler))
    })
    .await;
    let session = Session::new(&api);
    let scope = [
        "member",
        "--organisation",
        &organisation,
        "--project",
        &project,
    ];
    let organisation_member = body("createProjectMember")["organisationMemberId"]
        .as_str()
        .unwrap();
    for (role, wire) in [("admin", "owner"), ("member", "member")] {
        let mut grant = scope.to_vec();
        grant.extend([
            "create",
            "--id",
            &member,
            "--organisation-member",
            organisation_member,
            role,
        ]);
        let created = session.ok(&grant).await;
        let [request] = api.requests().try_into().unwrap();
        assert_eq!(request["method"], "PUT");
        assert_eq!(request["path"], path);
        assert_eq!(
            request["body"],
            json!({"organisationMemberId": organisation_member, "role": wire})
        );
        assert_eq!(created["role"], wire);

        let mut edit = scope.to_vec();
        edit.extend(["update", &member, "--version", "1", role]);
        let updated = session.ok(&edit).await;
        let [request] = api.requests().try_into().unwrap();
        assert_eq!(request["method"], "PATCH");
        assert_eq!(request["path"], path);
        assert_eq!(request["headers"]["if-match"], "\"1\"");
        assert_eq!(request["body"], json!({"role": wire}));
        assert_eq!(updated["role"], wire);
    }

    let mut demote = scope.to_vec();
    demote.extend(["update", &member, "--version", "3", "member"]);
    let refused = session.run(&demote).await;
    assert_eq!(refused.status.code(), Some(5));
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stderr).unwrap(),
        problem
    );
    let refused = session.run_with_output("text", &demote).await;
    assert_eq!(refused.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Make someone else an admin first."));
    assert_eq!(api.requests().len(), 2);

    let refused = session
        .run(&["member", "--organisation", &organisation, "create", "admin"])
        .await;
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("admin requires --project"));
    assert!(api.requests().is_empty());
}

/// The MCP server reads an ephemeral request through the same SDK call.
#[tokio::test(flavor = "multi_thread")]
async fn the_mcp_server_replays_the_first_release_corpus() {
    let api = Replay::start().await;
    let [organisation, project, request] = ids("getMissingEphemeral").try_into().unwrap();
    let key = generate_credential(CredentialKind::ProjectKey).unwrap();
    let mut server = Command::new(CLI)
        .args(["--api", &api.origin, "mcp", "--organisation", &organisation])
        .args(["--project", &project])
        .env("CANAVERAL_MCP_PROJECT_KEY", key.expose())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let messages = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "replay", "version": "1"},
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "environment_status", "arguments": {"requestId": request},
        }}),
    ];
    let replies = tokio::task::spawn_blocking(move || {
        let mut replies = Vec::new();
        for message in messages {
            writeln!(input, "{message}").unwrap();
            input.flush().unwrap();
            if message.get("id").is_some() {
                let mut line = String::new();
                output.read_line(&mut line).unwrap();
                replies.push(serde_json::from_str::<Value>(&line).unwrap());
            }
        }
        drop(input);
        replies
    })
    .await
    .unwrap();
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(api.requests(), recorded(&["getMissingEphemeral"]));
    let result = &replies[1]["result"];
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["structuredContent"]["code"],
        body("getMissingEphemeral")["code"],
        "{result}"
    );
    let status = tokio::task::spawn_blocking(move || server.wait().unwrap())
        .await
        .unwrap();
    assert!(status.success());
}
