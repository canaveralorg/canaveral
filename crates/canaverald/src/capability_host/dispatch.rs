//! Request dispatch: the checks a call passes before it is queued, and the
//! ordered loop that sends each call to the guest agent or a host provider.

use super::authority::{check_local, revalidate, LeaseAuthority};
use super::session::{Pending, SessionState};
use super::{
    contract, contract_error, network, ActiveProviders, CapabilityCall, CapabilityCaller,
    CapabilityFuture, CapabilityProvider, CapabilityResult, LifecycleAuthority, LifecycleProvider,
    LocalCapabilityHop, ProviderBindings, Receipts, TargetConnector, CAPABILITY_CONNECT_TIMEOUT,
    CAPABILITY_REVOCATION_POLL, CAPABILITY_SESSION_IDLE,
};
use canaveral_agent_protocol::{
    self as wire, Binding, Deadlines, DriverEvent, Message, NodeDriver, StreamBinding,
};
use canaveral_capability::{Reply, Request};
use canaveral_domain::{ErrorCode, LeaseTarget, Store};
use std::future::pending;
use std::num::NonZeroU64;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::time::{timeout, Instant};
use uuid::Uuid;

impl<S: Store + 'static> LocalCapabilityHop<S> {
    pub(super) fn invoke_ordered(
        &self,
        caller: CapabilityCaller,
        call: CapabilityCall,
        managed_generation: Option<NonZeroU64>,
        dispatched: Option<Arc<AtomicBool>>,
    ) -> CapabilityFuture<'_, Reply> {
        Box::pin(async move {
            self.check(caller).await?;
            let mut session = self.session(caller, Some(call.channel))?;
            let advertisement = session.ready().await?;
            if let Some(generation) = managed_generation {
                if advertisement.guest_generation != Some(generation)
                    || !advertisement.guest_transfer(call.request.operation)
                {
                    return Err(ErrorCode::CapabilityChannelLost);
                }
            }
            if advertisement.provider(call.request.operation).is_none() {
                return Ok(Reply::Error(contract::Error::CapabilityUnsupported));
            }
            if call.request.operation.capability() == contract::Capability::Network
                || call.request.operation == contract::Operation::DisplayFrames
            {
                return Err(ErrorCode::UpgradeRequired);
            }
            call.request.validate_arguments().map_err(contract_error)?;
            let queue_slot = session.reserve_call()?;
            let (reply, result) = oneshot::channel();
            match session.calls.try_send(Pending {
                dispatched,
                managed_generation,
                request: call.request,
                reply,
                queue_slot,
            }) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => return Err(ErrorCode::CapabilityBusy),
                Err(mpsc::error::TrySendError::Closed(_)) => return Err(session.failure().await),
            }
            let reply = match result.await {
                Ok(reply) => reply?,
                Err(_) => return Err(session.failure().await),
            };
            revalidate(&*self.store, &self.clock, caller).await?;
            Ok(reply)
        })
    }

    pub(super) async fn check(&self, caller: CapabilityCaller) -> CapabilityResult<()> {
        revalidate(&*self.store, &self.clock, caller).await?;
        check_local(self.node, caller.target)
    }
}

pub(super) struct Inputs {
    pub(super) calls: mpsc::Receiver<Pending>,
    pub(super) opens: mpsc::Receiver<network::Open>,
    pub(super) network: network::Lane,
    pub(super) display_progress: Arc<Notify>,
}

enum Work {
    Call(Pending),
    Network(network::Open),
}

impl Work {
    fn abandoned(&self) -> bool {
        match self {
            Self::Call(call) => call.reply.is_closed(),
            Self::Network(open) => open.abandoned(),
        }
    }

    fn fail(self, error: ErrorCode) {
        match self {
            Self::Call(call) => {
                let _ = call.reply.send(Err(error));
            }
            Self::Network(open) => open.fail(error),
        }
    }
}

pub(super) async fn run(
    authority: &LeaseAuthority<'_, impl Store>,
    channel: Uuid,
    connector: &dyn TargetConnector,
    bindings: &ProviderBindings,
    lifecycle: Option<&LifecycleProvider>,
    status: &watch::Sender<SessionState>,
    Inputs {
        mut calls,
        mut opens,
        mut network,
        display_progress,
    }: Inputs,
) -> ErrorCode {
    let caller = authority.caller;
    let store = authority.store;
    let clock = authority.clock;
    let mut host_idle = Instant::now() + CAPABILITY_SESSION_IDLE;
    let mut receipts = Receipts::default();
    let (mut driver, active, expected_generation) = loop {
        let expected = match lifecycle {
            Some(lifecycle) if bindings.uses_guest() => lifecycle.agent(caller.target).await,
            _ => None,
        };
        let connect = async {
            let connection = connector.connect(caller.target).await?;
            if expected.is_some_and(|generation| generation != connection.generation) {
                return Err(ErrorCode::CapabilityChannelLost);
            }
            let binding = Binding {
                target: caller.target.scope.lease_id,
                generation: connection.generation.get(),
                session: channel,
            };
            NodeDriver::connect(
                connection.reader,
                connection.writer,
                binding,
                vec![contract::VERSION],
                Deadlines::default(),
            )
            .await
            .map(|driver| (driver, connection.generation))
            .map_err(|_| ErrorCode::CapabilityChannelLost)
        };
        let connection = if bindings.uses_guest() && (lifecycle.is_none() || expected.is_some()) {
            timeout(CAPABILITY_CONNECT_TIMEOUT, connect)
                .await
                .unwrap_or(Err(ErrorCode::CapabilityChannelLost))
                .map(Some)
        } else {
            Ok(None)
        };
        let active = match bindings.clone().negotiate(
            caller.target,
            connection
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .map(|(driver, _)| driver.advertisement()),
            lifecycle.is_some(),
        ) {
            Ok(mut active) => {
                active.guest_generation = connection
                    .as_ref()
                    .ok()
                    .and_then(Option::as_ref)
                    .map(|(_, generation)| *generation);
                Arc::new(active)
            }
            Err(error) => return error,
        };
        if active.advertisement.operations.is_empty() {
            if let Err(error) = &connection {
                return *error;
            }
        }
        status.send_replace(SessionState::Open(active.clone()));
        if let Some((driver, _)) = connection.ok().flatten() {
            break (driver, active, expected);
        }
        let poll_guest = lifecycle.is_some() && bindings.uses_guest();
        let now = Instant::now();
        let refresh = now + CAPABILITY_REVOCATION_POLL;
        loop {
            let when = if poll_guest {
                refresh.min(host_idle)
            } else {
                host_idle
            };
            let call = tokio::select! {
                call = tokio::time::timeout_at(when, calls.recv()) => call,
                () = display_progress.notified() => {
                    host_idle = Instant::now() + CAPABILITY_SESSION_IDLE;
                    continue;
                }
            };
            match call {
                Err(_) if poll_guest && refresh < host_idle => break,
                Err(_) | Ok(None) => return ErrorCode::CapabilityChannelLost,
                Ok(Some(call)) => {
                    let Pending {
                        reply: owner,
                        request,
                        queue_slot,
                        ..
                    } = call;
                    drop(queue_slot);
                    if owner.is_closed() {
                        continue;
                    }
                    let reply = match authority.check().await {
                        Ok(()) => {
                            invoke_host_with_receipt(
                                &active,
                                &mut receipts,
                                caller.target,
                                channel,
                                request,
                            )
                            .await
                        }
                        Err(error) => Err(error),
                    };
                    if matches!(reply, Err(ErrorCode::CapabilityChannelLost)) {
                        return ErrorCode::CapabilityChannelLost;
                    }
                    let _ = owner.send(reply);
                    host_idle = Instant::now() + CAPABILITY_SESSION_IDLE;
                }
            }
        }
    };
    tracing::info!(lease_id = %caller.target.scope.lease_id, %channel, "capability session opened");
    let mut id = 0u64;
    let mut mutation_high_water = 0;
    loop {
        let Some(next) = id.checked_add(1) else {
            return ErrorCode::CapabilityChannelLost;
        };
        let mut waiting: Option<Work> = None;
        let idle = Instant::now();
        let mut replay = None;
        let mut guest_drift = false;
        let mut displayed = false;
        let event = loop {
            let outbound = async {
                loop {
                    if waiting.is_none() {
                        waiting = Some(tokio::select! {
                            Some(call) = calls.recv() => Work::Call(call),
                            Some(open) = opens.recv() => Work::Network(open),
                            () = display_progress.notified() => {
                                displayed = true;
                                return None;
                            }
                            else => pending().await,
                        });
                    }
                    let Some(work) = &waiting else {
                        return pending().await;
                    };
                    if work.abandoned() {
                        waiting = None;
                        continue;
                    }
                    if let Err(error) = revalidate(store, clock, caller).await {
                        if let Some(work) = waiting.take() {
                            work.fail(error);
                        }
                        continue;
                    }
                    if work.abandoned() {
                        waiting = None;
                        continue;
                    }
                    let is_guest = match work {
                        Work::Network(_) => true,
                        Work::Call(call) => matches!(
                            active.provider(call.request.operation),
                            Some(CapabilityProvider::Guest)
                        ),
                    };
                    if let Some(lifecycle) = lifecycle.filter(|_| is_guest) {
                        guest_drift = lifecycle.agent(caller.target).await != expected_generation;
                        if guest_drift {
                            return None;
                        }
                    }
                    let Work::Call(call) = work else { return None };
                    if call.managed_generation.is_some_and(|generation| {
                        connector.managed_agent_generation(caller.target) != Some(generation)
                    }) {
                        if let Some(work) = waiting.take() {
                            work.fail(ErrorCode::CapabilityChannelLost);
                        }
                        continue;
                    }
                    if active.has_host() {
                        replay = receipts.check(&call.request);
                        if replay.is_some() {
                            return None;
                        }
                    }
                    if matches!(
                        active.provider(call.request.operation),
                        Some(CapabilityProvider::Host(_))
                    ) {
                        return None;
                    }
                    // A partial write may already reach the guest.
                    if let Some(dispatched) = &call.dispatched {
                        dispatched.store(true, Ordering::Release);
                    }
                    return Some(
                        match reconnect_binding(&call.request, mutation_high_water) {
                            Some(binding) => Message::StreamOpen { id: next, binding },
                            None => Message::Request {
                                id: next,
                                request: call.request.clone(),
                            },
                        },
                    );
                }
            };
            match network.drive(&mut driver, outbound, Some(idle)).await {
                Ok(Some(DriverEvent::Received(Message::Pong { .. }))) => continue,
                event => break event,
            }
        };
        if displayed && matches!(event, Ok(None)) {
            continue;
        }
        if guest_drift {
            return ErrorCode::CapabilityChannelLost;
        }
        let Some(work) = waiting else {
            return ErrorCode::CapabilityChannelLost;
        };
        let Pending {
            reply: owner,
            request,
            queue_slot,
            ..
        } = match work {
            Work::Call(call) => call,
            Work::Network(open) => {
                if !matches!(event, Ok(None))
                    || network.open(&mut driver, next, open).await.is_err()
                {
                    return ErrorCode::CapabilityChannelLost;
                }
                id = next;
                continue;
            }
        };
        drop(queue_slot);
        if let Some(replay) = replay {
            if !matches!(event, Ok(None)) {
                return ErrorCode::CapabilityChannelLost;
            }
            let _ = owner.send(replay);
            continue;
        }
        let receipt_request = active.has_host().then(|| request.clone());
        if matches!(
            active.provider(request.operation),
            Some(CapabilityProvider::Host(_))
        ) {
            if !matches!(event, Ok(None)) {
                return ErrorCode::CapabilityChannelLost;
            }
            let host = invoke_host(&active, caller.target, channel, request);
            tokio::pin!(host);
            let mut completed = None;
            let result = loop {
                // Wake the driver normally when a host call finishes. Dropping
                // drive while it owns the reader would disconnect the guest.
                let wake = async {
                    completed = Some((&mut host).await);
                    None
                };
                match network.drive(&mut driver, wake, None).await {
                    Ok(None) => break completed.unwrap_or(Err(ErrorCode::Internal)),
                    Ok(Some(DriverEvent::Received(Message::Pong { .. }))) => {}
                    _ => return ErrorCode::CapabilityChannelLost,
                }
            };
            if matches!(result, Err(ErrorCode::CapabilityChannelLost)) {
                return ErrorCode::CapabilityChannelLost;
            }
            if let Some(request) = receipt_request {
                receipts.record(&request, &result, &active.advertisement.limits);
            }
            let _ = owner.send(result);
            continue;
        }
        let reconnect = reconnect_binding(&request, mutation_high_water).is_some();
        let mutation = request.mutation;
        match event {
            Ok(Some(DriverEvent::Sent)) => {
                id = next;
                if reconnect {
                    // The WebSocket may have gone away while the shared agent
                    // channel stayed up. Detach the PTY at its validated cursor.
                    match network.response(&mut driver).await {
                        Ok(Message::StreamReady { id: stream }) if stream == id => {}
                        Ok(Message::StreamAbort { id: stream, error }) if stream == id => {
                            let _ = owner.send(Ok(Reply::Error(error)));
                            continue;
                        }
                        _ => return ErrorCode::CapabilityChannelLost,
                    }
                    if driver
                        .send(Message::StreamAbort {
                            id,
                            error: contract::Error::Cancelled,
                        })
                        .await
                        .is_err()
                    {
                        return ErrorCode::CapabilityChannelLost;
                    }
                    mutation_high_water = mutation_high_water.max(request.mutation.unwrap_or(0));
                    if driver.send(Message::Request { id, request }).await.is_err() {
                        return ErrorCode::CapabilityChannelLost;
                    }
                } else if let Some(mutation) = mutation {
                    mutation_high_water = mutation_high_water.max(mutation);
                }
                match network.response(&mut driver).await {
                    Ok(Message::Reply {
                        id: reply_id,
                        reply,
                    }) if id == reply_id => {
                        let reply = Ok(reply);
                        if let Some(request) = receipt_request {
                            receipts.record(&request, &reply, &active.advertisement.limits);
                        }
                        let _ = owner.send(reply);
                    }
                    _ => return ErrorCode::CapabilityChannelLost,
                }
            }
            Ok(Some(DriverEvent::Refused(fault))) => {
                match refused_call(fault, reconnect.then_some(&request), &driver) {
                    Some(error) => {
                        let _ = owner.send(Err(error));
                    }
                    None => return ErrorCode::CapabilityChannelLost,
                }
            }
            _ => return ErrorCode::CapabilityChannelLost,
        }
    }
}

/// The driver refuses a frame before writing it, leaving the session as it
/// was. Answer the call when the refusal is about this call alone: its size,
/// the stream admission a terminal reconnect needs, or its terminal handle.
/// Any other refusal still ends the channel.
fn refused_call<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    fault: wire::Fault,
    reconnect: Option<&Request>,
    driver: &NodeDriver<R, W>,
) -> Option<ErrorCode> {
    match (fault, reconnect) {
        (wire::Fault::FrameSize, _) => Some(ErrorCode::PayloadTooLarge),
        (wire::Fault::Limit, Some(_)) if !driver.can_reserve_stream() => {
            Some(ErrorCode::CapabilityBusy)
        }
        (wire::Fault::Unexpected, Some(request))
            if request
                .args::<contract::TerminalRead>()
                .is_ok_and(|terminal| terminal.session == 0) =>
        {
            Some(ErrorCode::InvalidRequest)
        }
        _ => None,
    }
}

pub(super) async fn invoke_host_with_receipt(
    active: &ActiveProviders,
    receipts: &mut Receipts,
    target: LeaseTarget,
    channel: Uuid,
    request: Request,
) -> CapabilityResult<Reply> {
    if let Some(reply) = receipts.check(&request) {
        return reply;
    }
    let reply = invoke_host(active, target, channel, request.clone()).await;
    if !matches!(reply, Err(ErrorCode::CapabilityChannelLost)) {
        receipts.record(&request, &reply, &active.advertisement.limits);
    }
    reply
}

async fn invoke_host(
    active: &ActiveProviders,
    target: LeaseTarget,
    channel: Uuid,
    request: Request,
) -> CapabilityResult<Reply> {
    let Some(CapabilityProvider::Host(provider)) = active.provider(request.operation) else {
        return Err(ErrorCode::CapabilityUnsupported);
    };
    // Host providers answer under the contract version the session advertised.
    let contract = contract::ContractVersion::from_wire(active.advertisement.version)
        .ok_or(ErrorCode::CapabilityChannelLost)?;
    let validator = request.success_validator(contract);
    let reply = timeout(
        Deadlines::default().request,
        provider.invoke(target, channel, request),
    )
    .await
    // The provider future was dropped and may have an in-flight effect or handle.
    .map_err(|_| ErrorCode::CapabilityChannelLost)??;
    if serde_json::to_vec(&reply).map_or(true, |encoded| encoded.len() > wire::MAX_FRAME_BYTES) {
        return Err(ErrorCode::CapabilityChannelLost);
    }
    match &reply {
        Reply::Ok(value) if !validator(value) => Err(ErrorCode::CapabilityChannelLost),
        Reply::Unknown | Reply::Error(contract::Error::Unknown) => {
            Err(ErrorCode::CapabilityChannelLost)
        }
        _ => Ok(reply),
    }
}

fn reconnect_binding(request: &Request, high_water: u64) -> Option<StreamBinding> {
    if request.operation != contract::Operation::TerminalReconnect
        || request
            .mutation
            .is_none_or(|mutation| mutation <= high_water)
    {
        return None;
    }
    request
        .args()
        .ok()
        .map(|terminal| StreamBinding::Terminal { terminal })
}
