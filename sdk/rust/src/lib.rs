#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod backoff;
mod capability;
mod client;
mod credentials;
mod error;
mod error_code;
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
pub use error::{ApiError, Error, InvalidResponseError, Problem, TransportError};
pub use error_code::ErrorCode;
pub use join::{compose_join_string, ControlAuthority, JoinMaterial, JoinStringError};
pub use mutation::{establishes_outcome, UncertainMutationError, UncertainReason};
pub use operations::{
    routes, GrantCandidateOptions, ListOptions, PlacementOptions, RemoveNodeOptions, Route,
    ServiceOptions, ServiceOutput,
};
pub use pages::{collect_pages, pages, Collected, Page};
pub use secret::Secret;
pub use stream::EventStream;
pub use url::Url;
pub use uuid::Uuid;
pub use watch::{WatchEvent, WatchKind, WatchMessage, WatchScope, WatchSubject};
