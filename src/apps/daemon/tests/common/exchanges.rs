//! The first-release exchange corpus, `src/core/api/fixtures/exchanges/first-release.json`.
//!
//! One scenario drives a daemon over HTTP, the operations of the first-release
//! journal and the refusals a client meets on the way, and records every
//! request and response. A [`Normaliser`] turns the recording into the corpus
//! form: server-chosen IDs, credentials, cursors and clock readings become
//! stable placeholders. [`check`] compares the result with the committed
//! corpus, or rewrites the corpus when `CANAVERAL_UPDATE_FIXTURES` is set.
//! `src/core/api/fixtures/README.md` documents the format.
#![allow(dead_code)]

use futures_util::StreamExt;
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    time::Duration,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};
use uuid::Uuid;

/// The environment variable that rewrites the corpus instead of comparing.
pub const UPDATE: &str = "CANAVERAL_UPDATE_FIXTURES";
/// The watch subprotocol.
pub const PROTOCOL: &str = "canaveral.watch.v1";
/// The password of every account the scenario sets up.
pub const PASSWORD: &str = "first release exchange password";

/// IDs the client chooses. Each is below 2^64, so the normaliser keeps it.
pub const ORGANISATION: Uuid = Uuid::from_u128(0xa1_0001);
pub const ORGANISATION_OWNER: Uuid = Uuid::from_u128(0xa1_0002);
pub const FOREIGN_ORGANISATION: Uuid = Uuid::from_u128(0xa1_0003);
pub const FOREIGN_OWNER: Uuid = Uuid::from_u128(0xa1_0004);
pub const MISSING_ORGANISATION: Uuid = Uuid::from_u128(0xa1_0005);
pub const ENGINEER: Uuid = Uuid::from_u128(0xa1_0006);
pub const ENGINEER_SETUP: Uuid = Uuid::from_u128(0xa1_0007);
pub const PROJECT: Uuid = Uuid::from_u128(0xa1_0010);
pub const PROJECT_OWNER: Uuid = Uuid::from_u128(0xa1_0011);
pub const PROJECT_ENGINEER: Uuid = Uuid::from_u128(0xa1_0012);
pub const KEY: Uuid = Uuid::from_u128(0xa1_0013);
pub const SERVICE: Uuid = Uuid::from_u128(0xa1_0020);
pub const MISSING_REQUEST: Uuid = Uuid::from_u128(0xa1_0021);
pub const OPERATOR_SESSION: Uuid = Uuid::from_u128(0xa1_0030);
pub const ENGINEER_SESSION: Uuid = Uuid::from_u128(0xa1_0031);
pub const WRONG_SESSION: Uuid = Uuid::from_u128(0xa1_0032);
/// Operation IDs count up from here, one per mutating exchange.
const OPERATIONS: u128 = 0x0e00_0000;

/// Request headers the corpus keeps.
const REQUEST_HEADERS: &[&str] = &[
    "operation-id",
    "if-match",
    "content-type",
    "origin",
    "sec-websocket-protocol",
];
/// Response headers the corpus keeps, besides every `canaveral-*` header.
const RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "etag",
    "retry-after",
    "cache-control",
    "vary",
    "www-authenticate",
    "sec-websocket-protocol",
];
/// JSON keys whose string value is a credential.
const SECRET_KEYS: &[&str] = &["token"];
/// JSON keys and query parameters whose value is an opaque cursor.
const CURSOR_KEYS: &[&str] = &["cursor", "nextCursor", "watchCursor"];
/// The placeholder of every clock reading, in seconds.
pub const TIME: u64 = 1_000_000_000;

/// One recorded exchange in corpus form.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Exchange {
    pub name: String,
    pub operation_id: String,
    pub request: Request,
    pub response: Response,
    /// The messages of a watch stream, in order; a close is `{"close": code}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<Vec<Value>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub method: String,
    /// The path below `/api/v1`.
    pub path: String,
    pub query: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
}

pub fn corpus_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../core/api/fixtures/exchanges/first-release.json")
}

pub fn encode(exchanges: &[Exchange]) -> String {
    let mut text = serde_json::to_string_pretty(exchanges).unwrap();
    text.push('\n');
    text
}

pub fn load() -> Vec<Exchange> {
    serde_json::from_str(&std::fs::read_to_string(corpus_path()).unwrap()).unwrap()
}

/// Compare `actual` with the committed corpus, or rewrite the corpus when
/// `CANAVERAL_UPDATE_FIXTURES` is set.
pub fn check(actual: &[Exchange]) {
    let path = corpus_path();
    if std::env::var_os(UPDATE).is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, encode(actual)).unwrap();
        return;
    }
    let expected = load();
    for (expected, actual) in expected.iter().zip(actual) {
        assert_eq!(
            expected, actual,
            "exchange {} differs from the corpus; run with {UPDATE}=1 if the change is intended",
            expected.name
        );
    }
    assert_eq!(
        expected.len(),
        actual.len(),
        "the corpus holds another number of exchanges; run with {UPDATE}=1 if the change is intended"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), encode(actual));
}

/// One exchange as it happened, with real IDs, credentials and clock readings.
#[derive(Clone, Debug)]
pub struct Raw {
    pub name: String,
    pub operation: &'static str,
    pub method: Method,
    pub path: String,
    pub query: Option<String>,
    /// The Authorization header. It never enters the corpus.
    pub auth: Option<String>,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Value>,
    pub status: u16,
    pub response_headers: Vec<(String, String)>,
    pub response_body: Vec<u8>,
    pub frames: Option<Vec<Value>>,
}

impl Raw {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.response_body)
            .unwrap_or_else(|_| panic!("{} answered {} without JSON", self.name, self.status))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.response_headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn operation_id(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| *key == "operation-id")
            .map(|(_, value)| value.as_str())
    }

    /// A change that the daemon keeps a receipt for: a committed mutation
    /// other than those that return or revoke a credential.
    pub fn replayable(&self) -> bool {
        self.method != Method::GET
            && (200..300).contains(&self.status)
            && !["redeemSetup", "signIn", "signOut"].contains(&self.operation)
    }

    fn path_and_query(&self) -> String {
        match &self.query {
            Some(query) => format!("{}?{query}", self.path),
            None => self.path.clone(),
        }
    }
}

/// One request the scenario sends.
pub struct Step {
    name: String,
    operation: &'static str,
    method: Method,
    path: String,
    query: Option<String>,
    auth: Option<String>,
    if_match: Option<u64>,
    body: Option<Value>,
    operation_id: Option<Uuid>,
}

pub fn step(name: &str, operation: &'static str, method: Method, path: impl Into<String>) -> Step {
    Step {
        name: name.into(),
        operation,
        method,
        path: path.into(),
        query: None,
        auth: None,
        if_match: None,
        body: None,
        operation_id: None,
    }
}

impl Step {
    pub fn auth(mut self, auth: &str) -> Self {
        self.auth = Some(auth.into());
        self
    }
    pub fn query(mut self, query: &str) -> Self {
        self.query = Some(query.into());
        self
    }
    pub fn if_match(mut self, version: u64) -> Self {
        self.if_match = Some(version);
        self
    }
    pub fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }
    /// Repeat the Operation-Id of an earlier exchange.
    pub fn operation_id(mut self, id: &str) -> Self {
        self.operation_id = Some(id.parse().unwrap());
        self
    }
}

/// Sends the scenario's requests to one daemon and records them.
pub struct Driver {
    client: Client,
    base: String,
    next_operation: u128,
    pub raw: Vec<Raw>,
}

impl Driver {
    /// `origin` is the daemon's `http://address`.
    pub fn new(origin: &str) -> Self {
        Self {
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            base: origin.trim_end_matches('/').to_owned(),
            next_operation: OPERATIONS,
            raw: Vec::new(),
        }
    }

    /// Point the driver at a restarted daemon.
    pub fn set_origin(&mut self, origin: &str) {
        self.base = origin.trim_end_matches('/').to_owned();
    }

    fn url(&self, path_and_query: &str) -> String {
        format!("{}/api/v1{path_and_query}", self.base)
    }

    /// Send `step` and record it.
    pub async fn send(&mut self, step: Step) -> &Raw {
        let operation_id = match (step.operation_id, step.method == Method::GET) {
            (Some(id), _) => Some(id),
            (None, false) => {
                self.next_operation += 1;
                Some(Uuid::from_u128(self.next_operation))
            }
            (None, true) => None,
        };
        let mut headers = Vec::new();
        if let Some(id) = operation_id {
            headers.push(("operation-id", id.to_string()));
        }
        if let Some(version) = step.if_match {
            headers.push(("if-match", format!("\"{version}\"")));
        }
        if step.body.is_some() {
            headers.push(("content-type", "application/json".to_owned()));
        }
        let raw = Raw {
            name: step.name,
            operation: step.operation,
            method: step.method,
            path: step.path,
            query: step.query,
            auth: step.auth,
            headers,
            body: step.body,
            status: 0,
            response_headers: Vec::new(),
            response_body: Vec::new(),
            frames: None,
        };
        let raw = self.exchange(raw).await;
        self.raw.push(raw);
        self.raw.last().unwrap()
    }

    /// Send the request of `raw` again, unchanged, and return what came back.
    pub async fn resend(&self, raw: &Raw) -> Raw {
        let mut again = raw.clone();
        again.status = 0;
        again.response_headers.clear();
        again.response_body.clear();
        self.exchange(again).await
    }

    async fn exchange(&self, mut raw: Raw) -> Raw {
        let mut request = self
            .client
            .request(raw.method.clone(), self.url(&raw.path_and_query()));
        for (name, value) in &raw.headers {
            request = request.header(*name, value);
        }
        if let Some(auth) = &raw.auth {
            request = request.header("authorization", auth);
        }
        if let Some(body) = &raw.body {
            request = request.body(serde_json::to_vec(body).unwrap());
        }
        let response = request.send().await.unwrap();
        raw.status = response.status().as_u16();
        raw.response_headers = kept(response.headers());
        raw.response_body = response.bytes().await.unwrap().to_vec();
        raw
    }

    /// Ask for a watch without completing a WebSocket handshake: the
    /// refusals of a missing or unknown subprotocol.
    pub async fn watch_refusal(
        &mut self,
        name: &str,
        query: &str,
        auth: &str,
        protocol: Option<&str>,
    ) -> &Raw {
        let mut headers = Vec::new();
        if let Some(protocol) = protocol {
            headers.push(("sec-websocket-protocol", protocol.to_owned()));
        }
        let mut request = self
            .client
            .get(self.url(&format!("/watch?{query}")))
            .header("authorization", auth)
            .header("connection", "upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        for (name, value) in &headers {
            request = request.header(*name, value);
        }
        let response = request.send().await.unwrap();
        self.raw.push(Raw {
            name: name.into(),
            operation: "watch",
            method: Method::GET,
            path: "/watch".into(),
            query: Some(query.into()),
            auth: Some(auth.into()),
            headers,
            body: None,
            status: response.status().as_u16(),
            response_headers: kept(response.headers()),
            response_body: response.bytes().await.unwrap().to_vec(),
            frames: None,
        });
        self.raw.last().unwrap()
    }

    /// Open a watch, record its handshake and return the stream with the
    /// index of its exchange. Record its frames with [`Driver::frames`].
    pub async fn watch(&mut self, name: &str, query: &str, auth: &str) -> (Watch, usize) {
        let (stream, status, headers) = open_watch(&self.base, query, auth).await;
        self.raw.push(Raw {
            name: name.into(),
            operation: "watch",
            method: Method::GET,
            path: "/watch".into(),
            query: Some(query.into()),
            auth: Some(auth.into()),
            headers: vec![("sec-websocket-protocol", PROTOCOL.into())],
            body: None,
            status,
            response_headers: headers,
            response_body: Vec::new(),
            frames: Some(Vec::new()),
        });
        (stream, self.raw.len() - 1)
    }

    /// Record `frames` as the messages of the watch at `index`.
    pub fn frames(&mut self, index: usize, frames: &[Value]) {
        self.raw[index]
            .frames
            .as_mut()
            .unwrap()
            .extend_from_slice(frames);
    }
}

pub type Watch = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn kept(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    let mut kept: Vec<_> = headers
        .iter()
        .filter(|(name, _)| {
            RESPONSE_HEADERS.contains(&name.as_str()) || name.as_str().starts_with("canaveral-")
        })
        .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap().to_owned()))
        .collect();
    kept.sort();
    kept
}

/// Open a watch with the watch subprotocol. Panics unless the daemon
/// switches protocols.
pub async fn open_watch(
    base: &str,
    query: &str,
    auth: &str,
) -> (Watch, u16, Vec<(String, String)>) {
    let url = format!(
        "ws{}/api/v1/watch?{query}",
        base.strip_prefix("http").unwrap()
    );
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("sec-websocket-protocol", PROTOCOL.parse().unwrap());
    request
        .headers_mut()
        .insert("authorization", auth.parse().unwrap());
    let (stream, response) = connect_async(request).await.unwrap();
    let status = response.status().as_u16();
    (stream, status, kept(response.headers()))
}

/// The next message of a watch: its JSON, or `{"close": code}`.
pub async fn next_frame(watch: &mut Watch) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), watch.next())
            .await
            .expect("no watch message within five seconds")
            .expect("watch ended without a close")
            .unwrap();
        match message {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Close(frame) => {
                return json!({"close": frame.map(|frame| u16::from(frame.code))})
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected watch message {other:?}"),
        }
    }
}

/// Read watch messages until `last` accepts one, and return every message
/// read. A close ends the read too.
pub async fn frames_until(watch: &mut Watch, last: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = next_frame(watch).await;
        let done = last(&frame) || frame.get("close").is_some();
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

/// A change to `id` at `version`.
pub fn change(kind: &'static str, id: Uuid, version: u64) -> impl Fn(&Value) -> bool {
    move |frame| {
        frame["type"] == kind
            && frame["subject"]["id"] == json!(id)
            && frame["resourceVersion"] == version
    }
}

pub fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn generate(kind: canaveral_domain::CredentialKind) -> String {
    kind.generate().unwrap()
}

/// The credentials and versions the scenario hands from one phase to the
/// next.
pub struct Actors {
    pub operator: String,
    pub engineer: String,
    pub key: String,
}

pub fn project_path() -> String {
    format!("/organisations/{ORGANISATION}/projects/{PROJECT}")
}

pub fn project_query() -> String {
    format!("scope=project&organisationId={ORGANISATION}&projectId={PROJECT}")
}

/// The service the scenario creates, as the API writes it.
pub fn service_spec() -> Value {
    use canaveral_domain::*;
    let image = ImageRef {
        id: Uuid::from_u128(0xa1_0022),
    };
    serde_json::to_value(PermanentSpec {
        schema_version: 1,
        name: "web".into(),
        workload: PermanentConfig::Service(ServiceSpec {
            architecture: "aarch64".into(),
            replicas: 1,
            containers: vec![ServiceContainer {
                name: "web".into(),
                image,
                resources: Resources {
                    cpu_millicores: 100,
                    ..Default::default()
                },
                ports: vec![ServicePort {
                    name: "http".into(),
                    port: 8080,
                }],
                health_check: None,
                restart_policy: RestartPolicy::Never,
                volumes: vec![],
                secrets: vec![],
                command: None,
                args: None,
            }],
        }),
    })
    .unwrap()
}

/// Setup, sign-in, the installation, two organisations, a second person, a
/// project with a member and a key, and the refusals on the way.
pub async fn accounts_and_tenancy(driver: &mut Driver, setup: &str) -> Actors {
    let redeemed = driver
        .send(
            step(
                "redeemOperatorSetup",
                "redeemSetup",
                Method::PUT,
                "/auth/setup",
            )
            .body(json!({
                "token": setup, "displayName": "Operator", "password": PASSWORD,
            })),
        )
        .await;
    assert_eq!(redeemed.status, 201, "{}", redeemed.name);
    let operator_account = redeemed.json()["id"].as_str().unwrap().to_owned();
    let signed_in = driver
        .send(
            step(
                "signInOperator",
                "signIn",
                Method::PUT,
                format!("/auth/sessions/{OPERATOR_SESSION}"),
            )
            .body(
                json!({"accountId": operator_account, "password": PASSWORD, "delivery": "bearer"}),
            ),
        )
        .await;
    assert_eq!(signed_in.status, 201, "{}", signed_in.name);
    let operator = bearer(signed_in.json()["token"].as_str().unwrap());

    let expect = |raw: &Raw, status: u16| {
        assert_eq!(
            raw.status,
            status,
            "{}: {}",
            raw.name,
            String::from_utf8_lossy(&raw.response_body)
        );
    };
    expect(
        driver
            .send(step("getMeUnauthenticated", "getMe", Method::GET, "/me"))
            .await,
        401,
    );
    expect(
        driver
            .send(step("getMe", "getMe", Method::GET, "/me").auth(&operator))
            .await,
        200,
    );
    let installation = driver
        .send(
            step(
                "getInstallation",
                "getInstallation",
                Method::GET,
                "/installation",
            )
            .auth(&operator),
        )
        .await;
    expect(installation, 200);
    let version = installation.json()["version"].as_u64().unwrap();
    let edit = |name: &str, version: Option<u64>, value: &str| {
        let step = step(name, "editInstallation", Method::PATCH, "/installation")
            .auth(&operator)
            .body(json!({"name": value}));
        match version {
            Some(version) => step.if_match(version),
            None => step,
        }
    };
    expect(
        driver
            .send(edit("editInstallation", Some(version), "First release"))
            .await,
        200,
    );
    expect(
        driver
            .send(edit("editInstallationStale", Some(version), "Stale edit"))
            .await,
        412,
    );
    expect(
        driver
            .send(edit(
                "editInstallationUnconditional",
                None,
                "Unconditional edit",
            ))
            .await,
        428,
    );
    expect(
        driver
            .send(step("listNodes", "listNodes", Method::GET, "/nodes").auth(&operator))
            .await,
        200,
    );
    expect(
        driver
            .send(
                step(
                    "getInstallationDiagnostics",
                    "getInstallationDiagnostics",
                    Method::GET,
                    "/installation/diagnostics",
                )
                .auth(&operator),
            )
            .await,
        200,
    );

    let organisation = |name: &str, id: Uuid, owner: Uuid, title: &str| {
        step(
            name,
            "createOrganisation",
            Method::PUT,
            format!("/organisations/{id}"),
        )
        .auth(&operator)
        .body(json!({"name": title, "firstOwnerId": owner, "setup": null}))
    };
    let created = driver
        .send(organisation(
            "createOrganisation",
            ORGANISATION,
            ORGANISATION_OWNER,
            "Example organisation",
        ))
        .await;
    expect(created, 201);
    let first = created.operation_id().unwrap().to_owned();
    expect(
        driver
            .send(
                organisation(
                    "createOrganisationRetry",
                    ORGANISATION,
                    ORGANISATION_OWNER,
                    "Example organisation",
                )
                .operation_id(&first),
            )
            .await,
        201,
    );
    expect(
        driver
            .send(organisation(
                "createOrganisationConflict",
                ORGANISATION,
                ORGANISATION_OWNER,
                "Example organisation",
            ))
            .await,
        409,
    );
    expect(
        driver
            .send(
                step(
                    "createOrganisationInvalid",
                    "createOrganisation",
                    Method::PUT,
                    format!("/organisations/{MISSING_ORGANISATION}"),
                )
                .auth(&operator)
                .body(json!({"name": "No owner"})),
            )
            .await,
        400,
    );
    expect(
        driver
            .send(organisation(
                "createForeignOrganisation",
                FOREIGN_ORGANISATION,
                FOREIGN_OWNER,
                "Foreign organisation",
            ))
            .await,
        201,
    );
    expect(
        driver
            .send(
                step(
                    "listOrganisations",
                    "listOrganisations",
                    Method::GET,
                    "/organisations",
                )
                .auth(&operator),
            )
            .await,
        200,
    );

    // A second person, who is a member of only the first organisation.
    let engineer_setup = generate(canaveral_domain::CredentialKind::Setup);
    expect(
        driver
            .send(
                step(
                    "createOrganisationMember",
                    "createOrganisationMember",
                    Method::PUT,
                    format!("/organisations/{ORGANISATION}/members/{ENGINEER}"),
                )
                .auth(&operator)
                .body(json!({"role": "member", "setup": {"id": ENGINEER_SETUP, "token": engineer_setup}})),
            )
            .await,
        201,
    );
    let redeemed = driver
        .send(
            step(
                "redeemEngineerSetup",
                "redeemSetup",
                Method::PUT,
                "/auth/setup",
            )
            .body(json!({
                "token": engineer_setup, "displayName": "Engineer", "password": PASSWORD,
            })),
        )
        .await;
    expect(redeemed, 201);
    let engineer_account = redeemed.json()["id"].as_str().unwrap().to_owned();
    let signed_in = driver
        .send(
            step(
                "signInEngineer",
                "signIn",
                Method::PUT,
                format!("/auth/sessions/{ENGINEER_SESSION}"),
            )
            .body(
                json!({"accountId": engineer_account, "password": PASSWORD, "delivery": "bearer"}),
            ),
        )
        .await;
    expect(signed_in, 201);
    let engineer = bearer(signed_in.json()["token"].as_str().unwrap());
    // A foreign organisation and a missing one look the same.
    for (name, id) in [
        ("getForeignOrganisation", FOREIGN_ORGANISATION),
        ("getMissingOrganisation", MISSING_ORGANISATION),
    ] {
        expect(
            driver
                .send(
                    step(
                        name,
                        "getOrganisation",
                        Method::GET,
                        format!("/organisations/{id}"),
                    )
                    .auth(&engineer),
                )
                .await,
            404,
        );
    }

    // A project with the engineer as a member, and a key.
    expect(
        driver
            .send(
                step(
                    "createProject",
                    "createProject",
                    Method::PUT,
                    project_path(),
                )
                .auth(&operator)
                .body(json!({"name": "Web", "firstOwnerId": PROJECT_OWNER})),
            )
            .await,
        201,
    );
    expect(
        driver
            .send(
                step("editProject", "editProject", Method::PATCH, project_path())
                    .auth(&operator)
                    .if_match(1)
                    .body(json!({"name": "Web application"})),
            )
            .await,
        200,
    );
    expect(
        driver
            .send(
                step(
                    "createProjectMember",
                    "createProjectMember",
                    Method::PUT,
                    format!("{}/members/{PROJECT_ENGINEER}", project_path()),
                )
                .auth(&operator)
                .body(json!({"organisationMemberId": ENGINEER, "role": "member"})),
            )
            .await,
        201,
    );
    let key = generate(canaveral_domain::CredentialKind::ProjectKey);
    expect(
        driver
            .send(
                step(
                    "createProjectKey",
                    "createProjectKey",
                    Method::PUT,
                    format!("{}/keys/{KEY}", project_path()),
                )
                .auth(&operator)
                .body(json!({"name": "deploy", "actions": ["project:read", "permanent:write"], "token": key})),
            )
            .await,
        201,
    );
    Actors {
        operator,
        engineer,
        key: format!("ProjectKey {key}"),
    }
}

/// A permanent service created and patched, a stale patch, a missing
/// ephemeral request, the key deleted and the operator renamed.
pub async fn permanent_and_housekeeping(driver: &mut Driver, actors: &Actors) {
    let expect = |raw: &Raw, status: u16| {
        assert_eq!(
            raw.status,
            status,
            "{}: {}",
            raw.name,
            String::from_utf8_lossy(&raw.response_body)
        );
    };
    let service = format!("{}/services/{SERVICE}", project_path());
    expect(
        driver
            .send(
                step("createService", "createService", Method::PUT, &service)
                    .auth(&actors.operator)
                    .body(json!({"spec": service_spec()})),
            )
            .await,
        201,
    );
    let patch = |name: &str, replicas: u64| {
        step(name, "editService", Method::PATCH, &service)
            .auth(&actors.operator)
            .if_match(1)
            .body(json!({"spec": {"workload": {"config": {"replicas": replicas}}}}))
    };
    expect(driver.send(patch("editService", 2)).await, 200);
    expect(driver.send(patch("editServiceStale", 3)).await, 412);
    expect(
        driver
            .send(step("getService", "getService", Method::GET, &service).auth(&actors.operator))
            .await,
        200,
    );
    expect(
        driver
            .send(
                step(
                    "getMissingEphemeral",
                    "getEphemeral",
                    Method::GET,
                    format!("{}/ephemeral-requests/{MISSING_REQUEST}", project_path()),
                )
                .auth(&actors.key),
            )
            .await,
        404,
    );
    expect(
        driver
            .send(
                step(
                    "deleteProjectKey",
                    "deleteProjectKey",
                    Method::DELETE,
                    format!("{}/keys/{KEY}", project_path()),
                )
                .auth(&actors.operator)
                .if_match(1),
            )
            .await,
        204,
    );
    expect(
        driver
            .send(
                step("editMe", "editMe", Method::PATCH, "/me")
                    .auth(&actors.operator)
                    .if_match(1)
                    .body(json!({"displayName": "Installation operator"})),
            )
            .await,
        200,
    );
}

/// Wrong passwords until sign-in is rate limited.
pub async fn sign_in_rate_limit(driver: &mut Driver, account: &str) {
    let path = format!("/auth/sessions/{WRONG_SESSION}");
    for attempt in 1..=6 {
        let raw = driver
            .send(
                step(&format!("signInWrongPassword{attempt}"), "signIn", Method::PUT, &path)
                    .body(json!({"accountId": account, "password": "wrong password", "delivery": "bearer"})),
            )
            .await;
        let status = if attempt < 6 { 401 } else { 429 };
        assert_eq!(raw.status, status, "{}", raw.name);
    }
}

/// Turns recordings into corpus form. One normaliser serves one run, so a
/// value maps to the same placeholder wherever it appears.
#[derive(Default)]
pub struct Normaliser {
    ids: HashMap<Uuid, Uuid>,
    secrets: HashMap<String, String>,
    cursors: HashMap<String, String>,
}

impl Normaliser {
    pub fn exchanges(&mut self, raw: &[Raw]) -> Vec<Exchange> {
        raw.iter().map(|raw| self.exchange(raw)).collect()
    }

    pub fn exchange(&mut self, raw: &Raw) -> Exchange {
        let request_headers = raw
            .headers
            .iter()
            .filter(|(name, _)| REQUEST_HEADERS.contains(name))
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect();
        let request = Request {
            method: raw.method.as_str().to_owned(),
            path: self.path(&raw.path),
            query: raw.query.as_deref().map(|query| self.query(query)),
            headers: request_headers,
            body: raw.body.clone().map(|mut body| {
                self.value(None, &mut body);
                body
            }),
        };
        let headers = raw
            .response_headers
            .iter()
            .map(|(name, value)| (name.clone(), self.header(name, value)))
            .collect();
        let body = if raw.response_body.is_empty() {
            None
        } else {
            let mut body = serde_json::from_slice(&raw.response_body).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(&raw.response_body).into_owned())
            });
            self.value(None, &mut body);
            Some(body)
        };
        let frames = raw.frames.clone().map(|mut frames| {
            for frame in &mut frames {
                self.value(None, frame);
            }
            frames
        });
        Exchange {
            name: raw.name.clone(),
            operation_id: raw.operation.to_owned(),
            request,
            response: Response {
                status: raw.status,
                headers,
                body,
            },
            frames,
        }
    }

    /// Client-chosen IDs in this scenario are below 2^64 and stay; any other
    /// ID becomes the next placeholder.
    pub fn id(&mut self, id: Uuid) -> Uuid {
        if id.as_u128() >> 64 == 0 {
            return id;
        }
        let next = self.ids.len() as u128 + 1;
        *self.ids.entry(id).or_insert(Uuid::from_u128(
            0xffff_ffff_ffff_4fff_bfff_0000_0000_0000 | next,
        ))
    }

    fn secret(&mut self, value: &str) -> String {
        let next = self.secrets.len() + 1;
        self.secrets
            .entry(value.to_owned())
            .or_insert_with(|| format!("credential-{next}"))
            .clone()
    }

    fn cursor(&mut self, value: &str) -> String {
        let next = self.cursors.len() + 1;
        self.cursors
            .entry(value.to_owned())
            .or_insert_with(|| format!("cursor-{next}"))
            .clone()
    }

    fn path(&mut self, path: &str) -> String {
        path.split('/')
            .map(|segment| self.text(segment))
            .collect::<Vec<_>>()
            .join("/")
    }

    fn query(&mut self, query: &str) -> String {
        query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((key, value)) if CURSOR_KEYS.contains(&key) => {
                    format!("{key}={}", self.cursor(value))
                }
                Some((key, value)) => format!("{key}={}", self.text(value)),
                None => pair.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    fn header(&mut self, name: &str, value: &str) -> String {
        match name {
            "canaveral-logical-time" | "canaveral-expires-at" => TIME.to_string(),
            _ => self.text(value),
        }
    }

    /// A whole string that is an ID becomes a placeholder ID.
    fn text(&mut self, text: &str) -> String {
        match text.parse::<Uuid>() {
            Ok(id) if text.len() == 36 => self.id(id).to_string(),
            _ => text.to_owned(),
        }
    }

    fn value(&mut self, key: Option<&str>, value: &mut Value) {
        match value {
            Value::String(text) => {
                *text = match key {
                    Some(key) if SECRET_KEYS.contains(&key) => self.secret(text),
                    Some(key) if CURSOR_KEYS.contains(&key) => self.cursor(text),
                    // Which build answered.
                    Some("daemonVersion") => "daemon-version".into(),
                    _ => self.text(text),
                }
            }
            Value::Number(_) if key.is_some_and(clock_key) => *value = json!(TIME),
            // How long the daemon has run.
            Value::Number(_) if key == Some("uptimeSeconds") => *value = json!(0),
            Value::Array(items) => {
                for item in items {
                    self.value(None, item);
                }
            }
            Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    self.value(Some(key), field);
                }
            }
            _ => {}
        }
    }
}

/// A key whose number is a reading of the installation clock.
fn clock_key(key: &str) -> bool {
    key.ends_with("At") || key == "at" || key == "logicalTime"
}
