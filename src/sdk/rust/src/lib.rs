// Only the macOS check of access control lists on stored credentials calls C.
#![deny(unsafe_code)]
#![doc = include_str!("../README.md")]

mod backoff;
#[path = "access/capability.rs"]
mod capability;
mod client;
#[path = "access/credentials.rs"]
mod credentials;
mod decode;
mod error;
mod error_code;
mod generated;
mod generated_support;
#[path = "cluster/join.rs"]
mod join;
mod mutation;
#[path = "networking/network.rs"]
mod network;
mod operations;
mod pages;
#[path = "access/secret.rs"]
mod secret;
#[cfg(all(unix, feature = "stored-credentials"))]
#[path = "access/stored/mod.rs"]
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
pub use client::{ApiOrigin, ApiResponse, Body, Call, CanaveralClient, ClientOptions, ConfigError};
pub use credentials::{
    generate_credential, setup_account_id, CredentialError, CredentialKind, Credentials,
};
pub use decode::Decoded;
pub use error::{ApiError, Error, InvalidResponseError, Problem, TransportError};
pub use error_code::ErrorCode;
pub use generated::options::*;
/// The wire types of the API, generated from its contract. See the SDK guide,
/// `src/sdk/rust/guide.md`.
pub use generated::types;
pub use join::{compose_join_string, ControlAuthority, JoinMaterial, JoinStringError};
pub use mutation::{
    establishes_outcome, refused_before_change, UncertainMutationError, UncertainReason,
};
pub use network::{NetworkListener, NetworkStream, MAX_FRAME_BYTES};
#[cfg(feature = "testing")]
#[doc(hidden)]
pub use operations::sample_id;
pub use operations::{routes, Route};
pub use pages::{collect_pages, pages, Collected, Page};
pub use secret::Secret;
pub use stream::EventStream;
pub use url::Url;
pub use uuid::Uuid;
pub use watch::{WatchEvent, WatchKind, WatchMessage, WatchScope, WatchSubject};
