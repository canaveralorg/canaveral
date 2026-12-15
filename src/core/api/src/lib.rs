//! The server's wire types, generated from the assembled API contract, and
//! the validation the contract asks for.
//!
//! `generated/types.rs` holds one type per component schema of
//! `src/core/api/openapi.json`, written by `canaveral-api-gen`. Decode a request body
//! with [`from_value`] or [`from_str`]: they refuse unknown fields where the
//! contract does, and every bound, length, pattern and constant it states.
//! The daemon does not use this crate yet, and the SDK keeps its own tolerant
//! types. See `docs/api-contract.md`.
//!
//! [`OPERATIONS`] describes every operation of the contract (see
//! [`operation`]), and `generated/calls.rs` gives each one typed parameters,
//! request and response: `<Op>Params`, `<Op>Request` and `<Op>Response`. With
//! the `server` feature, [`server`] adds one handler trait per operation and
//! their registration.

#[cfg(all(doctest, feature = "server"))]
mod compile_fail;
pub mod operation;
#[cfg(feature = "server")]
pub mod server;
pub mod validate;

#[rustfmt::skip]
mod generated {
    pub mod calls;
    #[cfg(feature = "server")]
    pub mod handlers;
    pub mod operations;
    pub mod types;
}

pub use generated::calls::*;
pub use generated::types::*;
pub use operation::{operation, Operation, OperationId, OPERATIONS};
pub use validate::{Invalid, Validate};

use serde::de::DeserializeOwned;
use std::fmt;

/// Why a body is not a value of the contract.
#[derive(Debug)]
pub enum Error {
    /// The JSON does not have the shape of the type.
    Decode(serde_json::Error),
    /// The shape is right but a value breaks a constraint.
    Invalid(Invalid),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Decode(error) => write!(f, "{error}"),
            Error::Invalid(invalid) => write!(f, "{invalid}"),
        }
    }
}

impl std::error::Error for Error {}

/// Decodes and validates a JSON value.
pub fn from_value<T: DeserializeOwned + Validate>(value: serde_json::Value) -> Result<T, Error> {
    let decoded: T = serde_json::from_value(value).map_err(Error::Decode)?;
    decoded.validate().map_err(Error::Invalid)?;
    Ok(decoded)
}

/// Decodes and validates JSON text.
pub fn from_str<T: DeserializeOwned + Validate>(text: &str) -> Result<T, Error> {
    let decoded: T = serde_json::from_str(text).map_err(Error::Decode)?;
    decoded.validate().map_err(Error::Invalid)?;
    Ok(decoded)
}
