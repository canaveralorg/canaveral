#![cfg(unix)]
#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! HTTP control plane and local host supervision for Canaveral.

use canaveral_domain_access as access;
pub mod acme;
mod api;
mod auth;
mod capability_store;
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
#[path = "config/compose.rs"]
pub mod compose;
#[cfg(not(any(test, feature = "testing")))]
#[allow(dead_code, unreachable_pub)]
#[path = "config/compose.rs"]
mod compose;
pub mod compute;
#[doc(hidden)]
pub mod container_output;
pub mod control_features;
pub mod control_membership;
pub use control_membership::{ControlDomainEffect, ControlMembershipRequest, MembershipRefusal};
pub mod control_proof;
pub mod control_renewal;
mod cursor;
use access::remote as capability_channel;

mod diagnostics;
// This scheduler step has fixture ports until installed hosts can supply verified offers.
#[cfg(feature = "testing")]
pub mod ephemeral_scheduler;
#[cfg(not(feature = "testing"))]
#[allow(dead_code, unreachable_pub)]
mod ephemeral_scheduler;
mod host;
pub mod ingress;
mod limits;
pub mod openapi;
// The local reconciler and the workload driver it steps are public only to
// the integration tests, through the `testing` feature.
#[cfg(feature = "testing")]
pub mod reconcile;
#[cfg(not(feature = "testing"))]
#[allow(dead_code, unreachable_pub, unused_imports)]
mod reconcile;
// The Linux control host runs detached volume work through NodeIdentity.
// Only tests can drive individual storage steps directly.
#[cfg(feature = "testing")]
#[path = "config/storage.rs"]
pub mod storage_compose;
#[cfg(not(feature = "testing"))]
#[allow(dead_code, unreachable_pub, unused_imports)]
#[path = "config/storage.rs"]
mod storage_compose;
#[cfg(feature = "testing")]
pub mod storage_host;
#[cfg(not(feature = "testing"))]
#[allow(dead_code, unreachable_pub, unused_imports)]
mod storage_host;
#[doc(hidden)]
pub use storage_host::member as member_volumes;
mod transport;
mod watch;
#[cfg(feature = "testing")]
pub mod workload_host;
#[cfg(not(feature = "testing"))]
#[allow(dead_code, unreachable_pub, unused_imports)]
mod workload_host;

pub use access::{
    AgentConnection, CapabilityCall, CapabilityFuture, CapabilityHop, CapabilityProvider,
    CapabilityResult, DisplayImage, DisplayStream, FileTransferRoute, HostCapabilityProvider,
    LifecycleAttempt, LifecycleAuthority, LifecycleDriver, LifecycleObservation,
    LifecycleOperation, LifecyclePower, LifecycleProvider, LifecycleSequence, LifecycleStatus,
    NetworkEvent, NetworkHandle, NetworkOperation, ProviderBindings, RfbEndpoint, RfbProvider,
    RfbSocket, SshBinding, SshCredential, SshEndpoint, SshHostKey, SshKey, SshProjectSecret,
    SshProvider, SshSecretResolver, SshSocket, SshTransports, SshUnresolved, TargetAdvertisement,
    TargetConnector,
};
pub use api::{build, ApiConfig, ApiPorts, CapabilityPorts, HostnameTxtResolver, TxtLookup};

pub use diagnostics::{ControlSetReport, Diagnostics, UnconfirmedMember};
pub use host::{
    initialise, initialise_durable, initialise_durable_with_loss_policy, inventory, Bootstrap,
    LossBootstrap, NodeIdentity,
};
pub use limits::Limits;
pub use transport::{serve_ports, BoundListener, ListenConfig};
pub use watch::ChangeSignal;

use axum::{
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use canaveral_domain::{ErrorCode, Problem, StoreError, Timestamp};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug)]
pub(crate) struct ApiError(ErrorCode);

type ApiResult<T> = Result<T, ApiError>;

impl From<ErrorCode> for ApiError {
    fn from(code: ErrorCode) -> Self {
        Self(code)
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Corrupt => ErrorCode::Internal,
            StoreError::Unavailable => ErrorCode::Unavailable,
            StoreError::LossRetentionFull => ErrorCode::LossRetentionFull,
        }
        .into()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let detail = (self.0 == ErrorCode::ControlMembershipRequired).then(|| {
            "Remove the learner from the control set first. For a voter, change its role through a control-set transition.".into()
        });
        self.problem_response(detail)
    }
}

impl ApiError {
    fn with_detail(self, detail: String) -> Response {
        self.problem_response(Some(detail))
    }

    fn problem_response(self, detail: Option<String>) -> Response {
        #[derive(serde::Serialize)]
        struct Body {
            #[serde(flatten)]
            problem: Problem,
            #[serde(skip_serializing_if = "Option::is_none")]
            detail: Option<String>,
        }
        let problem = Problem::from(self.0);
        let status = StatusCode::from_u16(problem.status).expect("fixed error status");
        let mut response = (status, Json(Body { problem, detail })).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        match self.0 {
            ErrorCode::RateLimited | ErrorCode::LossRetentionFull => {
                headers.insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
            }
            ErrorCode::CapabilityBusy | ErrorCode::LeaseKeyClaimRaced => {
                headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            }
            ErrorCode::HostnameVerificationLimited => {
                headers.insert(
                    header::RETRY_AFTER,
                    HeaderValue::from(canaveral_domain::HOSTNAME_FAILED_PROOF_INTERVAL),
                );
            }
            _ => {}
        }
        response
    }
}

fn now() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
