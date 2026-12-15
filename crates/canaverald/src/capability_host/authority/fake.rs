//! A scriptable target authority for tests. Each check answers with the
//! result scripted for it and counts its calls.

use super::TargetAuthority;
use crate::capability_host::{CapabilityFuture, CapabilityResult, TargetGrant};
use canaveral_domain::{
    BulkLeaseRefusal, ErrorCode, LeaseScope, LeaseTarget, NodeActor, Timestamp, Verifier,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

pub(crate) struct FakeTargetAuthority {
    /// The target a lease scope resolves to, or the refusal.
    pub(crate) authorise: Mutex<CapabilityResult<LeaseTarget>>,
    pub(crate) revalidate: Mutex<CapabilityResult<()>>,
    pub(crate) lifecycle: Mutex<CapabilityResult<()>>,
    pub(crate) clock: Mutex<CapabilityResult<()>>,
    pub(crate) bulk: Mutex<CapabilityResult<Result<Timestamp, BulkLeaseRefusal>>>,
    pub(crate) calls: AtomicUsize,
}

impl FakeTargetAuthority {
    /// An authority that admits `target` and keeps admitting it.
    pub(crate) fn admitting(target: LeaseTarget) -> Self {
        Self {
            authorise: Mutex::new(Ok(target)),
            revalidate: Mutex::new(Ok(())),
            lifecycle: Mutex::new(Ok(())),
            clock: Mutex::new(Ok(())),
            bulk: Mutex::new(Ok(Ok(1))),
            calls: AtomicUsize::new(0),
        }
    }

    /// An authority that refuses every check with `error`.
    pub(crate) fn refusing(error: ErrorCode) -> Self {
        Self {
            authorise: Mutex::new(Err(error)),
            revalidate: Mutex::new(Err(error)),
            lifecycle: Mutex::new(Err(error)),
            clock: Mutex::new(Err(error)),
            bulk: Mutex::new(Err(error)),
            calls: AtomicUsize::new(0),
        }
    }

    pub(crate) fn set_revalidate(&self, result: CapabilityResult<()>) {
        *self.revalidate.lock().unwrap() = result;
    }

    pub(crate) fn set_lifecycle(&self, result: CapabilityResult<()>) {
        *self.lifecycle.lock().unwrap() = result;
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn answer<T: Clone + Send + 'static>(
        &self,
        script: &Mutex<CapabilityResult<T>>,
    ) -> CapabilityFuture<'_, T> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = script
            .lock()
            .map_or(Err(ErrorCode::Internal), |r| r.clone());
        Box::pin(async move { result })
    }
}

impl TargetAuthority for FakeTargetAuthority {
    fn authorise(
        &self,
        scope: LeaseScope,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, TargetGrant> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = self
            .authorise
            .lock()
            .map_or(Err(ErrorCode::Internal), |r| *r)
            .and_then(|target| {
                if target.scope == scope {
                    Ok(TargetGrant::lease(target, verifier))
                } else {
                    Err(ErrorCode::NotFound)
                }
            });
        Box::pin(async move { result })
    }

    fn revalidate(&self, _grant: TargetGrant) -> CapabilityFuture<'_, ()> {
        self.answer(&self.revalidate)
    }

    fn check_lifecycle(&self, _grant: TargetGrant) -> CapabilityFuture<'_, ()> {
        self.answer(&self.lifecycle)
    }

    fn sample_clock(&self) -> CapabilityFuture<'_, ()> {
        self.answer(&self.clock)
    }

    fn check_bulk(
        &self,
        _control: NodeActor,
        _target: LeaseTarget,
        _verifier: Verifier,
    ) -> CapabilityFuture<'_, Result<Timestamp, BulkLeaseRefusal>> {
        self.answer(&self.bulk)
    }
}
