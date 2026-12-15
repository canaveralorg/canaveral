//! Lease authority: the committed-state checks that admit, revalidate and
//! revoke a capability caller, and the clock progress they depend on.

use super::{
    CapabilityFuture, CapabilityResult, LifecycleAuthority, TargetGrant, TargetKey,
    CAPABILITY_CONNECT_TIMEOUT, CAPABILITY_REVOCATION_POLL,
};
use canaveral_domain_cluster::Node;
use canaveral_domain_environment::{BulkLeaseRefusal, LeaseScope, LeaseTarget};
use canaveral_domain_foundation::{ErrorCode, NodeActor, Timestamp};
use canaveral_domain_identity::Verifier;
use std::future::pending;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::sync::watch;
use tokio::time::{interval, timeout, Instant, MissedTickBehavior};
use uuid::Uuid;

#[cfg(any(test, feature = "testing"))]
pub(crate) mod fake;

pub(super) const CLOCK_STALE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(super) struct Observation {
    pub(super) monotonic: Instant,
    pub(super) wall: SystemTime,
}

impl Observation {
    pub(super) fn now() -> Self {
        Self {
            monotonic: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn recent(self, previous: Self) -> bool {
        self.monotonic
            .checked_duration_since(previous.monotonic)
            .is_some_and(|age| age < CLOCK_STALE)
            && self
                .wall
                .duration_since(previous.wall)
                .is_ok_and(|age| age < CLOCK_STALE)
    }
}

#[derive(Default)]
/// Progress of the committed clock, sampled through [`CommittedState`]. Target
/// checks refuse while the clock has not advanced recently.
pub struct ClockProgress(Mutex<Option<(Timestamp, Observation, Option<Observation>)>>);

impl ClockProgress {
    pub(crate) async fn sample(&self, state: &dyn CommittedState) -> CapabilityResult<()> {
        let start = Observation::now();
        let at = timeout(CAPABILITY_CONNECT_TIMEOUT, state.clock())
            .await
            .map_err(|_| ErrorCode::Unavailable)??;
        self.record(at, start, Observation::now())
    }

    pub(super) fn record(
        &self,
        at: Timestamp,
        start: Observation,
        observed: Observation,
    ) -> CapabilityResult<()> {
        let mut state = self.0.lock().map_err(|_| ErrorCode::Internal)?;
        if state.is_none_or(|(_, previous, _)| start.monotonic >= previous.monotonic) {
            let advanced = state.and_then(|(old, previous, progress)| {
                if !start.recent(previous) || at < old {
                    None
                } else if at > old {
                    Some(start)
                } else {
                    progress
                }
            });
            *state = Some((at, start, advanced));
        }
        if state
            .and_then(|(_, _, progress)| progress)
            .is_some_and(|seen| observed.recent(seen))
        {
            Ok(())
        } else {
            Err(ErrorCode::EphemeralClockUnavailable)
        }
    }

    /// Sample the clock now and every revocation poll until `shutdown` or
    /// until the state and the progress are dropped.
    pub async fn start(
        state: &Arc<dyn CommittedState>,
        shutdown: Option<watch::Receiver<()>>,
    ) -> Arc<Self> {
        let clock = Arc::new(Self::default());
        let _ = clock.sample(&**state).await;
        let weak_clock = Arc::downgrade(&clock);
        let weak_state = Arc::downgrade(state);
        tokio::spawn(async move {
            let observe = async {
                loop {
                    tokio::time::sleep(CAPABILITY_REVOCATION_POLL).await;
                    let (Some(clock), Some(state)) = (weak_clock.upgrade(), weak_state.upgrade())
                    else {
                        break;
                    };
                    let _ = clock.sample(&*state).await;
                }
            };
            if let Some(mut shutdown) = shutdown {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => {}
                    () = observe => {}
                }
            } else {
                observe.await;
            }
        });
        clock
    }
}

/// Whether `target` runs on this node: `CapabilityRemote` for another node,
/// `CapabilityUnavailable` for another incarnation or no node at all.
pub fn check_local(local: Option<NodeActor>, target: LeaseTarget) -> CapabilityResult<()> {
    match local {
        Some(node) if node == target.node => Ok(()),
        Some(node) if node.node_id != target.node.node_id => Err(ErrorCode::CapabilityRemote),
        Some(_) | None => Err(ErrorCode::CapabilityUnavailable),
    }
}

/// Which lease check a committed target read serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetCheck {
    /// Admission and revalidation of a capability session.
    Session,
    /// The fence a lifecycle effect checks before and while it runs.
    Lifecycle,
}

/// This node's view of the cluster that the remote relay pins its TLS trust
/// to.
#[derive(Clone, Debug)]
pub struct LocalCluster {
    pub installation_id: Uuid,
    pub nodes: Vec<Node>,
}

/// The committed state Access reads. The daemon implements it over its store;
/// Access never sees the coordinator's queries or views.
pub trait CommittedState: Send + Sync {
    /// The committed clock. `EphemeralClockUnavailable` when this node cannot
    /// commit clock ticks, `Unavailable` when the store cannot answer, and
    /// `Internal` for an answer of the wrong shape.
    fn clock(&self) -> CapabilityFuture<'_, Timestamp>;

    /// The target a lease proof currently names. A refusal of the committed
    /// read passes through; an unanswered read is `Unavailable` and an answer
    /// of the wrong shape `Internal`.
    fn lease_target(
        &self,
        scope: LeaseScope,
        verifier: Verifier,
        check: TargetCheck,
    ) -> CapabilityFuture<'_, LeaseTarget>;

    /// The bulk-lease proof a control node relays for a host.
    fn bulk_lease(
        &self,
        control: NodeActor,
        target: LeaseTarget,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, Result<Timestamp, BulkLeaseRefusal>>;

    /// The committed cluster membership, with each node's TLS material.
    fn local_cluster(&self) -> CapabilityFuture<'_, LocalCluster>;
}

/// The port every capability target check goes through: admission of a lease
/// proof, its revalidation, the lifecycle fence, the clock progress the
/// checks depend on, and the bulk-lease proof a control node relays.
pub trait TargetAuthority: Send + Sync {
    fn authorise(&self, scope: LeaseScope, verifier: Verifier)
        -> CapabilityFuture<'_, TargetGrant>;

    /// Another target or a missing lease ends the grant.
    fn revalidate(&self, grant: TargetGrant) -> CapabilityFuture<'_, ()>;

    /// The fence a lifecycle effect checks before and while it runs.
    fn check_lifecycle(&self, grant: TargetGrant) -> CapabilityFuture<'_, ()>;

    fn sample_clock(&self) -> CapabilityFuture<'_, ()>;

    fn check_bulk(
        &self,
        control: NodeActor,
        target: LeaseTarget,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, Result<Timestamp, BulkLeaseRefusal>>;
}

/// The target authority backed by committed state.
pub(crate) struct CommittedTargetAuthority {
    state: Arc<dyn CommittedState>,
    clock: Arc<ClockProgress>,
}

impl CommittedTargetAuthority {
    pub(crate) fn new(state: Arc<dyn CommittedState>, clock: Arc<ClockProgress>) -> Self {
        Self { state, clock }
    }

    async fn check(
        &self,
        scope: LeaseScope,
        verifier: Verifier,
        check: TargetCheck,
    ) -> CapabilityResult<LeaseTarget> {
        let result = timeout(CAPABILITY_CONNECT_TIMEOUT, async {
            let target = self.state.lease_target(scope, verifier, check).await?;
            self.clock.sample(&*self.state).await?;
            Ok(target)
        })
        .await;
        result.unwrap_or(Err(ErrorCode::Unavailable))
    }
}

impl TargetAuthority for CommittedTargetAuthority {
    fn authorise(
        &self,
        scope: LeaseScope,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, TargetGrant> {
        Box::pin(async move {
            let target = self.check(scope, verifier, TargetCheck::Session).await?;
            Ok(TargetGrant::lease(target, verifier))
        })
    }

    fn revalidate(&self, grant: TargetGrant) -> CapabilityFuture<'_, ()> {
        Box::pin(async move {
            let TargetKey::Lease(scope) = grant.key;
            same_target(
                self.check(scope, grant.verifier, TargetCheck::Session)
                    .await,
                grant,
            )
        })
    }

    fn check_lifecycle(&self, grant: TargetGrant) -> CapabilityFuture<'_, ()> {
        Box::pin(async move {
            let TargetKey::Lease(scope) = grant.key;
            same_target(
                self.check(scope, grant.verifier, TargetCheck::Lifecycle)
                    .await,
                grant,
            )
        })
    }

    fn sample_clock(&self) -> CapabilityFuture<'_, ()> {
        Box::pin(self.clock.sample(&*self.state))
    }

    fn check_bulk(
        &self,
        control: NodeActor,
        target: LeaseTarget,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, Result<Timestamp, BulkLeaseRefusal>> {
        Box::pin(async move {
            self.clock.sample(&*self.state).await?;
            timeout(
                CAPABILITY_CONNECT_TIMEOUT,
                self.state.bulk_lease(control, target, verifier),
            )
            .await
            .map_err(|_| ErrorCode::Unavailable)?
            .map_err(|_| ErrorCode::Unavailable)
        })
    }
}

fn same_target(result: CapabilityResult<LeaseTarget>, grant: TargetGrant) -> CapabilityResult<()> {
    match result {
        Ok(target) if target == grant.target => Ok(()),
        Ok(_) | Err(ErrorCode::NotFound) => Err(ErrorCode::CapabilityLeaseEnded),
        Err(error) => Err(error),
    }
}

/// Revalidate `grant` on every change and every revocation poll; the error
/// that ends it, or `CapabilityChannelLost` at shutdown.
pub async fn monitor(
    authority: &dyn TargetAuthority,
    grant: TargetGrant,
    mut changes: watch::Receiver<()>,
    mut shutdown: Option<watch::Receiver<()>>,
) -> ErrorCode {
    let mut tick = interval(CAPABILITY_REVOCATION_POLL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = async {
                if let Some(shutdown) = &mut shutdown {
                    let _ = shutdown.changed().await;
                } else {
                    pending::<()>().await;
                }
            } => return ErrorCode::CapabilityChannelLost,
            _ = changes.changed() => {}
            _ = tick.tick() => {}
        }
        if let Err(error) = authority.revalidate(grant).await {
            return error;
        }
    }
}

/// The lifecycle fence of one session: its grant checked through the
/// session's target authority.
pub(super) struct LeaseAuthority<'a> {
    pub(super) authority: &'a dyn TargetAuthority,
    pub(super) caller: TargetGrant,
}

impl LifecycleAuthority for LeaseAuthority<'_> {
    fn check(&self) -> CapabilityFuture<'_, ()> {
        self.authority.check_lifecycle(self.caller)
    }
}

pub(super) async fn monitor_lifecycle(
    authority: &dyn LifecycleAuthority,
    mut changes: watch::Receiver<()>,
) -> ErrorCode {
    let mut tick = interval(CAPABILITY_REVOCATION_POLL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = changes.changed() => {}
            _ = tick.tick() => {}
        }
        if let Err(error) = authority.check().await {
            return error;
        }
    }
}
