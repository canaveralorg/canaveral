//! The stable error codes of the API. `generated/error_codes.rs` holds the
//! list, which `canaveral-sdk-codegen` writes from `ErrorCode` in
//! `src/core/api/openapi.yaml`, and `tests/contract.rs` compares it with the contract.

use std::fmt;

pub use crate::generated::error_codes::ErrorCode;

impl fmt::Display for ErrorCode {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}
