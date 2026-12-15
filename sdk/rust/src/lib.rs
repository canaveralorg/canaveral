// Only the macOS check of access control lists on stored credentials calls C.
#![deny(unsafe_code)]
#![doc = include_str!("../README.md")]

mod backoff;
mod capability;
mod client;
mod credentials;
mod decode;
mod error;
mod error_code;
mod generated;
mod generated_support;
mod join;
mod mutation;
mod operations;
mod pages;
mod secret;
#[cfg(all(unix, feature = "stored-credentials"))]
pub mod stored;
mod stream;
#[cfg(feature = "testing")]
pub mod testing;
mod transport;
mod watch;

pub use capability::{
    ByteRange, CapabilityCall, CapabilityConnection, CapabilitySession, CommandStatus,
    DisplayFrame, TerminalOutput,
};
pub use client::{ApiOrigin, ApiResponse, Call, CanaveralClient, ClientOptions, ConfigError};
pub use credentials::{
    generate_credential, setup_account_id, CredentialError, CredentialKind, Credentials,
};
pub use decode::Decoded;
pub use error::{ApiError, Error, InvalidResponseError, Problem, TransportError};
pub use error_code::ErrorCode;
pub use generated::options::*;
/// The wire types of the API, generated from its contract. See the SDK guide,
/// `docs/core/sdk.md`.
pub use generated::types;
pub use join::{compose_join_string, ControlAuthority, JoinMaterial, JoinStringError};
pub use mutation::{
    establishes_outcome, refused_before_change, UncertainMutationError, UncertainReason,
};
#[cfg(feature = "testing")]
#[doc(hidden)]
pub use operations::sample_id;
#[allow(deprecated)]
pub use operations::{
    routes, GrantCandidateOptions, PlacementOptions, Route, ServiceOptions, ServiceOutput,
};
pub use pages::{collect_pages, pages, Collected, Page};
pub use secret::Secret;
pub use stream::EventStream;
pub use url::Url;
pub use uuid::Uuid;
pub use watch::{WatchEvent, WatchKind, WatchMessage, WatchScope, WatchSubject};
