//! The API contract this build serves, as `canaverald --openapi` prints it.
//!
//! The document is the generated `src/core/api/openapi.json`, embedded at build time,
//! so the probe reads no configuration, credentials or state and needs no
//! running daemon. See `docs/api-contract.md`.

/// The assembled OpenAPI document in JSON, byte for byte as generated.
pub const OPENAPI_JSON: &str = include_str!("../../../core/api/openapi.json");
