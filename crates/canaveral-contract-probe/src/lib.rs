//! A test-only operation that proves single-source generation.
//!
//! `api.yaml` declares one operation, `getContractProbe`. The build script
//! assembles it with the probe's own root, `root.yaml`, through the same
//! `canaveral-api-gen` library that writes the real contract, and this crate
//! includes the bindings: the operation table, typed calls and handler
//! traits. The bundle, `openapi.json`, is written beside them. The handler
//! below implements the generated trait, and [`router`] serves it through
//! the generated registration. No route, operation list or SDK method is written by hand,
//! so adding, changing or deleting the operation edits `api.yaml` and the
//! handler only.
//!
//! The generated code expects the module layout of `canaveral-api`: the
//! crate's own runtime modules, `operation` and `server`, are compiled here
//! against the probe's table, and its validation is shared. Nothing may depend
//! on this crate, and the real contract never holds its path.
//!
//! The handler traits cannot be bypassed:
//!
//! A handler with the generated signature registers.
//!
//! ```
//! use std::sync::Arc;
//! use canaveral_contract_probe::server::{
//!     register_get_contract_probe, Context, GetContractProbe, Registrar,
//! };
//! use canaveral_contract_probe::{GetContractProbeParams, GetContractProbeResponse, Problem};
//!
//! struct Handler;
//! impl GetContractProbe for Handler {
//!     async fn get_contract_probe(
//!         &self,
//!         cx: &Context,
//!         _params: GetContractProbeParams,
//!     ) -> Result<GetContractProbeResponse, Problem> {
//!         let _ = cx.operation;
//!         todo!()
//!     }
//! }
//! fn register(registrar: &mut impl Registrar) {
//!     register_get_contract_probe(registrar, Arc::new(Handler));
//! }
//! ```
//!
//! A type without the handler does not register: the operation has no
//! default method.
//!
//! ```compile_fail
//! use std::sync::Arc;
//! use canaveral_contract_probe::server::{register_get_contract_probe, Registrar};
//!
//! struct Handler;
//! fn register(registrar: &mut impl Registrar) {
//!     register_get_contract_probe(registrar, Arc::new(Handler));
//! }
//! ```
//!
//! A handler with a wrong signature does not implement the trait.
//!
//! ```compile_fail
//! use canaveral_contract_probe::server::{Context, GetContractProbe};
//! use canaveral_contract_probe::{GetContractProbeParams, GetContractProbeResponse, Problem};
//!
//! struct Handler;
//! impl GetContractProbe for Handler {
//!     async fn get_contract_probe(
//!         &self,
//!         _cx: &Context,
//!         _limit: u64,
//!     ) -> Result<GetContractProbeResponse, Problem> {
//!         todo!()
//!     }
//! }
//! ```
//!
//! A handler cannot reach the raw request: it gets the validated parameters,
//! and the context carries no query, header or body.
//!
//! ```compile_fail
//! use canaveral_contract_probe::server::{Context, GetContractProbe};
//! use canaveral_contract_probe::{GetContractProbeParams, GetContractProbeResponse, Problem};
//!
//! struct Handler;
//! impl GetContractProbe for Handler {
//!     async fn get_contract_probe(
//!         &self,
//!         cx: &Context,
//!         _params: GetContractProbeParams,
//!     ) -> Result<GetContractProbeResponse, Problem> {
//!         let _query = &cx.query;
//!         todo!()
//!     }
//! }
//! ```

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Query, RawPathParams};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::routing::{on, MethodFilter};
use axum::Router;

pub use canaveral_api::{from_value, validate, Error, Invalid, Validate};

#[path = "../../canaveral-api/src/operation.rs"]
pub mod operation;
#[path = "../../canaveral-api/src/server.rs"]
pub mod server;

#[allow(clippy::all, dead_code, unused_imports)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/generated.rs"));
}

pub use generated::calls::*;
pub use generated::types::*;
pub use operation::{operation, Operation, OperationId, OPERATIONS};

use server::{BoxedCall, Context, RawRequest, RawResponse, Registrar};

/// The probe's handler: it answers with the limit it was given.
pub struct Probe;

impl server::GetContractProbe for Probe {
    async fn get_contract_probe(
        &self,
        _cx: &Context,
        params: GetContractProbeParams,
    ) -> Result<GetContractProbeResponse, Problem> {
        let limit = params.limit.unwrap_or(1);
        Ok(GetContractProbeResponse::Ok(ContractProbe { limit }))
    }
}

/// Adapts the generated registration to an axum router: each operation's
/// method on its path template.
#[derive(Default)]
pub struct AxumRegistrar {
    router: Router,
}

impl AxumRegistrar {
    pub fn into_router(self) -> Router {
        self.router
    }
}

impl Registrar for AxumRegistrar {
    fn add(&mut self, operation: &'static Operation, call: BoxedCall) {
        let method = Method::from_bytes(operation.method.as_str().as_bytes())
            .expect("a contract method is an HTTP method");
        let filter = MethodFilter::try_from(method).expect("a contract method is routable");
        let handler = move |params: RawPathParams,
                            Query(query): Query<Vec<(String, String)>>,
                            headers: HeaderMap,
                            body: Bytes| {
            let call = Arc::clone(&call);
            async move {
                let request = RawRequest {
                    path_params: params
                        .iter()
                        .map(|(name, value)| (name.to_owned(), value.to_owned()))
                        .collect::<BTreeMap<_, _>>(),
                    query,
                    headers: headers
                        .iter()
                        .filter_map(|(name, value)| {
                            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                        })
                        .collect(),
                    body: body.to_vec(),
                };
                respond(call(Context::new(operation), request).await)
            }
        };
        self.router = std::mem::take(&mut self.router).route(operation.path, on(filter, handler));
    }
}

fn respond(raw: RawResponse) -> Response {
    let mut response = Response::new(Body::from(raw.body));
    *response.status_mut() =
        StatusCode::from_u16(raw.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in raw.headers {
        if let (Ok(name), Ok(value)) = (name.parse::<axum::http::HeaderName>(), value.parse()) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

/// The probe's API: [`Probe`] registered through the generated owner group.
pub fn router() -> Router {
    let mut registrar = AxumRegistrar::default();
    server::register_get_contract_probe(&mut registrar, Arc::new(Probe));
    registrar.into_router()
}
