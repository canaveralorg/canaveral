//! Registration decodes and validates a call's parameters and body, calls
//! the typed handler and encodes its answer (feature `server`).
#![cfg(feature = "server")]

use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};

use canaveral_api::server::{
    register_list_join_tokens, register_set_hostname_limits, BoxedCall, Context, ListJoinTokens,
    RawRequest, RawResponse, Registrar, SetHostnameLimits,
};
use canaveral_api::{
    operation, HostnameLimits, JoinTokenPage, ListJoinTokensParams, ListJoinTokensResponse,
    Operation, OperationId, Problem, SetHostnameLimitsParams, SetHostnameLimitsRequest,
    SetHostnameLimitsResponse,
};
use serde_json::{json, Value};

/// Records what registration adds.
#[derive(Default)]
struct Recorder(Vec<(&'static Operation, BoxedCall)>);

impl Registrar for Recorder {
    fn add(&mut self, operation: &'static Operation, call: BoxedCall) {
        self.0.push((operation, call));
    }
}

/// Runs a future that never waits.
fn ready<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    match future
        .as_mut()
        .poll(&mut TaskContext::from_waker(Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the stub handlers never wait"),
    }
}

/// Keeps the decoded values it was called with.
#[derive(Default)]
struct Stub {
    listed: Mutex<Vec<ListJoinTokensParams>>,
    limits: Mutex<Vec<(SetHostnameLimitsParams, SetHostnameLimitsRequest)>>,
}

impl ListJoinTokens for Stub {
    fn list_join_tokens(
        &self,
        _cx: &Context,
        params: ListJoinTokensParams,
    ) -> impl Future<Output = Result<ListJoinTokensResponse, Problem>> + Send {
        self.listed.lock().unwrap().push(params);
        async {
            Ok(ListJoinTokensResponse::Ok(JoinTokenPage {
                items: Vec::new(),
                next_cursor: None,
                watch_cursor: (),
            }))
        }
    }
}

impl SetHostnameLimits for Stub {
    fn set_hostname_limits(
        &self,
        _cx: &Context,
        params: SetHostnameLimitsParams,
        body: SetHostnameLimitsRequest,
    ) -> impl Future<Output = Result<SetHostnameLimitsResponse, Problem>> + Send {
        self.limits.lock().unwrap().push((params, body));
        async { Ok(SetHostnameLimitsResponse::NoContent) }
    }
}

fn call(registrar: &Recorder, id: OperationId, request: RawRequest) -> RawResponse {
    let (entry, call) = registrar
        .0
        .iter()
        .find(|(entry, _)| entry.id == id)
        .expect("the operation is registered");
    ready(call(Context::new(entry), request))
}

fn query(pairs: &[(&str, &str)]) -> RawRequest {
    RawRequest {
        query: pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        ..RawRequest::default()
    }
}

fn problem(response: &RawResponse) -> Value {
    assert_eq!(
        response.headers,
        [(
            "content-type".to_owned(),
            "application/problem+json".to_owned()
        )]
    );
    serde_json::from_slice(&response.body).unwrap()
}

#[test]
fn a_get_operation_decodes_its_query_and_encodes_its_success() {
    let stub = Arc::new(Stub::default());
    let mut registrar = Recorder::default();
    register_list_join_tokens(&mut registrar, Arc::clone(&stub));
    assert_eq!(registrar.0.len(), 1);
    assert!(std::ptr::eq(
        registrar.0[0].0,
        operation(OperationId::ListJoinTokens)
    ));

    let response = call(
        &registrar,
        OperationId::ListJoinTokens,
        query(&[("limit", "20")]),
    );
    assert_eq!(response.status, 200);
    assert_eq!(
        response.headers,
        [("content-type".to_owned(), "application/json".to_owned())]
    );
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(
        body,
        json!({"items": [], "nextCursor": null, "watchCursor": null})
    );
    let listed = stub.listed.lock().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].limit, Some(20));
    assert_eq!(listed[0].cursor, None);
}

#[test]
fn a_parameter_out_of_bounds_is_refused_with_its_pointer() {
    let stub = Arc::new(Stub::default());
    let mut registrar = Recorder::default();
    register_list_join_tokens(&mut registrar, Arc::clone(&stub));
    for (pairs, reason) in [
        (&[("limit", "201")][..], None),
        (&[("limit", "0")][..], None),
        (&[("limit", "many")][..], Some("integer")),
        (&[("unknown", "1")][..], Some("unknown")),
        (&[("limit", "1"), ("limit", "2")][..], Some("repeated")),
    ] {
        let response = call(&registrar, OperationId::ListJoinTokens, query(pairs));
        assert_eq!(response.status, 400, "{pairs:?}");
        let problem = problem(&response);
        assert_eq!(problem["code"], "invalid_request", "{pairs:?}");
        assert_eq!(problem["status"], 400);
        assert_eq!(problem["type"], "urn:canaveral:problem:invalid_request");
        let expected = format!("/{}", pairs[0].0);
        assert_eq!(problem["field"], expected.as_str(), "{pairs:?}");
        let detail = problem["detail"].as_str().unwrap();
        assert!(!detail.is_empty(), "{pairs:?}");
        if let Some(reason) = reason {
            assert!(detail.contains(reason), "{detail}");
        }
    }
    assert!(
        stub.listed.lock().unwrap().is_empty(),
        "a refused call never reaches the handler"
    );
}

#[test]
fn an_operation_with_a_body_decodes_it_and_refuses_a_value_out_of_bounds() {
    let stub = Arc::new(Stub::default());
    let mut registrar = Recorder::default();
    register_set_hostname_limits(&mut registrar, Arc::clone(&stub));
    let limits = json!({
        "projectHostnames": 16,
        "hostnameConnectionsPerNode": 256,
        "projectOrdersPerDay": 4,
        "installationOrdersPerDay": 20,
    });
    let body = |value: &Value| RawRequest {
        body: serde_json::to_vec(value).unwrap(),
        ..RawRequest::default()
    };

    let response = call(&registrar, OperationId::SetHostnameLimits, body(&limits));
    assert_eq!((response.status, response.body.len()), (204, 0));
    assert!(response.headers.is_empty());
    let calls = stub.limits.lock().unwrap();
    assert_eq!(
        calls[0].1,
        HostnameLimits {
            project_hostnames: 16,
            hostname_connections_per_node: 256,
            project_orders_per_day: 4,
            installation_orders_per_day: 20,
        }
    );
    drop(calls);

    let mut large = limits.clone();
    large["projectHostnames"] = json!(257);
    let response = call(&registrar, OperationId::SetHostnameLimits, body(&large));
    assert_eq!(response.status, 400);
    let refused = problem(&response);
    assert_eq!(refused["code"], "invalid_request");
    assert_eq!(refused["field"], "/projectHostnames");

    let mut unknown = limits.clone();
    unknown["extra"] = json!(1);
    let response = call(&registrar, OperationId::SetHostnameLimits, body(&unknown));
    assert_eq!(response.status, 400, "unknown fields are refused");

    let response = call(
        &registrar,
        OperationId::SetHostnameLimits,
        RawRequest::default(),
    );
    assert_eq!(response.status, 400, "the body is required");
    assert_eq!(stub.limits.lock().unwrap().len(), 1);
}
