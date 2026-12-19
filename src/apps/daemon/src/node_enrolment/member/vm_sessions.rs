use super::*;
use crate::node_enrolment::supervisor::sessions::{
    Client, ContinuationEvidence, Exact, Key, MeshReadBack, Operation as SessionOperation,
    Reply as SessionReply, Retirement, SessionView, Slot, State,
};
use canaveral_supervisor::{
    promise::{Signed, VerifiedRoster},
    renewal::{LeaseDuration, RefusalReason, Roster},
    Instant as BootInstant, Request as Challenge,
};
use futures_util::{
    stream::{self, FuturesUnordered},
    StreamExt, TryStreamExt,
};
use std::collections::{BTreeMap, BTreeSet};

const SCAN: Duration = Duration::from_secs(2);
const ATTESTATION_RETRY: Duration = Duration::from_secs(30);
const CONCURRENT_SESSIONS: usize = 8;

/// Renewal state for one running execution.
#[derive(Default)]
struct RenewalWorker {
    heartbeat: HeartbeatWorker,
    continuation_blocked: bool,
}

/// Inventory state for one execution.
#[derive(Default)]
struct InventoryWorker {
    reported_running: bool,
}

/// Executions an authenticated control definitively refused in placement.
/// The inventory sweep requests their stop, and the renewal sweep stops
/// asking for more time for them. Unavailable placement is not a refusal.
#[derive(Default)]
struct Withdrawn(std::sync::Mutex<BTreeMap<Slot, Exact>>);

impl Withdrawn {
    fn insert(&self, exact: Exact) {
        self.lock().insert(exact.key.slot(), exact);
    }

    fn contains(&self, exact: Exact) -> bool {
        self.lock().get(&exact.key.slot()) == Some(&exact)
    }

    /// Forget executions that a complete listing no longer reports.
    fn retain(&self, listed: &BTreeSet<Slot>) {
        self.lock().retain(|slot, _| listed.contains(slot));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<Slot, Exact>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct Host<'a> {
    state: &'a MemberState,
    key: &'a KeyPair,
    probe: &'a mesh::Probe,
    subject: SubjectId,
    supervisor: &'a Client,
    clock: Option<&'a BootClock>,
    promises: Option<VerifiedRoster<'a>>,
    attestations: &'a [Signed],
}

pub(in crate::node_enrolment) async fn drive(
    state: tokio::sync::watch::Receiver<MemberState>,
    key: &KeyPair,
    subject: SubjectId,
    probe: mesh::Probe,
) {
    drive_with(state, key, subject, probe, Client::installed).await;
}

pub(in crate::node_enrolment) async fn drive_with<F>(
    state: tokio::sync::watch::Receiver<MemberState>,
    key: &KeyPair,
    subject: SubjectId,
    probe: mesh::Probe,
    connect_supervisor: impl Fn() -> F,
) where
    F: std::future::Future<Output = Result<Client, Failure>> + Send,
{
    // Renewal and inventory run side by side. A placement read, offer page
    // or mesh probe that waits on unreachable controls must not hold back the
    // heartbeat that a reachable control can still answer, grant or refuse.
    let clock = BootClock::open();
    let withdrawn = Withdrawn::default();
    let drivers = Drivers {
        state: &state,
        key,
        subject,
        probe: &probe,
        clock: clock.as_ref(),
        withdrawn: &withdrawn,
    };
    tokio::join!(
        drivers.renewals(&connect_supervisor),
        drivers.inventory(&connect_supervisor),
    );
}

#[derive(Clone, Copy)]
struct Drivers<'a> {
    state: &'a tokio::sync::watch::Receiver<MemberState>,
    key: &'a KeyPair,
    subject: SubjectId,
    probe: &'a mesh::Probe,
    clock: Option<&'a BootClock>,
    withdrawn: &'a Withdrawn,
}

impl Drivers<'_> {
    fn host<'b>(
        &'b self,
        latest: &'b MemberState,
        supervisor: &'b Client,
        promises: Option<VerifiedRoster<'b>>,
        attestations: &'b [Signed],
    ) -> Host<'b> {
        Host {
            state: latest,
            key: self.key,
            probe: self.probe,
            subject: self.subject,
            supervisor,
            clock: self.clock,
            promises,
            attestations,
        }
    }

    /// Reports results, requests stops and pages offers. Its control reads
    /// can wait on every enrolment endpoint without delaying renewal.
    async fn inventory<F>(self, connect_supervisor: &impl Fn() -> F)
    where
        F: std::future::Future<Output = Result<Client, Failure>> + Send,
    {
        let mut scans = tokio::time::interval(SCAN);
        scans.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut supervisor = None;
        let mut cursor = None;
        let mut workers = BTreeMap::new();
        loop {
            scans.tick().await;
            if supervisor.is_none() {
                supervisor = connect_supervisor().await.ok();
            }
            let Some(client) = supervisor.as_ref() else {
                continue;
            };
            let latest = self.state.borrow().clone();
            let host = self.host(&latest, client, None, &[]);
            if host
                .reconcile_sessions(&mut workers, self.withdrawn)
                .await
                .is_err()
            {
                // A failed exchange says nothing about an operation's effect.
                // Re-negotiate, then start again with the durable inventory.
                supervisor = None;
                continue;
            }
            match host.offer_page(cursor).await {
                Ok(next) => cursor = next,
                Err(error) => tracing::debug!(?error, "VM offer scan deferred"),
            }
        }
    }

    /// Ordinary heartbeats for every running execution, then continuation
    /// where control allows it. Each round starts from the supervisor's list.
    async fn renewals<F>(self, connect_supervisor: &impl Fn() -> F)
    where
        F: std::future::Future<Output = Result<Client, Failure>> + Send,
    {
        let mut scans = tokio::time::interval(SCAN);
        scans.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut supervisor = None;
        let mut workers = BTreeMap::new();
        let mut attestations = Vec::new();
        let mut refresh_after = tokio::time::Instant::now();
        loop {
            scans.tick().await;
            if supervisor.is_none() {
                supervisor = connect_supervisor().await.ok();
            }
            let Some(client) = supervisor.as_ref() else {
                continue;
            };
            let latest = self.state.borrow().clone();
            let roster = latest
                .checkpoint
                .as_ref()
                .and_then(renewal_roster_from_verified_checkpoint)
                .filter(|roster| matches!(roster.voter_sets.as_slice(), [pair] if pair.len() == 2));
            let duration = LeaseDuration(LEASE_DURATION_NS);
            let promises = roster
                .as_ref()
                .and_then(|roster| VerifiedRoster::verify(roster, duration, &attestations));
            let needs_attestations = roster.is_some() && promises.is_none();
            let host = self.host(&latest, client, promises, &attestations);
            if host
                .renew_sessions(&mut workers, self.withdrawn)
                .await
                .is_err()
            {
                supervisor = None;
                continue;
            }
            self.refresh(
                &latest,
                roster.as_ref().filter(|_| needs_attestations),
                &mut attestations,
                &mut refresh_after,
            )
            .await;
            if roster.is_none() {
                attestations.clear();
            }
        }
    }

    async fn refresh(
        &self,
        latest: &MemberState,
        roster: Option<&Roster>,
        attestations: &mut Vec<Signed>,
        refresh_after: &mut tokio::time::Instant,
    ) {
        let duration = LeaseDuration(LEASE_DURATION_NS);
        if let Some(roster) = roster {
            if tokio::time::Instant::now() >= *refresh_after {
                *attestations = refresh_attestations(latest, self.key, roster, duration).await;
                *refresh_after = tokio::time::Instant::now() + ATTESTATION_RETRY;
            }
        } else {
            *refresh_after = tokio::time::Instant::now();
        }
    }
}

fn concurrent_sessions<S, F, T, E>(
    sessions: S,
) -> impl futures_util::Stream<Item = Result<T, E>> + Send
where
    S: futures_util::Stream<Item = Result<F, E>> + Send,
    F: std::future::Future<Output = Result<T, E>> + Send,
{
    sessions.try_buffer_unordered(CONCURRENT_SESSIONS)
}

impl Host<'_> {
    async fn control(&self, request: placement::Request) -> Result<placement::Reply, Failure> {
        contact_placement(self.state, self.key, request, self.probe.clone()).await
    }

    fn exact_local(&self, exact: Exact) -> bool {
        exact.key.installation == self.subject.installation_id
            && exact.key.epoch == EPOCH
            && exact.key.work.node() == self.subject.actor()
            && exact.execution.node == self.subject.actor()
    }

    /// Visit every listed local session with its worker. A visit that
    /// returns `true` keeps its worker for the next sweep. Returns the slots
    /// of all local sessions in a complete listing.
    async fn sweep<W, V, R>(
        &self,
        workers: &mut BTreeMap<Slot, W>,
        visit: V,
    ) -> Result<BTreeSet<Slot>, Failure>
    where
        W: Default + Send,
        V: Fn(SessionView, W) -> R + Sync,
        R: std::future::Future<Output = (bool, W)> + Send,
    {
        let pages = stream::try_unfold(Some(None), |cursor| async move {
            let Some(after) = cursor else {
                return Ok(None);
            };
            let (sessions, next) = self.list_sessions(after).await?;
            let page = stream::iter(sessions.into_iter().map(Ok));
            Ok(Some((page, next.map(Some))))
        });
        let mut updated = BTreeMap::new();
        let mut listed = BTreeSet::new();
        let mut result = Ok(());
        {
            let visit = &visit;
            // Pull another page as capacity opens, even while a session from
            // an earlier page is still waiting for its own reply.
            let mut outcomes = concurrent_sessions(pages.try_flatten().map_ok(|session| {
                let slot = session.exact.key.slot();
                let worker = self.exact_local(session.exact).then(|| {
                    listed.insert(slot);
                    workers.remove(&slot).unwrap_or_default()
                });
                async move {
                    Ok(match worker {
                        Some(worker) => Some((slot, visit(session, worker).await)),
                        None => None,
                    })
                }
            }))
            .boxed();
            while let Some(outcome) = outcomes.next().await {
                match outcome {
                    Ok(Some((slot, (true, worker)))) => {
                        updated.insert(slot, worker);
                    }
                    Ok(_) => {}
                    Err(error) => result = Err(error),
                }
            }
        }
        if result.is_ok() {
            *workers = updated;
        } else {
            // Keep workers from unread pages when the inventory was incomplete.
            workers.append(&mut updated);
        }
        result.map(|()| listed)
    }

    /// Renew every running local execution that control has not withdrawn.
    /// This needs only the supervisor's list and the heartbeat path.
    async fn renew_sessions(
        &self,
        workers: &mut BTreeMap<Slot, RenewalWorker>,
        withdrawn: &Withdrawn,
    ) -> Result<(), Failure> {
        self.sweep(workers, |session, mut worker| async move {
            let renew = session.state == State::Running && !withdrawn.contains(session.exact);
            if renew {
                self.renew(session.exact, &mut worker).await;
            }
            (renew, worker)
        })
        .await
        .map(drop)
    }

    async fn reconcile_sessions(
        &self,
        workers: &mut BTreeMap<Slot, InventoryWorker>,
        withdrawn: &Withdrawn,
    ) -> Result<(), Failure> {
        let listed = self
            .sweep(workers, |session, mut worker| async move {
                let running = self.reconcile(session, &mut worker, withdrawn).await;
                (running, worker)
            })
            .await?;
        withdrawn.retain(&listed);
        Ok(())
    }

    async fn list_sessions(
        &self,
        after: Option<Slot>,
    ) -> Result<(Vec<SessionView>, Option<Slot>), Failure> {
        let reply = self
            .supervisor
            .call(SessionOperation::List { after })
            .await?;
        let SessionReply::Sessions { sessions, next } = reply else {
            return Err(Failure::Network);
        };
        if next.is_some_and(|next| Some(next) <= after) {
            return Err(Failure::Network);
        }

        Ok((sessions, next))
    }

    /// Report terminal results, stop work control has withdrawn and report
    /// running work. Renewal does not wait for any of this.
    async fn reconcile(
        &self,
        session: SessionView,
        worker: &mut InventoryWorker,
        withdrawn: &Withdrawn,
    ) -> bool {
        let exact = session.exact;
        let observed = self
            .supervisor
            .call(SessionOperation::Observe { exact })
            .await;
        let updated = match observed {
            Ok(SessionReply::Live { session, .. } | SessionReply::Observation(session))
                if session.exact == exact =>
            {
                session
            }
            _ => return session.state == State::Running,
        };
        match updated.state {
            State::Stopped | State::NeverStarted => {
                let _ = self.report_terminal(updated).await;
            }
            State::Running | State::Prepared | State::Uncertain => {
                match self
                    .control(placement::Request::VmSpec {
                        nonce: Uuid::new_v4(),
                        work: exact.key.work,
                    })
                    .await
                {
                    Err(Failure::Api(
                        ErrorCode::PermanentReportAuthority | ErrorCode::NotFound,
                    )) => {
                        // Withdraw renewal before asking for the stop.
                        withdrawn.insert(exact);
                        let _ = self.supervisor.call(SessionOperation::Stop { exact }).await;
                    }
                    Ok(placement::Reply::VmSpec { .. })
                        if updated.state == State::Running && !worker.reported_running =>
                    {
                        worker.reported_running = matches!(
                            self.control(placement::Request::ReportVmRunning {
                                nonce: Uuid::new_v4(),
                                work: exact.key.work,
                                execution: exact.execution,
                            })
                            .await,
                            Ok(placement::Reply::VmRunning { .. })
                        );
                    }
                    _ => {}
                }
            }
            State::Retired => {}
        }
        updated.state == State::Running
    }

    async fn report_terminal(&self, session: SessionView) -> Result<(), Failure> {
        let exact = session.exact;
        let work = exact.key.work;
        let proof = match (session.state, session.stop_evidence) {
            (State::Stopped, Some(StopEvidence::ExitConfirmed)) => StopEvidence::ExitConfirmed,
            (State::NeverStarted, Some(StopEvidence::AbsenceConfirmed)) => {
                StopEvidence::AbsenceConfirmed
            }
            _ => return Err(Failure::Network),
        };
        let reply = self
            .control(placement::Request::ReportVmStop {
                nonce: Uuid::new_v4(),
                stop: Box::new(placement::VmStop {
                    work,
                    execution: exact.execution,
                    report: ReplicaReport {
                        permit_id: work.permit.id,
                        replica: work.replica,
                        generation: work.generation(),
                        sequence: 2,
                        exits: 0,
                        restarts: 0,
                        state: ReplicaState::Stopped,
                        stop_evidence: Some(proof),
                    },
                }),
            })
            .await?;
        let placement::Reply::VmStopped {
            committed: Some(receipt),
            ..
        } = reply
        else {
            return Err(Failure::Network);
        };
        match self
            .supervisor
            .call(SessionOperation::Retire {
                exact,
                evidence: Box::new(match receipt {
                    placement::VmTerminalReceipt::Withdrawal { position } => {
                        Retirement::Withdrawal {
                            key: exact.key,
                            position,
                        }
                    }
                    placement::VmTerminalReceipt::Terminal { position } => Retirement::Terminal {
                        execution: exact.execution,
                        permit: work.permit.id,
                        position,
                    },
                    placement::VmTerminalReceipt::Revocation { position } => {
                        Retirement::Revocation {
                            installation: exact.key.installation,
                            epoch: exact.key.epoch,
                            host: exact.execution.node,
                            position,
                        }
                    }
                }),
            })
            .await?
        {
            SessionReply::Retired(result) if result == exact => Ok(()),
            _ => Err(Failure::Network),
        }
    }

    /// Offer the outstanding heartbeat to control first. Only a transient
    /// failure or a `NotLeader` reply can lead to durable promises. Placement
    /// availability does not decide whether control sees the heartbeat.
    async fn renew(&self, exact: Exact, worker: &mut RenewalWorker) {
        // Without a verified renewal roster no control can answer, and a pair
        // roster for promises is itself a renewal roster.
        if self
            .state
            .checkpoint
            .as_ref()
            .and_then(renewal_roster_from_verified_checkpoint)
            .is_none()
        {
            return;
        }
        let heartbeat = &mut worker.heartbeat;
        if let Some(handoff) = &self.state.renewal_handoff {
            let _ = self
                .supervisor
                .call(SessionOperation::Activate {
                    exact: Some(exact),
                    handoff: Box::new(handoff.clone()),
                })
                .await;
        }
        let retry = heartbeat.pending.challenge;
        let request = match self
            .supervisor
            .call(SessionOperation::Record { exact, retry })
            .await
        {
            Ok(SessionReply::Heartbeat(heartbeat)) => *heartbeat,
            _ => {
                heartbeat.pending = PendingHeartbeat::default();
                return;
            }
        };
        if renewal::execution(request) != exact.execution {
            return;
        }
        heartbeat.pending.challenge = Some(request.request.challenge);
        match submit_heartbeat_wire(self.state, self.key, request, self.clock, heartbeat).await {
            Ok(reply) => {
                let message = reply.verified.message();
                let delivered = self
                    .supervisor
                    .call(SessionOperation::Deliver {
                        exact,
                        signed: reply.signed,
                    })
                    .await;
                match message {
                    Message::Grant(_) => {
                        if matches!(delivered, Ok(SessionReply::Delivered)) {
                            worker.continuation_blocked = false;
                            heartbeat.pending = PendingHeartbeat::default();
                        }
                        return;
                    }
                    Message::Refusal(reply) if reply.reason == RefusalReason::NotLeader => {}
                    _ => {
                        worker.continuation_blocked = true;
                        return;
                    }
                }
            }
            Err(failure) if failure.allows_continuation() => {}
            Err(failure) if failure.blocks_future_continuation() => {
                worker.continuation_blocked = true;
                return;
            }
            Err(_) => return,
        }
        if !worker.continuation_blocked && self.continue_session(exact, request).await {
            heartbeat.pending = PendingHeartbeat::default();
        }
    }

    async fn continue_session(&self, exact: Exact, heartbeat: Heartbeat) -> bool {
        let Some(roster) = &self.promises else {
            return false;
        };
        let Some(requests) = roster.requests(heartbeat) else {
            tracing::debug!(
                permit = exact.key.work.permit.id,
                "VM heartbeat does not match the promise roster"
            );
            return false;
        };
        let mut pending = FuturesUnordered::new();
        for request in requests {
            for &endpoint in &self.state.endpoints {
                pending.push(promise_exchange(
                    self.state,
                    self.key,
                    endpoint,
                    super::super::promise::Request::Reserve {
                        promise: Box::new(request),
                    },
                ));
            }
        }
        let mut replies = Vec::new();
        while let Some(reply) = pending.next().await {
            if let Some(reply) = reply {
                replies.push(reply);
                if roster.continuation(heartbeat, &replies).is_some() {
                    let result = self
                        .supervisor
                        .call(SessionOperation::Continue {
                            exact,
                            evidence: Box::new(ContinuationEvidence {
                                heartbeat,
                                attestations: self.attestations.to_vec(),
                                replies,
                            }),
                        })
                        .await;
                    let delivered = matches!(result, Ok(SessionReply::Delivered));
                    if !delivered {
                        tracing::debug!(
                            permit = exact.key.work.permit.id,
                            ?result,
                            "VM supervisor did not accept continuation"
                        );
                    }
                    return delivered;
                }
            }
        }
        tracing::debug!(
            permit = exact.key.work.permit.id,
            replies = replies.len(),
            "VM promise threshold unavailable"
        );
        false
    }

    async fn offer_page(&self, after: Option<Uuid>) -> Result<Option<Uuid>, Failure> {
        let reply = self
            .control(placement::Request::VmOffers {
                nonce: Uuid::new_v4(),
                after,
            })
            .await?;
        let placement::Reply::VmOffers {
            offer, next_after, ..
        } = reply
        else {
            return Err(Failure::Network);
        };
        if let Some(offer) = offer {
            let permit = offer.work.permit.id;
            if let Err(error) = self.prepare_and_start(*offer).await {
                tracing::debug!(permit, ?error, "VM start deferred");
            }
        }
        Ok(next_after)
    }

    async fn prepare_and_start(&self, offer: ClusterVmOffer) -> Result<(), Failure> {
        if offer.work.node() != self.subject.actor() {
            return Err(crypto_error());
        }
        if let Some(handoff) = &self.state.renewal_handoff {
            self.supervisor
                .call(SessionOperation::Activate {
                    exact: None,
                    handoff: Box::new(handoff.clone()),
                })
                .await?;
        }
        let key = Key {
            installation: self.subject.installation_id,
            epoch: EPOCH,
            work: offer.work,
        };
        let committed_digest = canaverald::compute::spec::vm_launch_digest(&offer.spec);
        let response = self
            .supervisor
            .call(SessionOperation::Prepare {
                key,
                spec: offer.spec,
                replacement: offer.replacement,
            })
            .await?;
        let SessionReply::Prepared {
            session,
            launch,
            heartbeat: Some(heartbeat),
        } = response
        else {
            tracing::debug!(
                permit = key.work.permit.id,
                ?response,
                "VM preparation deferred"
            );
            return Ok(());
        };
        let exact = session.exact;
        if exact.key != key
            || !self.exact_local(exact)
            || launch != committed_digest
            || renewal::execution(*heartbeat) != exact.execution
        {
            return Err(crypto_error());
        }
        if session.state != State::Prepared {
            return Ok(());
        }
        let clock = self
            .clock
            .and_then(BootClock::sample_non_decreasing)
            .ok_or(Failure::Network)?;
        let age = clock.1 .0.checked_sub(heartbeat.request.sent.0);
        let roster_current = self
            .state
            .checkpoint
            .as_ref()
            .and_then(renewal_roster_from_verified_checkpoint)
            .is_some_and(|roster| roster.policy(heartbeat.policy.duration) == heartbeat.policy);
        if clock.0 != heartbeat.request.origin.boot
            || age.is_none_or(|age| age >= heartbeat.policy.duration.0)
            || !roster_current
        {
            // An expired or superseded challenge can never start. Ask for
            // exact absence proof so this permit can be released durably.
            self.supervisor
                .call(SessionOperation::Stop { exact })
                .await?;
            return Ok(());
        }
        let reply = self
            .control(placement::Request::AuthorizeVm {
                claim: Box::new(super::super::first_placement::VmClaim {
                    nonce: Uuid::new_v4(),
                    work: offer.work,
                    launch: Some(launch),
                    heartbeat: *heartbeat,
                    retry: true,
                }),
            })
            .await?;
        let placement::Reply::Authority { grant } = reply else {
            return Err(Failure::Network);
        };
        let (admission, issuer, signed) = grant.vm_start_wire()?;
        let evidence = mesh::probe_live_grant(self.probe, issuer)
            .await
            .and_then(|sample| {
                read_back(
                    exact,
                    heartbeat.request,
                    sample,
                    admission.required_revocation,
                )
            })
            .ok_or(Failure::Network)?;
        let response = self
            .supervisor
            .call(SessionOperation::Start {
                exact,
                admission: Box::new(admission),
                mesh: evidence,
                launch,
                signed,
            })
            .await?;
        tracing::debug!(permit = key.work.permit.id, ?response, "VM start reply");
        Ok(())
    }
}

async fn refresh_attestations(
    state: &MemberState,
    key: &KeyPair,
    roster: &Roster,
    duration: LeaseDuration,
) -> Vec<Signed> {
    let mut attestations = Vec::new();
    let mut pending: FuturesUnordered<_> = state
        .endpoints
        .iter()
        .map(|&endpoint| {
            promise_exchange(state, key, endpoint, super::super::promise::Request::Roster)
        })
        .collect();
    while let Some(reply) = pending.next().await {
        if let Some(reply) = reply {
            attestations.push(reply);
            if VerifiedRoster::verify(roster, duration, &attestations).is_some() {
                return attestations;
            }
        }
    }
    tracing::debug!(roster = ?roster.id, replies = attestations.len(), "VM promise roster refresh deferred");
    Vec::new()
}

pub(in crate::node_enrolment) async fn promise_exchange(
    state: &MemberState,
    key: &KeyPair,
    endpoint: SocketAddr,
    request: super::super::promise::Request,
) -> Option<Signed> {
    let Phase::Active { certificate } = &state.phase else {
        return None;
    };
    let checkpoint = state.checkpoint.as_ref()?;
    if !matches!(checkpoint.voter_sets.as_slice(), [pair] if pair.len() == 2) {
        return None;
    }
    tokio::time::timeout(DEADLINE, async {
        let mut stream = connect(&[endpoint], &state.authorities, Some((key, certificate)))
            .await
            .ok()?;
        let server = pinned_voter(
            &stream,
            state.installation_id,
            &state.authorities,
            Some(checkpoint),
        )
        .ok()?;
        write_frame(&mut stream, &Request::PromiseV1 { request }, REQUEST_LIMIT)
            .await
            .ok()?;
        match read_frame(&mut stream, REPLY_LIMIT).await.ok()? {
            Reply::PromiseV1 { evidence } if evidence.issuer == server.node_id => Some(evidence),
            _ => None,
        }
    })
    .await
    .ok()
    .flatten()
}

fn read_back(
    exact: Exact,
    challenge: Challenge,
    sample: mesh::Grant,
    required: u64,
) -> Option<MeshReadBack> {
    let revision = sample
        .revision
        .filter(|revision| sample.replicated && *revision >= required && required != 0)?;
    let sampled = BootInstant(sample.sampled.as_nanos().try_into().ok()?);
    if sample.boot != challenge.origin.boot || sampled < challenge.sent {
        return None;
    }
    Some(MeshReadBack {
        installation: exact.key.installation,
        epoch: exact.key.epoch,
        host: exact.execution.node,
        challenge,
        boot: sample.boot,
        sampled,
        open_until: BootInstant(sample.deadline.as_nanos().try_into().ok()?),
        gate_open: true,
        replicated: sample.replicated,
        revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_enrolment::control::renewal_tests::heartbeat_tls;
    use crate::node_enrolment::supervisor::sessions::tests::fixture;

    #[tokio::test]
    async fn a_slow_session_does_not_hold_back_the_next_page() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::{net::UnixListener, task::JoinSet};

        let boot = Uuid::new_v4();
        let first = fixture(1, boot, State::Running);
        let subject = SubjectId {
            installation_id: first.exact.key.installation,
            node_id: first.exact.execution.node.node_id,
            incarnation: first.exact.execution.node.incarnation,
        };
        let first_exact = first.exact;
        let pages: Vec<_> = (1..=9)
            .map(|permit| SessionView::from(&fixture(permit, boot, State::Running)))
            .collect();
        let cursor = pages[7].exact.key.slot();
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("renewal.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let first_wave = Arc::new(tokio::sync::Barrier::new(8));
        let started = Arc::new(tokio::sync::Notify::new());
        let (ready, mut ready_sessions) = tokio::sync::mpsc::unbounded_channel();
        let (release, slow) = tokio::sync::oneshot::channel();
        let service = async {
            let mut replies = JoinSet::new();
            let mut slow = Some(slow);
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (mut socket, _) = accepted.unwrap();
                        let frame: serde_json::Value = read_frame(&mut socket, 1 << 20).await.unwrap();
                        let id = frame["request"].clone();
                        let operation = (!id.is_null()).then(|| {
                            serde_json::from_value::<SessionOperation>(frame["operation"].clone()).unwrap()
                        });
                        let active = active.clone();
                        let peak = peak.clone();
                        let ready = ready.clone();
                        let first_wave = first_wave.clone();
                        let started = started.clone();
                        let wait = match &operation {
                            Some(SessionOperation::Observe { exact }) if *exact == first_exact => slow.take(),
                            _ => None,
                        };
                        let first_page = pages[..8].to_vec();
                        let last = pages[8];
                        replies.spawn(async move {
                            let reply = match operation {
                                None => SessionReply::Hello,
                                Some(SessionOperation::List { after: None }) => SessionReply::Sessions {
                                    sessions: first_page,
                                    next: Some(cursor),
                                },
                                Some(SessionOperation::List { after: Some(after) }) => {
                                    assert_eq!(after, cursor);
                                    SessionReply::Sessions { sessions: vec![last], next: None }
                                }
                                Some(SessionOperation::Observe { exact }) => {
                                    peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                                    if exact != last.exact && first_wave.wait().await.is_leader() {
                                        started.notify_one();
                                    }
                                    if let Some(wait) = wait {
                                        wait.await.unwrap();
                                    } else if exact != last.exact {
                                        tokio::time::sleep(Duration::from_millis(200)).await;
                                    } else {
                                        started.notified().await;
                                        ready.send(()).unwrap();
                                    }
                                    active.fetch_sub(1, Ordering::SeqCst);
                                    SessionReply::Uncertain
                                }
                                _ => panic!("unexpected supervisor operation"),
                            };
                            let response = serde_json::json!({ "version": 2, "request": id, "reply": reply });
                            write_frame(&mut socket, &response, 1 << 20).await.unwrap();
                        });
                    }
                    Some(reply) = replies.join_next(), if !replies.is_empty() => reply.unwrap(),
                }
            }
        };
        let test = async {
            let supervisor = Client::connect(path, rustix::process::geteuid().as_raw())
                .await
                .unwrap();
            let tls = heartbeat_tls().await;
            let state = MemberState::placement_fixture(
                tls.listener.local_addr().unwrap(),
                tls.checkpoint.authorities.values().next().unwrap().clone(),
                tls.issued,
            );
            let (probe, _requests) = mesh::probe_channel();
            let host = Host {
                state: &state,
                key: &tls.key,
                probe: &probe,
                subject,
                supervisor: &supervisor,
                clock: None,
                promises: None,
                attestations: &[],
            };
            let mut workers = BTreeMap::new();
            let check = async {
                tokio::time::timeout(Duration::from_secs(2), ready_sessions.recv())
                    .await
                    .expect("second page waited for the slow session")
                    .unwrap();
                assert_eq!(peak.load(Ordering::SeqCst), 8);
                release.send(()).unwrap();
            };
            let withdrawn = Withdrawn::default();
            let (result, ()) =
                tokio::join!(host.reconcile_sessions(&mut workers, &withdrawn), check);
            result.unwrap();
            assert_eq!(workers.len(), 9);
        };
        tokio::select! {
            () = test => {},
            () = service => unreachable!(),
        }
    }

    #[test]
    fn host_forwards_only_fresh_replicated_mesh_evidence_for_the_exact_start() {
        let boot = Uuid::new_v4();
        let entry = fixture(1, boot, State::Prepared);
        let exact = entry.exact;
        let challenge = entry.heartbeat.request;
        let sample = mesh::Grant {
            boot,
            deadline: Duration::from_nanos(challenge.sent.0 + 1_000),
            sampled: Duration::from_nanos(challenge.sent.0 + 1),
            remaining_ms: 0,
            replicated: true,
            revision: Some(19),
        };
        let proof = read_back(exact, challenge, sample, 19).unwrap();
        assert_eq!(proof.host, exact.execution.node);
        assert_eq!(proof.challenge, challenge);
        assert_eq!(proof.installation, exact.key.installation);
        for stale in [
            mesh::Grant {
                replicated: false,
                ..sample
            },
            mesh::Grant {
                sampled: Duration::from_nanos(challenge.sent.0 - 1),
                ..sample
            },
            mesh::Grant {
                boot: Uuid::new_v4(),
                ..sample
            },
            mesh::Grant {
                revision: Some(18),
                ..sample
            },
        ] {
            assert!(read_back(exact, challenge, stale, 19).is_none());
        }
        assert!(read_back(exact, challenge, sample, 0).is_none());
    }
}
