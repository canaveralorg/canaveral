//! Lease authority: the committed-state checks that admit, revalidate and
//! revoke a capability caller, and the clock progress they depend on.

use super::{
    CapabilityCaller, CapabilityFuture, CapabilityResult, LifecycleAuthority,
    CAPABILITY_CONNECT_TIMEOUT, CAPABILITY_REVOCATION_POLL,
};
use crate::now;
use canaveral_domain::{
    Actor, ErrorCode, LeaseScope, LeaseTarget, NodeActor, Query, QueryKind, Store, Timestamp,
    Verifier, View,
};
use std::future::pending;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::sync::watch;
use tokio::time::{interval, timeout, Instant, MissedTickBehavior};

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

pub(crate) async fn authorise(
    store: &impl Store,
    clock: &ClockProgress,
    scope: LeaseScope,
    verifier: Verifier,
) -> CapabilityResult<LeaseTarget> {
    authorise_target(store, clock, QueryKind::LeaseTarget { scope, verifier }).await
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

pub(crate) async fn revalidate(
    store: &impl Store,
    clock: &ClockProgress,
    caller: CapabilityCaller,
) -> CapabilityResult<()> {
    match authorise(store, clock, caller.target.scope, caller.verifier).await {
        Ok(target) if target == caller.target => Ok(()),
        Ok(_) | Err(ErrorCode::NotFound) => Err(ErrorCode::CapabilityLeaseEnded),
        Err(error) => Err(error),
    }
}

pub(crate) async fn monitor(
    store: &impl Store,
    clock: &ClockProgress,
    caller: CapabilityCaller,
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
        if let Err(error) = revalidate(store, clock, caller).await {
            return error;
        }
    }
}

pub(super) struct LeaseAuthority<'a, S> {
    pub(super) store: &'a S,
    pub(super) clock: &'a ClockProgress,
    pub(super) caller: CapabilityCaller,
}

impl<S: Store> LifecycleAuthority for LeaseAuthority<'_, S> {
    fn check(&self) -> CapabilityFuture<'_, ()> {
        Box::pin(async move {
            let kind = QueryKind::LifecycleLeaseTarget {
                scope: self.caller.target.scope,
                verifier: self.caller.verifier,
            };
            match authorise_target(self.store, self.clock, kind).await {
                Ok(target) if target == self.caller.target => Ok(()),
                Ok(_) | Err(ErrorCode::NotFound) => Err(ErrorCode::CapabilityLeaseEnded),
                Err(error) => Err(error),
            }
        })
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
