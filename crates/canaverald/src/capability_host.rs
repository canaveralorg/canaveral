use crate::ChangeSignal;
use canaveral_capability::{self as contract, Advertisement, Reply, Request};
use canaveral_domain::{ErrorCode, LeaseTarget, NodeActor, Store};
use serde::{Deserialize, Serialize};
use std::future::{pending, Future};
use std::num::NonZeroU64;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};

mod authority;
mod dispatch;
mod grant;
mod session;
#[cfg(test)]
pub(crate) use authority::fake::FakeTargetAuthority;
pub(crate) use authority::{
    check_local, monitor, ClockProgress, StoreTargetAuthority, TargetAuthority,
};
pub use grant::{TargetGrant, TargetKey};
use session::{AdvertisementAdmission, LifecycleCall, Sessions};
// The test modules below reach these through `use super::*`, as they did
// before the split.
#[cfg(test)]
use {
    authority::{LeaseAuthority, Observation, CLOCK_STALE},
    canaveral_agent_protocol::{self as wire, Deadlines, Message, StreamBinding},
    canaveral_domain::{LeaseScope, Query, QueryKind, View},
    dispatch::{invoke_host_with_receipt, run, Inputs},
    session::{Pending, SessionState},
    std::sync::Mutex,
    tokio::sync::Semaphore,
    tokio::time::{timeout, Instant},
};

mod lifecycle;
mod network;
mod rfb;
mod ssh;
pub(crate) use rfb::MAX_FRAME_BYTES as DISPLAY_FRAME_BYTES;
pub use rfb::{DisplayStream, Frame as DisplayImage, RfbEndpoint, RfbProvider, RfbSocket};
pub use ssh::{
    SshBinding, SshCredential, SshEndpoint, SshHostKey, SshKey, SshProjectSecret, SshProvider,
    SshSecretResolver, SshSocket, SshTransports, SshUnresolved,
};
mod providers;
pub mod remote;
pub use lifecycle::{
    LifecycleAttempt, LifecycleAuthority, LifecycleDriver, LifecycleObservation,
    LifecycleOperation, LifecyclePower, LifecycleProvider, LifecycleSequence, LifecycleStatus,
};
pub use network::{NetworkEvent, NetworkHandle, NetworkOperation};
use providers::{ActiveProviders, Receipts, Route};
pub use providers::{CapabilityProvider, HostCapabilityProvider, ProviderBindings};
use uuid::Uuid;

pub const MAX_CAPABILITY_SESSIONS: usize = 32;
const MAX_CAPABILITY_SESSIONS_PER_ORGANISATION: usize = MAX_CAPABILITY_SESSIONS / 2;
const MAX_CAPABILITY_ADVERTISEMENTS_PER_LEASE: usize = 2;
pub const CAPABILITY_QUEUE_DEPTH: usize = 8;
pub const CAPABILITY_SESSION_IDLE: Duration = Duration::from_secs(300);
pub const CAPABILITY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const CAPABILITY_REVOCATION_POLL: Duration = Duration::from_secs(1);

pub type CapabilityResult<T> = Result<T, ErrorCode>;
pub type CapabilityFuture<'a, T> = Pin<Box<dyn Future<Output = CapabilityResult<T>> + Send + 'a>>;

/// One ordered connection. The target supervisor vouches for the agent incarnation.
pub struct AgentConnection {
    pub generation: NonZeroU64,
    pub reader: Box<dyn AsyncRead + Unpin + Send>,
    pub writer: Box<dyn AsyncWrite + Unpin + Send>,
}

pub trait TargetConnector: Send + Sync {
    fn connect(&self, target: LeaseTarget) -> CapabilityFuture<'_, AgentConnection>;

    /// The live private agent attachment for a platform-managed execution.
    /// The supervisor must provide an execution-private staging parent on
    /// the workspace filesystem before exposing this attachment.
    fn managed_agent_generation(&self, _target: LeaseTarget) -> Option<NonZeroU64> {
        None
    }

    fn providers(&self, _target: LeaseTarget) -> ProviderBindings {
        ProviderBindings::guest()
    }

    fn lifecycle(&self, _target: LeaseTarget) -> Option<Arc<LifecycleProvider>> {
        None
    }
}

pub(crate) struct RefusingConnector;

impl TargetConnector for RefusingConnector {
    fn connect(&self, _: LeaseTarget) -> CapabilityFuture<'_, AgentConnection> {
        Box::pin(async { Err(ErrorCode::CapabilityUnavailable) })
    }
}

/// The former name of [`TargetGrant`], kept for one release.
pub type CapabilityCaller = TargetGrant;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityCall {
    pub channel: Uuid,
    pub request: Request,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileTransferRoute {
    ManagedAgent,
    Ssh,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetAdvertisement {
    pub channel: Uuid,
    pub advertisement: Advertisement,
    #[serde(
        default,
        rename = "fileTransferRoute",
        skip_serializing_if = "Option::is_none"
    )]
    pub file_transfer_route: Option<FileTransferRoute>,
}

/// The control-to-host seam. Both calls carry a lease proof and the exact host incarnation.
/// Each exchange carries one bounded request and at most one bounded reply.
pub trait CapabilityHop: Send + Sync {
    fn open_network(
        &self,
        caller: TargetGrant,
        channel: Uuid,
        operation: NetworkOperation,
    ) -> CapabilityFuture<'_, NetworkHandle>;
    fn open_display(
        &self,
        _caller: TargetGrant,
        _channel: Uuid,
        _args: contract::DisplayFrames,
    ) -> CapabilityFuture<'_, DisplayStream> {
        Box::pin(async { Err(ErrorCode::CapabilityUnsupported) })
    }

    fn advertisement(&self, caller: TargetGrant) -> CapabilityFuture<'_, TargetAdvertisement>;
    fn invoke(&self, caller: TargetGrant, call: CapabilityCall) -> CapabilityFuture<'_, Reply>;
    fn channel_end(&self, _caller: TargetGrant, _channel: Uuid) -> CapabilityFuture<'_, ()> {
        Box::pin(pending())
    }

    fn invoke_lifecycle(
        &self,
        _caller: TargetGrant,
        _channel: Uuid,
        _operation_id: Option<Uuid>,
        _operation: LifecycleOperation,
    ) -> CapabilityFuture<'_, ()> {
        Box::pin(async { Err(ErrorCode::CapabilityUnsupported) })
    }
}

pub struct LocalCapabilityHop<S> {
    pub(crate) store: Arc<S>,
    pub(crate) node: Option<NodeActor>,
    /// Every target check of this hop and its sessions goes through here.
    pub(crate) authority: Arc<dyn TargetAuthority>,
    pub(crate) connector: Arc<dyn TargetConnector>,
    pub(crate) changes: ChangeSignal,
    pub(crate) shutdown: Option<watch::Receiver<()>>,
    sessions: Sessions,
    advertisements: AdvertisementAdmission,
}

impl<S: Store + 'static> LocalCapabilityHop<S> {
    /// Start one session registry to share between the API and node listener.
    pub async fn start(
        store: Arc<S>,
        node: NodeActor,
        connector: Arc<dyn TargetConnector>,
        changes: ChangeSignal,
        shutdown: watch::Receiver<()>,
    ) -> Arc<Self> {
        let clock = ClockProgress::start(&store, Some(shutdown.clone())).await;
        Arc::new(Self::new(
            store,
            Some(node),
            clock,
            connector,
            changes,
            Some(shutdown),
        ))
    }

    pub(crate) fn new(
        store: Arc<S>,
        node: Option<NodeActor>,
        clock: Arc<ClockProgress>,
        connector: Arc<dyn TargetConnector>,
        changes: ChangeSignal,
        shutdown: Option<watch::Receiver<()>>,
    ) -> Self {
        let authority: Arc<dyn TargetAuthority> =
            Arc::new(StoreTargetAuthority::new(store.clone(), clock));
        Self {
            store,
            node,
            authority,
            connector,
            changes,
            shutdown,
            sessions: Arc::default(),
            advertisements: AdvertisementAdmission::default(),
        }
    }
}

impl<S: Store + 'static> CapabilityHop for LocalCapabilityHop<S> {
    fn open_network(
        &self,
        caller: TargetGrant,
        channel: Uuid,
        operation: NetworkOperation,
    ) -> CapabilityFuture<'_, NetworkHandle> {
        Box::pin(async move {
            self.check(caller).await?;
            let mut session = self.session(caller, Some(channel))?;
            use contract::Operation::{NetworkForward, NetworkTunnel};
            let providers = session.ready().await?;
            let bound = match operation {
                NetworkOperation::Tunnel { .. } => NetworkTunnel,
                NetworkOperation::Forward { .. } | NetworkOperation::Accept { .. } => {
                    NetworkForward
                }
            };
            match providers.provider(bound) {
                Some(CapabilityProvider::Guest) => session.network.open(operation),
                _ => Err(ErrorCode::CapabilityUnsupported),
            }
        })
    }

    fn open_display(
        &self,
        caller: TargetGrant,
        channel: Uuid,
        args: contract::DisplayFrames,
    ) -> CapabilityFuture<'_, DisplayStream> {
        Box::pin(async move {
            self.check(caller).await?;
            let mut session = self.session(caller, Some(channel))?;
            let active = session.ready().await?;
            let Some(CapabilityProvider::Host(provider)) =
                active.provider(contract::Operation::DisplayFrames)
            else {
                return Err(ErrorCode::CapabilityUnsupported);
            };
            let mut stream = provider.open_display(caller.target, channel, args).await?;
            self.check(caller).await?;
            stream.progress = Some(session.display_progress);
            Ok(stream)
        })
    }

    fn advertisement(&self, caller: TargetGrant) -> CapabilityFuture<'_, TargetAdvertisement> {
        Box::pin(async move {
            let _permit = self.advertisements.take(caller.key)?;
            self.check(caller).await?;
            let mut session = self.session(caller, None)?;
            let advertisement = session.ready().await?;
            let file_transfer_route =
                remote::local_route(self, caller.target, &advertisement).await;
            self.authority.revalidate(caller).await?;
            Ok(TargetAdvertisement {
                channel: session.channel,
                advertisement: advertisement.advertisement.clone(),
                file_transfer_route,
            })
        })
    }

    fn invoke(&self, caller: TargetGrant, call: CapabilityCall) -> CapabilityFuture<'_, Reply> {
        self.invoke_ordered(caller, call, None, None)
    }

    fn channel_end(&self, caller: TargetGrant, channel: Uuid) -> CapabilityFuture<'_, ()> {
        Box::pin(async move { Err(self.session(caller, Some(channel))?.failure().await) })
    }

    fn invoke_lifecycle(
        &self,
        caller: TargetGrant,
        channel: Uuid,
        operation_id: Option<Uuid>,
        operation: LifecycleOperation,
    ) -> CapabilityFuture<'_, ()> {
        Box::pin(async move {
            self.check(caller).await?;
            let mut session = self.session(caller, Some(channel))?;
            if !session.ready().await?.lifecycle {
                return Err(ErrorCode::CapabilityUnsupported);
            }
            let operation_id = operation_id
                .filter(|id| !id.is_nil())
                .ok_or(ErrorCode::InvalidRequest)?;
            let queue_slot = session.reserve_call()?;
            let (reply, result) = oneshot::channel();
            match session.lifecycle.try_send(LifecycleCall {
                operation,
                id: operation_id,
                reply,
                queue_slot,
            }) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => return Err(ErrorCode::CapabilityBusy),
                Err(mpsc::error::TrySendError::Closed(_)) => return Err(session.failure().await),
            }
            let result = match result.await {
                Ok(reply) => reply,
                Err(_) => return Err(session.failure().await),
            };
            self.check(caller).await?;
            result
        })
    }
}

pub(crate) fn contract_error(error: contract::Error) -> ErrorCode {
    use contract::Error::*;
    match error {
        CapabilityUnsupported => ErrorCode::CapabilityUnsupported,
        InvalidRequest => ErrorCode::InvalidRequest,
        InvalidPath => ErrorCode::CapabilityInvalidPath,
        NotFound => ErrorCode::CapabilityNotFound,
        PermissionDenied => ErrorCode::CapabilityPermissionDenied,
        Conflict => ErrorCode::CapabilityConflict,
        LimitExceeded => ErrorCode::CapabilityLimitExceeded,
        IntegrityMismatch => ErrorCode::CapabilityIntegrityMismatch,
        CursorExpired => ErrorCode::CursorExpired,
        Cancelled => ErrorCode::CapabilityCancelled,
        DeadlineExceeded => ErrorCode::CapabilityDeadlineExceeded,
        Io => ErrorCode::CapabilityIo,
        Unknown => ErrorCode::CapabilityChannelLost,
    }
}

#[cfg(test)]
#[path = "capability_host/heartbeat_tests.rs"]
mod heartbeat_tests;

#[cfg(test)]
#[path = "capability_host/lane_tests.rs"]
mod lane_tests;

#[cfg(test)]
#[path = "capability_host/target_tests.rs"]
mod target_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{CredentialKind, MemoryStore, ProjectScope};

    #[tokio::test]
    async fn one_channel_per_lease_and_session_admission_is_bounded() {
        let hop = LocalCapabilityHop::new(
            Arc::new(MemoryStore::default()),
            Some(NodeActor {
                node_id: Uuid::from_u128(1),
                incarnation: 1,
            }),
            Arc::default(),
            Arc::new(RefusingConnector),
            ChangeSignal::default(),
            None,
        );
        let kind = CredentialKind::LeaseKey;
        let verifier = kind.verifier(&kind.generate().unwrap()).unwrap();
        let caller = |org, id| {
            TargetGrant::lease(
                LeaseTarget {
                    scope: LeaseScope {
                        project: ProjectScope {
                            organisation_id: Uuid::from_u128(org),
                            project_id: Uuid::from_u128(id + 300),
                        },
                        request_id: Uuid::from_u128(id),
                        lease_id: Uuid::from_u128(id + 100),
                    },
                    node: NodeActor {
                        node_id: Uuid::from_u128(1),
                        incarnation: 1,
                    },
                },
                verifier,
            )
        };
        let mut session = hop.session(caller(2, 1), None).unwrap();
        let first = session.channel;
        assert_eq!(hop.session(caller(2, 1), None).unwrap().channel, first);
        assert!(matches!(
            hop.session(caller(2, 2), Some(first)),
            Err(ErrorCode::CapabilityChannelLost)
        ));
        for id in 2..=16 {
            hop.session(caller(2, id), None).unwrap();
        }
        assert!(matches!(
            hop.session(caller(2, 17), None),
            Err(ErrorCode::CapabilityBusy)
        ));
        for id in 1..=16 {
            hop.session(caller(3, id), None).unwrap();
        }
        assert!(matches!(
            hop.session(caller(4, 1), None),
            Err(ErrorCode::CapabilityBusy)
        ));
        // A completed session must leave the registry before its owner is notified.
        timeout(Duration::from_secs(2), session.failure())
            .await
            .unwrap();
        assert!(hop.session(caller(2, 17), None).is_ok());
    }
}
