//! Drive only the local copy of a combined control and volume host.

use super::local_storage_host;
use crate::{
    host::NodeIdentity,
    storage_host::{local::LocalVolumeDriver, StorageHost, StorageScan, StorageStep, VolumeHold},
    watch::ChangeSignal,
};
use canaveral_domain::{
    Actor, HostRole, NodeActor, NodeState, Query, QueryKind, Resource, Store, View,
};
use std::{
    fs::DirBuilder, io::ErrorKind, os::unix::fs::DirBuilderExt, path::Path, sync::Arc,
    time::Duration,
};
use tokio::{sync::watch, time::MissedTickBehavior};

// Engine journal bounds and the domain's per-volume ceiling. The project
// quota and the node's committed ledger still decide every reservation.
const LIMITS: canaveral_volume::Limits = canaveral_volume::Limits {
    max_volumes: 4096,
    max_receipts: 32768,
    max_logical_bytes: 1 << 40,
};

async fn enabled(store: &impl Store, actor: NodeActor) -> bool {
    let query = Query {
        actor: Actor::Internal,
        at: 0,
        kind: QueryKind::LocalNode {
            node_id: actor.node_id,
        },
    };
    let Ok(Ok(reply)) = store.read(query).await else {
        return false;
    };
    let View::Resource(Resource::Node(node)) = reply.value else {
        return false;
    };
    eligible(&node, actor)
}

pub(super) fn eligible(node: &canaveral_domain::Node, actor: NodeActor) -> bool {
    let cluster = &node.cluster;
    node.id == actor.node_id
        && cluster.incarnation == actor.incarnation
        && cluster.state == NodeState::Active
        && cluster.roles.control
        && cluster.roles.host.contains(&HostRole::Volume)
        && cluster.budgets.volume_bytes > 0
        && !cluster.placement.draining
        && !cluster.placement.fenced
}

pub(super) async fn scan(
    host: &mut StorageHost<LocalVolumeDriver>,
    store: &impl Store,
    changes: Option<&ChangeSignal>,
) -> bool {
    if !matches!(host.prepare(store).await, Ok(None)) {
        return false;
    }
    // Both cursors get a turn, even on a large installation. Never wrap
    // either cursor twice in a tick, or retry a fault in a tight loop.
    for allocation in [true, false] {
        for _ in 0..16 {
            let result = if allocation {
                host.allocate_next_local(store).await
            } else {
                host.step_next(store).await
            };
            match result {
                Ok(StorageScan::End) => break,
                Ok(StorageScan::Visited {
                    step: StorageStep::Allocated { .. } | StorageStep::Reported { .. },
                    ..
                }) => {
                    if let Some(changes) = changes {
                        changes.notify();
                    }
                }
                Ok(StorageScan::Visited {
                    step: StorageStep::Held(VolumeHold::Fault(_)),
                    ..
                })
                | Ok(StorageScan::Rejected(_))
                | Err(_) => return false,
                _ => {}
            }
        }
    }
    true
}

impl NodeIdentity {
    /// Serve detached storage until the control role stops. The caller
    /// holds the daemon's state-directory lock for this entire lifetime.
    #[doc(hidden)]
    pub async fn run_local_volumes(
        self,
        store: Arc<impl Store + 'static>,
        state: &Path,
        changes: Option<ChangeSignal>,
        mut stop: watch::Receiver<()>,
    ) {
        let node = self.actor();
        let mut ticks = tokio::time::interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut host = None;
        let mut failed = false;
        loop {
            let active = tokio::select! {
                biased;
                _ = stop.changed() => return,
                active = async {
                    ticks.tick().await;
                    enabled(&*store, node).await
                } => active,
            };
            if !active {
                host = None;
                failed = false;
                continue;
            }

            // File allocation, recovery and sync can block. Keep them off
            // the API/lease task. Join the one in-flight step on shutdown.
            let root = state.join("volumes");
            let store = Arc::clone(&store);
            let changes = changes.clone();
            let mut stopping = stop.clone();
            let runtime = tokio::runtime::Handle::current();
            let task = tokio::task::spawn_blocking(move || {
                let mut host = match host {
                    Some(host) => host,
                    None => {
                        let root = std::path::absolute(root).ok()?;
                        if let Err(error) = DirBuilder::new().mode(0o700).create(&root) {
                            if error.kind() != ErrorKind::AlreadyExists {
                                return None;
                            }
                        }
                        local_storage_host(node, root, LIMITS)
                    }
                };
                let ok = runtime.block_on(async {
                    tokio::select! {
                        biased;
                        _ = stopping.changed() => false,
                        ok = scan(&mut host, &*store, changes.as_ref()) => ok,
                    }
                });
                // A failed call marks the driver for recovery. Keep the
                // discovery cursors so one bad copy cannot starve the rest.
                Some((host, ok))
            });
            let result = task.await.unwrap_or_default();
            let held = !matches!(result, Some((_, true)));
            host = result.map(|(host, _)| host);
            if held && !failed && matches!(stop.has_changed(), Ok(false)) {
                tracing::warn!("local volume work is held, will retry");
            }
            failed = held;
        }
    }
}
