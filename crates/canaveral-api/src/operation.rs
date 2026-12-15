//! The shape of an operation of the contract. The table itself,
//! `OPERATIONS`, and `OperationId` are generated from the assembled contract
//! into `generated/operations.rs`; later code reads method, path,
//! authorization and domain binding from it instead of keeping its own lists.

use std::fmt;

pub use crate::generated::operations::{operation, OperationId, OPERATIONS};

/// The HTTP method of an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Method {
    Delete,
    Get,
    Head,
    Options,
    Patch,
    Post,
    Put,
    Trace,
}

impl Method {
    /// The method as HTTP writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Delete => "DELETE",
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
            Method::Patch => "PATCH",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Trace => "TRACE",
        }
    }
}

/// How a query value is written on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    String,
    Integer,
    Number,
    Boolean,
    /// Comma-separated values of the inner kind.
    Array(&'static ParamKind),
}

/// A query parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryParam {
    pub name: &'static str,
    /// The component schema, or the JSON type of an inline schema.
    pub schema: &'static str,
    pub kind: ParamKind,
    pub required: bool,
}

/// One `x-authorization` action: who may take it, and in which scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Action {
    pub name: &'static str,
    pub actors: &'static [&'static str],
    pub scope: &'static str,
}

/// A WebSocket close code and the error codes it carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub close_code: u16,
    pub codes: &'static [&'static str],
}

/// The `x-websocket-*` keys of an operation that upgrades.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebSocket {
    pub subprotocols: &'static [&'static str],
    pub message: Option<&'static str>,
    pub request: Option<&'static str>,
    pub response: Option<&'static str>,
    pub refusals: &'static [Refusal],
}

/// One `x-capability-results` entry: the result schema of a capability, or
/// of one step of a capability that takes several.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapabilityResult {
    pub capability: &'static str,
    pub step: Option<&'static str>,
    pub schema: &'static str,
}

/// One method on one path of the contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operation {
    pub id: OperationId,
    pub method: Method,
    /// The path as the contract writes it, with its parameter names.
    pub path: &'static str,
    /// The fragment that defines the path: `api/<owner>.yaml` gives
    /// `<owner>`, and the root document gives `root`.
    pub owner: &'static str,
    pub path_params: &'static [&'static str],
    pub query: &'static [QueryParam],
    /// The component schema of the JSON body, if the operation takes one.
    pub request_body: Option<&'static str>,
    /// The documented success statuses, ascending.
    pub success: &'static [u16],
    /// The documented problem statuses, ascending.
    pub problems: &'static [u16],
    /// Whether the operation takes `If-Match`.
    pub versioned: bool,
    /// Whether the operation takes an `Operation-Id` header.
    pub takes_operation_id: bool,
    /// The `x-authorization` actions, in contract order.
    pub actions: &'static [Action],
    /// The `x-domain-binding` text.
    pub binding: Option<&'static str>,
    pub websocket: Option<WebSocket>,
    pub capability_results: &'static [CapabilityResult],
}

impl Operation {
    /// The owner whose fragment defines the operation.
    pub fn owner(&self) -> &'static str {
        self.owner
    }
}

/// A name that is not an operationId of the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownOperation(pub String);

impl fmt::Display for UnknownOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} is not an operationId of the contract", self.0)
    }
}

impl std::error::Error for UnknownOperation {}
