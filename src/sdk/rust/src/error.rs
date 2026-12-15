use crate::{backoff::retry_after_delay, ErrorCode, UncertainMutationError};
use serde_json::Value;
use std::{fmt, net::SocketAddr, sync::Arc, time::Duration};

/// Why a request or a stream failed.
#[derive(Clone, Debug)]
pub enum Error {
    /// The API refused the request. A refused mutation changed nothing.
    Api(Box<ApiError>),
    /// A mutation was sent and its outcome is unknown: it may have committed.
    UncertainMutation(Box<UncertainMutationError>),
    /// The response did not match the contract.
    InvalidResponse(InvalidResponseError),
    /// The response exceeds the client's `max_response_bytes`, or a target's
    /// image exceeds the display limit.
    ResponseTooLarge { limit: usize },
    /// An image did not match its manifest.
    IntegrityMismatch,
    /// The API closed the stream without a problem.
    Closed { code: Option<u16> },
    /// The request could not be sent or its response could not be read.
    Transport(TransportError),
    /// The SDK refused to send the request.
    InvalidRequest { reason: &'static str },
}

impl Error {
    /// The most recent problem that the API reported for this request.
    pub fn api_error(&self) -> Option<&ApiError> {
        match self {
            Self::Api(error) => Some(error),
            Self::UncertainMutation(error) => error.api_error.as_ref(),
            _ => None,
        }
    }

    /// The stable code of [`Error::api_error`].
    pub fn code(&self) -> Option<&ErrorCode> {
        self.api_error().map(|error| &error.problem.code)
    }

    /// Whether the same request can succeed later without any other change.
    pub fn is_transient(&self) -> bool {
        let passing = |status| matches!(status, 408 | 429 | 500..=599);
        match self {
            Self::Api(error) => passing(error.status),
            Self::InvalidResponse(error) => passing(error.status),
            Self::UncertainMutation(_) | Self::Closed { .. } | Self::Transport(_) => true,
            Self::ResponseTooLarge { .. }
            | Self::IntegrityMismatch
            | Self::InvalidRequest { .. } => false,
        }
    }

    /// The HTTP status of the latest response, if there was one.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::InvalidResponse(error) => Some(error.status),
            Self::UncertainMutation(error) => error.cause.status(),
            _ => self.api_error().map(|error| error.status),
        }
    }

    /// How long the API asked to wait before another attempt.
    pub fn retry_after(&self) -> Option<Duration> {
        retry_after_delay(self.retry_after_header())
    }

    /// The version that the resource has now, when the API reported it with
    /// the refusal of an outdated one.
    pub fn current_version(&self) -> Option<u64> {
        self.api_error()?.version
    }

    pub(crate) fn retry_after_header(&self) -> Option<&str> {
        match self {
            Self::InvalidResponse(error) => error.retry_after.as_deref(),
            _ => self.api_error()?.retry_after.as_deref(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(error) => error.fmt(out),
            Self::UncertainMutation(error) => error.fmt(out),
            Self::InvalidResponse(error) => error.fmt(out),
            Self::ResponseTooLarge { limit } => {
                write!(out, "the Canaveral API response exceeds {limit} bytes")
            }
            Self::IntegrityMismatch => out.write_str("the image does not match its manifest"),
            Self::Closed { code: Some(code) } => {
                write!(out, "the Canaveral API closed the stream with code {code}")
            }
            Self::Closed { code: None } => out.write_str("the Canaveral API closed the stream"),
            Self::Transport(error) => error.fmt(out),
            Self::InvalidRequest { reason } => out.write_str(reason),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UncertainMutation(error) => Some(error.as_ref()),
            Self::Transport(error) => error.source(),
            _ => None,
        }
    }
}

/// A refusal of the API, with what its response headers add.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApiError {
    pub status: u16,
    pub problem: Problem,
    /// The raw Retry-After header: seconds or an HTTP date.
    pub retry_after: Option<String>,
    /// The resource's current version, from the ETag. A failed precondition
    /// reports it.
    pub version: Option<u64>,
    /// The control leader to ask instead, with `control_leader_required`.
    pub leader: Option<SocketAddr>,
}

impl ApiError {
    /// A problem that arrived on a stream, where there are no headers.
    pub(crate) fn from_frame(problem: &Value) -> Option<Self> {
        Some(Self {
            status: problem["status"]
                .as_u64()
                .and_then(|status| status.try_into().ok())
                .unwrap_or(500),
            problem: Problem::parse(problem)?,
            retry_after: None,
            version: None,
            leader: None,
        })
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "Canaveral API: {} ({})",
            self.problem.code, self.status
        )
    }
}

impl std::error::Error for ApiError {}

/// The RFC 9457 body of a refusal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Problem {
    pub code: ErrorCode,
    pub title: Option<String>,
    /// JSON Pointer to the invalid field.
    pub field: Option<String>,
    /// Operator diagnostics for a control membership request.
    pub detail: Option<String>,
}

impl Problem {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let text = |name: &str| value[name].as_str().map(str::to_owned);
        Some(Self {
            code: value["code"].as_str()?.into(),
            title: text("title"),
            field: text("field"),
            detail: text("detail"),
        })
    }
}

/// A response that did not match the contract. An error status whose body is
/// not a problem, for example from a proxy, reports this too.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvalidResponseError {
    pub status: u16,
    /// The raw Retry-After header: seconds or an HTTP date.
    pub retry_after: Option<String>,
}

impl fmt::Display for InvalidResponseError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "the Canaveral API response with status {} did not match the contract",
            self.status
        )
    }
}

impl std::error::Error for InvalidResponseError {}

impl From<InvalidResponseError> for Error {
    fn from(error: InvalidResponseError) -> Self {
        Self::InvalidResponse(error)
    }
}

/// The connection failed or timed out.
#[derive(Clone, Debug)]
pub struct TransportError {
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
}

impl TransportError {
    pub(crate) fn new(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self {
            source: Some(Arc::new(source)),
        }
    }

    /// The connection ended early.
    pub(crate) fn ended() -> Self {
        Self { source: None }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("could not complete the request to the Canaveral API")
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

impl From<TransportError> for Error {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}
