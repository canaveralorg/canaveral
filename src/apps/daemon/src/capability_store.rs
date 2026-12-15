//! The daemon's adapter for the committed state Access reads: each port call
//! is one internal store read.

use crate::access::{CapabilityFuture, CommittedState, LocalCluster, TargetCheck};
use crate::now;
use canaveral_domain::{
    Actor, BulkLeaseRefusal, ErrorCode, LeaseScope, LeaseTarget, NodeActor, Query, QueryKind,
    Store, Timestamp, Verifier, View,
};
use std::sync::Arc;

/// Committed state for Access, read from the daemon's store.
pub(crate) struct StoreState<S>(Arc<S>);

impl<S: Store + 'static> StoreState<S> {
    pub(crate) fn shared(store: Arc<S>) -> Arc<dyn CommittedState> {
        Arc::new(Self(store))
    }

    async fn read(&self, at: Timestamp, kind: QueryKind) -> Result<View, ErrorCode> {
        let reply = self
            .0
            .read(Query {
                actor: Actor::Internal,
                at,
                kind,
            })
            .await
            .map_err(|_| ErrorCode::Unavailable)??;
        Ok(reply.value)
    }
}

impl<S: Store + 'static> CommittedState for StoreState<S> {
    fn clock(&self) -> CapabilityFuture<'_, Timestamp> {
        Box::pin(async {
            if !self
                .0
                .ephemeral_clock_available()
                .await
                .map_err(|_| ErrorCode::Unavailable)?
            {
                return Err(ErrorCode::EphemeralClockUnavailable);
            }
            match self.read(0, QueryKind::Clock).await? {
                View::Clock(at) => Ok(at),
                _ => Err(ErrorCode::Internal),
            }
        })
    }

    fn lease_target(
        &self,
        scope: LeaseScope,
        verifier: Verifier,
        check: TargetCheck,
    ) -> CapabilityFuture<'_, LeaseTarget> {
        Box::pin(async move {
            let kind = match check {
                TargetCheck::Session => QueryKind::LeaseTarget { scope, verifier },
                TargetCheck::Lifecycle => QueryKind::LifecycleLeaseTarget { scope, verifier },
            };
            match self.read(now(), kind).await? {
                View::LeaseTarget(target) => Ok(target),
                _ => Err(ErrorCode::Internal),
            }
        })
    }

    fn bulk_lease(
        &self,
        control: NodeActor,
        target: LeaseTarget,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, Result<Timestamp, BulkLeaseRefusal>> {
        Box::pin(async move {
            let kind = QueryKind::BulkLease {
                control,
                target,
                verifier,
            };
            match self.read(now(), kind).await {
                Ok(View::BulkLease(result)) => Ok(result),
                _ => Err(ErrorCode::Unavailable),
            }
        })
    }

    fn local_cluster(&self) -> CapabilityFuture<'_, LocalCluster> {
        Box::pin(async {
            match self.read(now(), QueryKind::LocalCluster).await {
                Ok(View::LocalCluster {
                    installation_id,
                    nodes,
                }) => Ok(LocalCluster {
                    installation_id,
                    nodes,
                }),
                _ => Err(ErrorCode::Unavailable),
            }
        })
    }
}
