//! A local API that answers from the first-release exchange corpus,
//! `src/core/api/fixtures/exchanges/first-release.json`, which the daemon's HTTP tests
//! record. It matches each request to the first exchange not yet served with
//! the same method, path, query, Operation-Id and offered watch protocol, answers with the recorded
//! status, headers and body, and keeps every request it receives in the
//! corpus form, so a test can compare a client's wire traffic with the
//! daemon's. The SDK and CLI tests both include this file.
#![allow(dead_code)]

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
    Router,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::net::TcpListener;

/// The corpus, as the daemon recorded it.
pub const CORPUS: &str = include_str!("../../../../core/api/fixtures/exchanges/first-release.json");

/// Request headers that the corpus keeps.
const REQUEST_HEADERS: &[&str] = &[
    "operation-id",
    "if-match",
    "content-type",
    "origin",
    "sec-websocket-protocol",
];

pub fn corpus() -> &'static [Value] {
    static EXCHANGES: OnceLock<Vec<Value>> = OnceLock::new();
    EXCHANGES.get_or_init(|| serde_json::from_str(CORPUS).unwrap())
}

/// The exchange called `name`.
pub fn exchange(name: &str) -> &'static Value {
    corpus()
        .iter()
        .find(|exchange| exchange["name"] == name)
        .unwrap_or_else(|| panic!("no exchange {name} in the corpus"))
}

#[derive(Default)]
pub struct State {
    served: Mutex<Vec<bool>>,
    seen: Mutex<Vec<Value>>,
}

impl State {
    /// Record a request and return the exchange that answers it.
    pub fn take(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Option<&'static Value> {
        let path = uri.path().strip_prefix("/api/v1").unwrap_or(uri.path());
        let kept: serde_json::Map<String, Value> = REQUEST_HEADERS
            .iter()
            .filter_map(|name| {
                let value = headers.get(*name)?.to_str().ok()?;
                Some(((*name).to_owned(), json!(value)))
            })
            .collect();
        let body = (!body.is_empty()).then(|| {
            serde_json::from_slice(body).unwrap_or_else(|_| json!(String::from_utf8_lossy(body)))
        });
        let request = json!({
            "method": method.as_str(),
            "path": path,
            "query": uri.query(),
            "headers": kept,
            "body": body,
        });
        self.seen.lock().unwrap().push(request.clone());
        let mut served = self.served.lock().unwrap();
        if served.is_empty() {
            served.resize(corpus().len(), false);
        }
        let index = corpus().iter().enumerate().position(|(index, exchange)| {
            let recorded = &exchange["request"];
            !served[index]
                && ["method", "path", "query"]
                    .iter()
                    .all(|field| recorded[field] == request[field])
                && ["operation-id", "sec-websocket-protocol"]
                    .iter()
                    .all(|name| recorded["headers"][name] == request["headers"][name])
        })?;
        served[index] = true;
        Some(&corpus()[index])
    }

    /// Every request received so far, in the corpus form, and forget them.
    pub fn requests(&self) -> Vec<Value> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}

/// The recorded response of `exchange`.
pub fn respond(exchange: &Value) -> Response {
    let recorded = &exchange["response"];
    let mut response = Response::builder()
        .status(StatusCode::from_u16(recorded["status"].as_u64().unwrap() as u16).unwrap());
    for (name, value) in recorded["headers"].as_object().unwrap() {
        response = response.header(name, value.as_str().unwrap());
    }
    let body = match &recorded["body"] {
        Value::Null => Body::empty(),
        body => Body::from(serde_json::to_vec(body).unwrap()),
    };
    response.body(body).unwrap()
}

/// A request that no exchange answers.
fn unmatched() -> Response {
    Response::builder()
        .status(StatusCode::NOT_IMPLEMENTED)
        .header("content-type", "text/plain")
        .body(Body::from("no recorded exchange matches this request"))
        .unwrap()
}

pub struct Replay {
    /// `http://address`, without a path.
    pub origin: String,
    pub state: Arc<State>,
}

impl Replay {
    pub async fn start() -> Self {
        Self::start_with(|_| Router::new()).await
    }

    /// Serve `routes`, built with the shared state, before the corpus
    /// fallback: for example a WebSocket route for the watch.
    pub async fn start_with(routes: impl FnOnce(Arc<State>) -> Router) -> Self {
        let state = Arc::new(State::default());
        let fallback = {
            let state = Arc::clone(&state);
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                match state.take(&method, &uri, &headers, &body) {
                    Some(exchange) => respond(exchange),
                    None => unmatched(),
                }
            }
        };
        let router = routes(Arc::clone(&state)).fallback(fallback);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            origin: format!("http://{address}"),
            state,
        }
    }

    pub fn requests(&self) -> Vec<Value> {
        self.state.requests()
    }
}
