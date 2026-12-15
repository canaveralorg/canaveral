//! Typed handlers for the operations of the contract (feature `server`).
//!
//! Each operation has its own trait, generated into `generated/handlers.rs`,
//! for example [`GetInstallation`] with `get_installation`. A handler
//! implements the traits of its operations and is registered with
//! `register_<operation>`, or, for every operation of one owner at once,
//! with `register_<owner>` and the supertrait `<Owner>Api`. A missing
//! handler is a compile error at registration, never a default method.
//!
//! Registration decodes the path, query and body of a [`RawRequest`] with
//! the strict rules of the wire types, validates them, and answers a value
//! the contract refuses with a 400 `invalid_request` problem whose `field` is
//! the JSON pointer of the value. It then calls the handler and encodes its
//! status and JSON body. Authorization, state transitions, streamed bodies
//! and WebSocket upgrades stay with the daemon, which adapts [`Registrar`] to
//! its router.

use std::any::Any;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};

pub use crate::generated::handlers::*;
use crate::operation::{Operation, ParamKind};
use crate::{ErrorCode, Problem, Validate};

/// Request metadata a handler may read. Authorization stays with the
/// daemon, which can pass what it decided in `state`.
#[derive(Clone)]
pub struct Context {
    pub operation: &'static Operation,
    /// The `If-Match` header, when present.
    pub if_match: Option<String>,
    /// The `Operation-Id` header, when present.
    pub operation_id: Option<String>,
    /// Whatever the daemon attaches to the request.
    pub state: Option<Arc<dyn Any + Send + Sync>>,
}

impl Context {
    pub fn new(operation: &'static Operation) -> Self {
        Self {
            operation,
            if_match: None,
            operation_id: None,
            state: None,
        }
    }
}

/// A request as the router hands it over.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawRequest {
    /// Path parameters by name, already percent-decoded.
    pub path_params: BTreeMap<String, String>,
    /// Query parameters in order, already percent-decoded.
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A response for the router to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The future of one call.
pub type BoxedFuture = Pin<Box<dyn Future<Output = RawResponse> + Send>>;

/// One registered operation: decodes, calls the handler and encodes.
pub type BoxedCall = Arc<dyn Fn(Context, RawRequest) -> BoxedFuture + Send + Sync>;

/// Where registration puts each operation's call. The daemon adapts this to
/// its router.
pub trait Registrar {
    fn add(&mut self, operation: &'static Operation, call: BoxedCall);
}

/// A 400 `invalid_request` problem for the value at `pointer`.
pub fn invalid_request(pointer: &str, reason: impl Into<String>) -> Problem {
    Problem {
        code: ErrorCode::InvalidRequest,
        detail: Some(reason.into()),
        field: (!pointer.is_empty()).then(|| pointer.to_owned()),
        status: 400,
        title: "Invalid request".to_owned(),
        r#type: "urn:canaveral:problem:invalid_request".to_owned(),
    }
}

fn pointer(name: &str) -> String {
    format!("/{}", name.replace('~', "~0").replace('/', "~1"))
}

fn scalar(kind: ParamKind, name: &str, text: &str) -> Result<Value, Problem> {
    let refuse = |what: &str| invalid_request(&pointer(name), format!("expected {what}"));
    match kind {
        ParamKind::String => Ok(Value::String(text.to_owned())),
        ParamKind::Boolean => match text {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(refuse("true or false")),
        },
        ParamKind::Integer => {
            if let Ok(value) = text.parse::<u64>() {
                Ok(Value::Number(value.into()))
            } else if let Ok(value) = text.parse::<i64>() {
                Ok(Value::Number(value.into()))
            } else {
                Err(refuse("an integer"))
            }
        }
        ParamKind::Number => text
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| refuse("a number")),
        ParamKind::Array(item) => Ok(Value::Array(
            text.split(',')
                .filter(|part| !part.is_empty())
                .map(|part| scalar(*item, name, part))
                .collect::<Result<_, _>>()?,
        )),
    }
}

fn decoded<T: DeserializeOwned + Validate>(value: Value) -> Result<T, Problem> {
    crate::from_value(value).map_err(|error| match error {
        crate::Error::Decode(error) => invalid_request("", error.to_string()),
        crate::Error::Invalid(invalid) => invalid_request(&invalid.pointer, invalid.reason),
    })
}

/// The path and query parameters of `request`, as `operation` declares them.
/// An undeclared or repeated query parameter is refused.
pub fn params<T: DeserializeOwned + Validate>(
    operation: &Operation,
    request: &RawRequest,
) -> Result<T, Problem> {
    let mut object = Map::new();
    for name in operation.path_params {
        let value = request
            .path_params
            .get(*name)
            .ok_or_else(|| invalid_request(&pointer(name), "the path parameter is missing"))?;
        object.insert((*name).to_owned(), Value::String(value.clone()));
    }
    for (name, text) in &request.query {
        let declared = operation
            .query
            .iter()
            .find(|query| query.name == name)
            .ok_or_else(|| invalid_request(&pointer(name), "unknown query parameter"))?;
        if object.contains_key(name.as_str()) {
            return Err(invalid_request(&pointer(name), "repeated query parameter"));
        }
        object.insert(name.clone(), scalar(declared.kind, name, text)?);
    }
    decoded(Value::Object(object))
}

/// The JSON body of `request`.
pub fn body<T: DeserializeOwned + Validate>(request: &RawRequest) -> Result<T, Problem> {
    optional_body(request)?.ok_or_else(|| invalid_request("", "a request body is required"))
}

/// The JSON body of `request`, or `None` when it is empty.
pub fn optional_body<T: DeserializeOwned + Validate>(
    request: &RawRequest,
) -> Result<Option<T>, Problem> {
    if request.body.is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(&request.body)
        .map_err(|error| invalid_request("", error.to_string()))?;
    decoded(value).map(Some)
}

/// A success: `status` with its JSON body, if any.
pub fn success(status: u16, body: Result<Option<Vec<u8>>, serde_json::Error>) -> RawResponse {
    match body {
        Ok(Some(body)) => RawResponse {
            status,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body,
        },
        Ok(None) => RawResponse {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        },
        Err(_) => problem(Problem {
            code: ErrorCode::Internal,
            detail: None,
            field: None,
            status: 500,
            title: "Internal server error".to_owned(),
            r#type: "urn:canaveral:problem:internal".to_owned(),
        }),
    }
}

/// A problem response.
pub fn problem(problem: Problem) -> RawResponse {
    let status = u16::try_from(problem.status).unwrap_or(500);
    RawResponse {
        status,
        headers: vec![(
            "content-type".to_owned(),
            "application/problem+json".to_owned(),
        )],
        body: serde_json::to_vec(&problem).unwrap_or_default(),
    }
}
