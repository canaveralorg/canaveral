//! Lease authority: the committed-state checks that admit, revalidate and
//! revoke a capability caller, and the clock progress they depend on.

use super::{
    CapabilityFuture, CapabilityResult, LifecycleAuthority, TargetGrant, TargetKey,
    CAPABILITY_CONNECT_TIMEOUT, CAPABILITY_REVOCATION_POLL,
};
use crate::now;
use canaveral_domain::{
    Actor, BulkLeaseRefusal, ErrorCode, LeaseScope, LeaseTarget, NodeActor, Query, QueryKind,
    Store, Timestamp, Verifier, View,
};
use std::future::pending;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::sync::watch;
use tokio::time::{interval, timeout, Instant, MissedTickBehavior};

#[cfg(test)]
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
pub(crate) struct ClockProgress(Mutex<Option<(Timestamp, Observation, Option<Observation>)>>);

impl ClockProgress {
    pub(crate) async fn sample(&self, store: &impl Store) -> CapabilityResult<()> {
        let start = Observation::now();
        let value = timeout(CAPABILITY_CONNECT_TIMEOUT, async {
            if !store
                .ephemeral_clock_available()
                .await
                .map_err(|_| ErrorCode::Unavailable)?
            {
                return Err(ErrorCode::EphemeralClockUnavailable);
            }
            store
                .read(Query {
                    actor: Actor::Internal,
                    at: 0,
                    kind: QueryKind::Clock,
                })
                .await
                .map_err(|_| ErrorCode::Unavailable)?
        })
        .await
        .map_err(|_| ErrorCode::Unavailable)??;
        let View::Clock(at) = value.value else {
            return Err(ErrorCode::Internal);
        };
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

    pub(crate) async fn start<S: Store + 'static>(
        store: &Arc<S>,
        shutdown: Option<watch::Receiver<()>>,
    ) -> Arc<Self> {
        let clock = Arc::new(Self::default());
        let _ = clock.sample(&**store).await;
        let weak_clock = Arc::downgrade(&clock);
        let weak_store = Arc::downgrade(store);
        tokio::spawn(async move {
            let observe = async {
                loop {
                    tokio::time::sleep(CAPABILITY_REVOCATION_POLL).await;
                    let (Some(clock), Some(store)) = (weak_clock.upgrade(), weak_store.upgrade())
                    else {
                        break;
                    };
                    let _ = clock.sample(&*store).await;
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

pub(crate) fn check_local(local: Option<NodeActor>, target: LeaseTarget) -> CapabilityResult<()> {
    match local {
        Some(node) if node == target.node => Ok(()),
        Some(node) if node.node_id != target.node.node_id => Err(ErrorCode::CapabilityRemote),
        Some(_) | None => Err(ErrorCode::CapabilityUnavailable),
    }
}

/// The port every capability target check goes through: admission of a lease
/// proof, its revalidation, the lifecycle fence, the clock progress the
/// checks depend on, and the bulk-lease proof a control node relays.
pub(crate) trait TargetAuthority: Send + Sync {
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
pub(crate) struct StoreTargetAuthority<S> {
    store: Arc<S>,
    clock: Arc<ClockProgress>,
}

impl<S> StoreTargetAuthority<S> {
    pub(crate) fn new(store: Arc<S>, clock: Arc<ClockProgress>) -> Self {
        Self { store, clock }
    }
}

impl<S: Store> TargetAuthority for StoreTargetAuthority<S> {
    fn authorise(
        &self,
        scope: LeaseScope,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, TargetGrant> {
        Box::pin(async move {
            let kind = QueryKind::LeaseTarget { scope, verifier };
            let target = authorise_target(&*self.store, &self.clock, kind).await?;
            Ok(TargetGrant::lease(target, verifier))
        })
    }

    fn revalidate(&self, grant: TargetGrant) -> CapabilityFuture<'_, ()> {
        Box::pin(async move {
            let TargetKey::Lease(scope) = grant.key;
            let kind = QueryKind::LeaseTarget {
                scope,
                verifier: grant.verifier,
            };
            same_target(
                authorise_target(&*self.store, &self.clock, kind).await,
                grant,
            )
        })
    }

    fn check_lifecycle(&self, grant: TargetGrant) -> CapabilityFuture<'_, ()> {
        Box::pin(async move {
            let TargetKey::Lease(scope) = grant.key;
            let kind = QueryKind::LifecycleLeaseTarget {
                scope,
                verifier: grant.verifier,
            };
            same_target(
                authorise_target(&*self.store, &self.clock, kind).await,
                grant,
            )
        })
    }

    fn sample_clock(&self) -> CapabilityFuture<'_, ()> {
        Box::pin(self.clock.sample(&*self.store))
    }

    fn check_bulk(
        &self,
        control: NodeActor,
        target: LeaseTarget,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, Result<Timestamp, BulkLeaseRefusal>> {
        Box::pin(async move {
            self.clock.sample(&*self.store).await?;
            let reply = timeout(
                CAPABILITY_CONNECT_TIMEOUT,
                self.store.read(Query {
                    actor: Actor::Internal,
                    at: now(),
                    kind: QueryKind::BulkLease {
                        control,
                        target,
                        verifier,
                    },
                }),
            )
            .await
            .map_err(|_| ErrorCode::Unavailable)?
            .map_err(|_| ErrorCode::Unavailable)?
            .map_err(|_| ErrorCode::Unavailable)?;
            match reply.value {
                View::BulkLease(result) => Ok(result),
                _ => Err(ErrorCode::Unavailable),
            }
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

async fn authorise_target(
    store: &impl Store,
    clock: &ClockProgress,
    kind: QueryKind,
) -> CapabilityResult<LeaseTarget> {
    let result = timeout(CAPABILITY_CONNECT_TIMEOUT, async {
        let view = store
            .read(Query {
                actor: Actor::Internal,
                at: now(),
                kind,
            })
            .await
            .map_err(|_| ErrorCode::Unavailable)??;
        clock.sample(store).await?;
        let View::LeaseTarget(target) = view.value else {
            return Err(ErrorCode::Internal);
        };
        Ok(target)
    })
    .await;
    result.unwrap_or(Err(ErrorCode::Unavailable))
}

pub(crate) async fn monitor(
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
