//! Capability sessions: one ordered channel per lease, its registry and
//! admission bounds, and the task that owns it until it closes.

use super::authority::{monitor, monitor_lifecycle, LeaseAuthority};
use super::dispatch::{run, Inputs};
use super::{
    lifecycle, network, ActiveProviders, CapabilityCaller, CapabilityResult, LifecycleAuthority,
    LifecycleOperation, LifecycleProvider, LocalCapabilityHop, CAPABILITY_QUEUE_DEPTH,
    MAX_CAPABILITY_ADVERTISEMENTS_PER_LEASE, MAX_CAPABILITY_SESSIONS,
    MAX_CAPABILITY_SESSIONS_PER_ORGANISATION,
};
use canaveral_capability::{Reply, Request};
use canaveral_domain::{ErrorCode, LeaseScope, Store, Verifier};
use std::collections::BTreeMap;
use std::future::pending;
use std::num::NonZeroU64;
use std::sync::{atomic::AtomicBool, Arc, Mutex};
use tokio::sync::{mpsc, oneshot, watch, Notify, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

pub(super) struct Pending {
    pub(super) dispatched: Option<Arc<AtomicBool>>,
    pub(super) managed_generation: Option<NonZeroU64>,
    pub(super) request: Request,
    pub(super) reply: oneshot::Sender<CapabilityResult<Reply>>,
    pub(super) queue_slot: OwnedSemaphorePermit,
}

pub(super) struct LifecycleCall {
    pub(super) operation: LifecycleOperation,
    pub(super) id: Uuid,
    pub(super) reply: oneshot::Sender<CapabilityResult<()>>,
    pub(super) queue_slot: OwnedSemaphorePermit,
}

#[derive(Clone)]
pub(super) enum SessionState {
    Connecting,
    Open(Arc<ActiveProviders>),
    Closed(ErrorCode),
}

#[derive(Clone)]
pub(super) struct Session {
    pub(super) channel: Uuid,
    pub(super) verifier: Verifier,
    pub(super) calls: mpsc::Sender<Pending>,
    pub(super) lifecycle: mpsc::Sender<LifecycleCall>,
    pub(super) queue_slots: Arc<Semaphore>,
    pub(super) network: network::Outbound,
    pub(super) display_progress: Arc<Notify>,
    pub(super) revoke: Arc<Notify>,
    pub(super) state: watch::Receiver<SessionState>,
}

impl Session {
    pub(super) fn reserve_call(&self) -> CapabilityResult<OwnedSemaphorePermit> {
        self.queue_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ErrorCode::CapabilityBusy)
    }

    pub(super) async fn ready(&mut self) -> CapabilityResult<Arc<ActiveProviders>> {
        let state = self
            .state
            .wait_for(|state| !matches!(state, SessionState::Connecting))
            .await
            .map_err(|_| ErrorCode::CapabilityChannelLost)?;
        match &*state {
            SessionState::Open(advertisement) => Ok(advertisement.clone()),
            SessionState::Closed(error) => Err(*error),
            SessionState::Connecting => Err(ErrorCode::Internal),
        }
    }

    pub(super) async fn failure(&mut self) -> ErrorCode {
        let state = self
            .state
            .wait_for(|state| matches!(state, SessionState::Closed(_)))
            .await;
        match state.as_deref() {
            Ok(SessionState::Closed(error)) => *error,
            _ => ErrorCode::CapabilityChannelLost,
        }
    }
}

pub(super) type Sessions = Arc<Mutex<BTreeMap<LeaseScope, Session>>>;

#[derive(Default)]
pub(super) struct AdvertisementAdmission(Mutex<BTreeMap<LeaseScope, usize>>);

impl AdvertisementAdmission {
    pub(super) fn take(&self, scope: LeaseScope) -> CapabilityResult<AdvertisementPermit<'_>> {
        let mut pending = self.0.lock().map_err(|_| ErrorCode::Internal)?;
        let count = pending.entry(scope).or_default();
        if *count >= MAX_CAPABILITY_ADVERTISEMENTS_PER_LEASE {
            return Err(ErrorCode::CapabilityBusy);
        }
        *count += 1;
        Ok(AdvertisementPermit {
            admission: self,
            scope,
        })
    }
}

pub(super) struct AdvertisementPermit<'a> {
    admission: &'a AdvertisementAdmission,
    scope: LeaseScope,
}

impl Drop for AdvertisementPermit<'_> {
    fn drop(&mut self) {
        use std::collections::btree_map::Entry;
        if let Ok(mut pending) = self.admission.0.lock() {
            if let Entry::Occupied(mut count) = pending.entry(self.scope) {
                if *count.get() == 1 {
                    count.remove();
                } else {
                    *count.get_mut() -= 1;
                }
            }
        }
    }
}

impl<S: Store + 'static> LocalCapabilityHop<S> {
    pub(super) fn session(
        &self,
        caller: CapabilityCaller,
        channel: Option<Uuid>,
    ) -> CapabilityResult<Session> {
        let mut sessions = self.sessions.lock().map_err(|_| ErrorCode::Internal)?;
        let scope = caller.target.scope;
        if let Some(session) = sessions.get(&scope) {
            if channel.is_none_or(|id| id == session.channel) {
                if session.verifier.matches(caller.verifier) {
                    return Ok(session.clone());
                }
                return Err(ErrorCode::CapabilityChannelLost);
            }
        }
        if channel.is_some() {
            return Err(ErrorCode::CapabilityChannelLost);
        }
        if sessions.len() >= MAX_CAPABILITY_SESSIONS
            || sessions
                .keys()
                .filter(|active| active.project.organisation_id == scope.project.organisation_id)
                .count()
                >= MAX_CAPABILITY_SESSIONS_PER_ORGANISATION
        {
            return Err(ErrorCode::CapabilityBusy);
        }

        let channel = Uuid::new_v4();
        let (calls, inbound) = mpsc::channel(CAPABILITY_QUEUE_DEPTH);
        let (lifecycle, lifecycle_calls) = mpsc::channel(CAPABILITY_QUEUE_DEPTH);
        let (network, opens, lane) = network::channels();
        let (status, state) = watch::channel(SessionState::Connecting);
        let display_progress = Arc::new(Notify::new());
        let revoke = Arc::new(Notify::new());
        let session = Session {
            channel,
            verifier: caller.verifier,
            calls,
            lifecycle,
            queue_slots: Arc::new(Semaphore::new(CAPABILITY_QUEUE_DEPTH)),
            network,
            display_progress: display_progress.clone(),
            revoke: revoke.clone(),
            state,
        };
        sessions.insert(scope, session.clone());
        let registry = self.sessions.clone();
        let store = self.store.clone();
        let connector = self.connector.clone();
        let clock = self.clock.clone();
        let changes = self.changes.subscribe();
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            // Keep the transport shutdown barrier until this task releases the store.
            let shutdown_guard = shutdown.clone();
            let (error, completed) = {
                let lifecycle = connector.lifecycle(caller.target);
                let bindings = connector.providers(caller.target);
                let fence = LeaseAuthority {
                    store: &*store,
                    clock: &clock,
                    caller,
                };
                let lifecycle_changes = changes.clone();
                let monitor = monitor(&*store, &clock, caller, changes, shutdown);
                tokio::pin!(monitor);
                let exit = tokio::select! {
                    biased;
                    error = &mut monitor => SessionExit::End(error),
                    () = revoke.notified() => SessionExit::End(ErrorCode::CapabilityChannelLost),
                    lifecycle = next_lifecycle(&fence, lifecycle.as_ref(), lifecycle_calls) => lifecycle,
                    error = run(
                        &fence,
                        channel,
                        &*connector,
                        &bindings,
                        lifecycle.as_deref(),
                        &status,
                        Inputs { calls: inbound, opens, network: lane, display_progress },
                    ) => SessionExit::End(error),
                };
                bindings.disconnected(caller.target, channel).await;
                match exit {
                    SessionExit::End(error) => (error, None),
                    SessionExit::Lifecycle(prepared, reply) => {
                        // The ordered agent driver and Network lane were dropped
                        // before any power effect can run.
                        status.send_replace(SessionState::Closed(ErrorCode::CapabilityChannelLost));
                        let result = tokio::select! {
                            biased;
                            error = &mut monitor => Err(error),
                            error = monitor_lifecycle(&fence, lifecycle_changes) => Err(error),
                            result = prepared.execute(&fence) => result,
                        };
                        (ErrorCode::CapabilityChannelLost, Some((reply, result)))
                    }
                }
            };
            if let Ok(mut sessions) = registry.lock() {
                sessions.remove(&scope);
            }
            drop(store);
            drop(shutdown_guard);
            status.send_replace(SessionState::Closed(error));
            if let Some((reply, result)) = completed {
                let _ = reply.send(result);
            }
            tracing::info!(lease_id = %scope.lease_id, %channel, code = error.code(), "capability session closed");
        });
        Ok(session)
    }
}

enum SessionExit {
    End(ErrorCode),
    Lifecycle(lifecycle::Prepared, oneshot::Sender<CapabilityResult<()>>),
}

async fn next_lifecycle(
    authority: &LeaseAuthority<'_, impl Store>,
    provider: Option<&Arc<LifecycleProvider>>,
    mut calls: mpsc::Receiver<LifecycleCall>,
) -> SessionExit {
    let Some(provider) = provider else {
        return pending().await;
    };
    while let Some(call) = calls.recv().await {
        let LifecycleCall {
            operation,
            id,
            reply,
            queue_slot,
        } = call;
        drop(queue_slot);
        if reply.is_closed() {
            continue;
        }
        let prepared = async {
            authority.check().await?;
            provider
                .prepare(authority.caller.target, id, operation)
                .await
        }
        .await;
        let result = match prepared {
            Ok(lifecycle::Admission::Apply(prepared)) => {
                return SessionExit::Lifecycle(prepared, reply);
            }
            Ok(lifecycle::Admission::Replay(result)) => result,
            Err(error) => Err(error),
        };
        let _ = reply.send(result);
    }
    pending().await
}
