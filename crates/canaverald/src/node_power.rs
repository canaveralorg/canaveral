//! Installed OS only. The daemon can connect to two fixed systemd sockets.
//! It cannot select a program, pass arguments, or request a forced shutdown.
use crate::{api::State, diagnostics, node_hardware, now, ApiResult, Diagnostics};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use canaveral_domain::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs, io,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ActionKind {
    Reboot,
    Shutdown,
}

impl ActionKind {
    fn socket(self) -> &'static str {
        match self {
            Self::Reboot => "reboot.sock",
            Self::Shutdown => "shutdown.sock",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    action: ActionKind,
    boot_id: Uuid,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    node_id: Uuid,
    operation_id: Uuid,
    action: ActionKind,
    boot_id: Uuid,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Stage {
    // Committed before admission. A crash here cannot have dispatched anything.
    Preparing,
    // A crash in this window has an unknown outcome. Never send it again.
    Dispatching,
    Dispatched,
    Failed,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Record {
    stage: Stage,
    receipt: Receipt,
    account: Uuid,
    incarnation: u64,
    drain_revision: u64,
}

pub struct NodePower {
    boot: Uuid,
    directory: PathBuf,
    sockets: PathBuf,
    pub(crate) membership: tokio::sync::Mutex<()>,
    last: tokio::sync::Mutex<Option<Record>>,
}

fn boot_id() -> Option<Uuid> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()?
        .trim()
        .parse()
        .ok()
}

impl NodePower {
    pub async fn installed(
        state: &Path,
        store: &impl Store,
        node: NodeActor,
    ) -> Result<Self, ErrorCode> {
        let boot = boot_id().ok_or(ErrorCode::CapabilityUnsupported)?;
        let power = Self::open(state, Path::new("/run/canaveral-power"), boot)
            .map_err(|_| ErrorCode::Internal)?;
        let last = *power.last.lock().await;
        // Never undo a pre-existing, newer or fenced maintenance hold.
        if let Some(record) = last.filter(|r| {
            (r.receipt.boot_id != boot || matches!(r.stage, Stage::Preparing | Stage::Failed))
                && r.receipt.node_id == node.node_id
                && r.incarnation == node.incarnation
        }) {
            release(store, node, record).await;
        }
        if let Some(mut pending) = last.filter(|r| matches!(r.stage, Stage::Preparing)) {
            pending.stage = Stage::Failed;
            power.persist(pending).map_err(|_| ErrorCode::Internal)?;
            *power.last.lock().await = Some(pending);
        }
        Ok(power)
    }

    fn open(state: &Path, sockets: &Path, boot: Uuid) -> io::Result<Self> {
        let directory = state.join("power");
        fs::create_dir_all(&directory)?;
        let last = match fs::File::open(directory.join("last")) {
            Ok(file) => Some(serde_json::from_reader(file).map_err(io::Error::other)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            membership: tokio::sync::Mutex::new(()),
            boot,
            directory,
            sockets: sockets.to_owned(),
            last: tokio::sync::Mutex::new(last),
        })
    }

    fn available(&self) -> bool {
        [ActionKind::Reboot, ActionKind::Shutdown]
            .iter()
            .all(|action| {
                fs::symlink_metadata(self.sockets.join(action.socket()))
                    .is_ok_and(|m| m.file_type().is_socket())
            })
    }

    fn persist(&self, record: Record) -> io::Result<()> {
        // Remember each admitted ID across boots, even after "last" advances.
        let mut file = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(&mut file, &record)?;
        file.as_file().sync_all()?;
        if matches!(record.stage, Stage::Preparing) {
            fs::hard_link(
                file.path(),
                self.directory.join(record.receipt.operation_id.to_string()),
            )?;
        }
        file.persist(self.directory.join("last"))?;
        fs::File::open(&self.directory)?.sync_all()?;
        fs::File::open(self.directory.parent().unwrap())?.sync_all()
    }

    fn replay(
        &self,
        last: Option<Record>,
        receipt: Receipt,
        account: Uuid,
    ) -> Result<bool, ErrorCode> {
        if let Some(record) = last {
            if record.receipt == receipt && record.account == account {
                return match record.stage {
                    Stage::Dispatched => Ok(true),
                    Stage::Failed => Err(ErrorCode::NodeNotActive),
                    _ => Err(ErrorCode::Unavailable),
                };
            }
            if record.receipt.boot_id == self.boot && !matches!(record.stage, Stage::Failed) {
                return Err(ErrorCode::OperationConflict);
            }
        }
        if receipt.boot_id != self.boot {
            return Err(ErrorCode::VersionConflict);
        }
        if self
            .directory
            .join(receipt.operation_id.to_string())
            .try_exists()
            .map_err(|_| ErrorCode::Internal)?
        {
            return Err(ErrorCode::OperationConflict);
        }
        Ok(false)
    }
}

async fn local_state(
    store: &impl Store,
    node: NodeActor,
) -> ApiResult<(Box<NodeCluster>, CapacityLedger)> {
    let read = |kind| {
        store.read(Query {
            actor: Actor::Internal,
            at: now(),
            kind,
        })
    };
    let View::Resource(Resource::Node(current)) = read(QueryKind::LocalNode {
        node_id: node.node_id,
    })
    .await??
    .value
    else {
        return Err(ErrorCode::Internal.into());
    };
    let View::CapacityLedger(ledger) = read(QueryKind::CapacityLedger { node }).await??.value
    else {
        return Err(ErrorCode::Internal.into());
    };
    if current.cluster.incarnation != node.incarnation
        || current.cluster.ledger_revision != ledger.revision
    {
        return Err(ErrorCode::VersionConflict.into());
    }
    Ok((current.cluster, ledger))
}

fn idle(cluster: &NodeCluster, ledger: &CapacityLedger) -> bool {
    cluster.state == NodeState::Active
        && !cluster.placement.fenced
        && ledger.reservations.is_empty()
        && ledger.volume_copies.is_empty()
}

fn may_restore(cluster: &NodeCluster, ledger: &CapacityLedger, revision: u64) -> bool {
    idle(cluster, ledger) && cluster.placement.draining && ledger.revision == revision
}

async fn release(store: &impl Store, node: NodeActor, record: Record) {
    let revision = record.drain_revision;
    let operation = record.receipt.operation_id;
    // During admission a racing operation may have acquired a different hold
    // at this same revision. Require our own committed receipt in that window.
    if matches!(record.stage, Stage::Preparing | Stage::Failed) {
        let Some(previous) = revision.checked_sub(1) else {
            return;
        };
        let command = drain_command(node, previous, true, operation);
        let query = Query {
            actor: command.actor,
            at: now(),
            kind: QueryKind::Replay(Box::new(command)),
        };
        let Ok(Ok(reply)) = store.read(query).await else {
            return;
        };
        match reply.value {
            View::Replay(Some(Outcome::V1(Applied::Rejected(_)))) => return,
            View::Replay(Some(_)) => {}
            _ => return,
        }
    }
    for attempt in 0..5 {
        match local_state(store, node).await {
            Ok((cluster, ledger)) if !may_restore(&cluster, &ledger, revision) => return,
            Ok(_)
                if set_drain(store, node, revision, false, operation)
                    .await
                    .is_ok() =>
            {
                return
            }
            _ => tokio::time::sleep(std::time::Duration::from_millis(100 << attempt)).await,
        }
    }
    tracing::warn!("power maintenance hold could not be released");
}

fn drain_command(node: NodeActor, revision: u64, draining: bool, operation_id: Uuid) -> CommandV2 {
    let mutation = Mutation::SetPlacementHold {
        node,
        expected_revision: revision,
        hold: PlacementHold {
            fenced: false,
            draining,
        },
    };
    let operation =
        crate::reconcile::operation_id(&("node_power", operation_id, node, revision, &mutation)).1;
    CommandV2 {
        actor: Actor::Node(node),
        at: now(),
        if_match: None,
        operation: Some(operation),
        mutation,
    }
}

async fn set_drain(
    store: &impl Store,
    node: NodeActor,
    revision: u64,
    draining: bool,
    operation_id: Uuid,
) -> ApiResult<()> {
    let command = drain_command(node, revision, draining, operation_id);
    let Outcome::V1(applied) = store.propose(Command::V2(command)).await?;
    if let Applied::Rejected(code) = applied {
        return Err(code.into());
    }
    Ok(())
}

fn target<S>(state: &State<S>, id: Uuid) -> ApiResult<&Diagnostics<S>> {
    state
        .diagnostics
        .as_ref()
        .filter(|d| d.node_id == id)
        .ok_or(ErrorCode::NotFound.into())
}

async fn readiness<S: Store>(
    state: &State<S>,
    actor: Actor,
    d: &Diagnostics<S>,
) -> ApiResult<Result<u64, &'static str>> {
    let Some(probe) = d.control_set else {
        return Ok(Err("control_set_unavailable"));
    };
    let report = probe(&state.store).await?;
    if report.pending.is_some()
        || !report.awaiting_confirmation.is_empty()
        || report.current.voter_sets != [std::collections::BTreeSet::from([d.node_id])]
        || report.progress.iter().any(|peer| peer.node_id != d.node_id)
    {
        return Ok(Err("clustered"));
    }
    let View::Page(page) = state
        .read(
            actor,
            QueryKind::List {
                collection: Collection::Nodes,
                after: None,
                limit: 2,
            },
        )
        .await?
        .value
    else {
        return Err(ErrorCode::Internal.into());
    };
    if page.next_after.is_some() || page.items.len() != 1 {
        return Ok(Err("clustered"));
    }
    let node = NodeActor {
        node_id: d.node_id,
        incarnation: d.incarnation,
    };
    let (cluster, ledger) = local_state(&*state.store, node).await?;
    if !d.host_enabled || !idle(&cluster, &ledger) || cluster.placement.draining {
        return Ok(Err("node_busy"));
    }
    Ok(Ok(ledger.revision))
}

pub(crate) async fn hardware<S: Store>(
    state: &State<S>,
    actor: Actor,
    id: Uuid,
) -> ApiResult<Response> {
    diagnostics::require_operator(state, actor, Action::ReadNode).await?;
    let d = target(state, id)?;
    let (boot, blocker, last) = if let Some(power) = &d.node_power {
        let record = *power.last.lock().await;
        let last = record
            .filter(|r| matches!(r.stage, Stage::Dispatched))
            .map(|r| r.receipt);
        let blocker = if record
            .is_some_and(|r| r.receipt.boot_id == power.boot && !matches!(r.stage, Stage::Failed))
        {
            Some("already_requested")
        } else if !power.available() {
            Some("power_service_unavailable")
        } else {
            readiness(state, actor, d)
                .await
                .unwrap_or(Err("status_unavailable"))
                .err()
        };
        (Some(power.boot), blocker, last)
    } else {
        (boot_id(), Some("unsupported"), None)
    };
    let hardware = tokio::task::spawn_blocking(node_hardware::snapshot)
        .await
        .map_err(|_| ErrorCode::Internal)?;
    Ok(Json(json!({
        "nodeId": id, "bootId": boot, "hardware": hardware,
        "powerAvailable": blocker.is_none(), "powerBlocker": blocker,
        "lastPowerOperation": last
    }))
    .into_response())
}

pub(crate) async fn request<S: Store + 'static>(
    state: Arc<State<S>>,
    actor: Actor,
    id: Uuid,
    operation_id: Uuid,
    body: Request,
) -> ApiResult<Response> {
    let receipt = Receipt {
        node_id: id,
        operation_id,
        action: body.action,
        boot_id: body.boot_id,
    };
    // A disconnected client must not cancel the durable guard or trigger a retry.
    tokio::spawn(async move {
        let d = target(&state, id)?;
        let power = d
            .node_power
            .as_ref()
            .ok_or(ErrorCode::CapabilityUnsupported)?;
        let _membership = power.membership.lock().await;
        let mut last = power.last.lock().await;
        let View::Me(me) = state.read(actor, QueryKind::Me).await?.value else {
            return Err(ErrorCode::NotFound.into());
        };
        if !me.account.operator {
            return Err(ErrorCode::NotFound.into());
        }
        if power.replay(*last, receipt, me.account.id)? {
            return Ok(());
        }
        if !power.available() {
            return Err(ErrorCode::CapabilityUnsupported.into());
        }
        let revision = readiness(&state, actor, d)
            .await?
            .map_err(|_| ErrorCode::NodeNotActive)?;
        let node = NodeActor {
            node_id: id,
            incarnation: d.incarnation,
        };
        let mut record = Record {
            stage: Stage::Preparing,
            receipt,
            account: me.account.id,
            incarnation: d.incarnation,
            drain_revision: revision.checked_add(1).ok_or(ErrorCode::Internal)?,
        };
        power.persist(record).map_err(|_| ErrorCode::Internal)?;
        *last = Some(record);
        let result = async {
            set_drain(&*state.store, node, revision, true, operation_id).await?;
            state.config.change_signal.notify();
            record.stage = Stage::Dispatching;
            power.persist(record).map_err(|_| ErrorCode::Internal)?;
            *last = Some(record);
            tokio::net::UnixStream::connect(power.sockets.join(receipt.action.socket()))
                .await
                .map_err(|_| ErrorCode::Unavailable)?;
            Ok::<(), crate::ApiError>(())
        }
        .await;
        if let Err(error) = result {
            // A rejected revision cannot have acquired the hold. A successful
            // drain is released only if its revision is still current.
            release(&*state.store, node, record).await;
            state.config.change_signal.notify();
            record.stage = Stage::Failed;
            power.persist(record).map_err(|_| ErrorCode::Internal)?;
            *last = Some(record);
            return Err(error);
        }
        record.stage = Stage::Dispatched;
        power.persist(record).map_err(|_| ErrorCode::Unavailable)?;
        *last = Some(record);
        Ok::<(), crate::ApiError>(())
    })
    .await
    .map_err(|_| ErrorCode::Internal)??;
    Ok((StatusCode::ACCEPTED, Json(receipt)).into_response())
}

#[cfg(test)]
mod tests;
