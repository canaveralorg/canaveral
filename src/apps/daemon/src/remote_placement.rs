mod images;
mod routes;

use crate::{local, local_cli::Failure};
use canaveral_domain::*;
use canaveral_store::SqliteStore;
use canaverald::ChangeSignal;
pub(crate) use images::ImportCatalogue;
use images::{bounded_image_lookup, ImageResolutions, ImageWork};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    time::Duration,
};
use uuid::Uuid;

const SCAN_INTERVAL: Duration = Duration::from_secs(2);
/// A replica's next execution waits out the restart back-off that control
/// records for an exit it counts. Logged once when this controller first
/// finds the slot held, and once with the held time when it no longer is.
/// Containment after a host executor restart reports `absent`, not an
/// exit, so it should never appear here.
pub(crate) const RESTART_BACKOFF_HELD: &str = "control_restart_backoff_held";
pub(crate) const RESTART_BACKOFF_RELEASED: &str = "control_restart_backoff_released";
/// The replica's restart policy declined another execution at this
/// generation (`never`, or a successful exit under `on_failure`). This is
/// not a timed wait: only a new generation or deletion ends it. Logged once
/// when this controller first finds the slot held, and once with the held
/// time when a new generation ends it.
pub(crate) const RESTART_POLICY_HELD: &str = "control_restart_policy_held";
pub(crate) const RESTART_POLICY_RELEASED: &str = "control_restart_policy_released";
/// Control reserved a host for a replica, then offered it a permit: the
/// start of the replacement path the host milestones continue. An offer
/// with `purpose=cleanup` hands the old permit back for its ordered
/// cleanup; `purpose=start` offers the new permit. A start offer says
/// whether this controller reserved the host for it (`reservation=new`) or
/// the slot kept the host's existing reservation (`reservation=kept`), as
/// after a restart back-off or a containment report.
pub(crate) const REPLACEMENT_RESERVED: &str = "control_replacement_reserved";
pub(crate) const REPLACEMENT_OFFERED: &str = "control_replacement_offered";
/// Bounds the reservations remembered for the offer milestone. Forgetting
/// one only labels a later offer `reservation=kept`.
const RESERVED_REMEMBERED: usize = 4096;
/// The most visits one slot gets in a pass: two cleanup offers, which a
/// committed exit can need to retire and then release the old permit, then
/// the start offer.
const SLOT_VISITS: usize = 3;

/// What one visit to a slot did.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Visit {
    /// Handed the old permit back for cleanup; the slot can move on now.
    CleanedUp,
    /// Anything else.
    Done,
}

/// Why a slot's next execution is held.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hold {
    /// A timed restart back-off.
    Backoff,
    /// The restart policy declined another execution at this generation.
    Policy,
}

impl Hold {
    fn of(blocked: bool, timed: bool) -> Option<Self> {
        blocked.then_some(if timed { Self::Backoff } else { Self::Policy })
    }
}

/// Slots this controller found held, with the kind of hold and when it
/// first did.
#[derive(Default)]
struct BackoffHolds(BTreeMap<(Object, u16), (Hold, std::time::Instant)>);

#[derive(Debug, PartialEq)]
enum BackoffChange {
    Held(Hold),
    Released(Hold, Duration),
}

impl BackoffHolds {
    /// The change to log for this slot, once per change. A hold of another
    /// kind starts a new hold.
    fn note(
        &mut self,
        slot: (Object, u16),
        hold: Option<Hold>,
        now: std::time::Instant,
    ) -> Option<BackoffChange> {
        let Some(hold) = hold else {
            return self.0.remove(&slot).map(|(kind, since)| {
                BackoffChange::Released(kind, now.saturating_duration_since(since))
            });
        };
        if self.0.get(&slot).is_some_and(|(kind, _)| *kind == hold) {
            return None;
        }
        self.0.insert(slot, (hold, now));
        Some(BackoffChange::Held(hold))
    }
}

/// The condition each hold change is logged under.
fn hold_condition(change: &BackoffChange) -> &'static str {
    match change {
        BackoffChange::Held(Hold::Backoff) => RESTART_BACKOFF_HELD,
        BackoffChange::Held(Hold::Policy) => RESTART_POLICY_HELD,
        BackoffChange::Released(Hold::Backoff, _) => RESTART_BACKOFF_RELEASED,
        BackoffChange::Released(Hold::Policy, _) => RESTART_POLICY_RELEASED,
    }
}

fn log_hold(change: BackoffChange, object: Object, replica: u16, generation: Version) {
    let condition = hold_condition(&change);
    match change {
        BackoffChange::Held(Hold::Backoff) => tracing::info!(
            condition,
            service = %object.id,
            replica,
            generation,
            "replica's next execution held by the restart back-off"
        ),
        BackoffChange::Held(Hold::Policy) => tracing::info!(
            condition,
            service = %object.id,
            replica,
            generation,
            "replica not restarted: its restart policy declines another execution at this generation"
        ),
        BackoffChange::Released(hold, held) => tracing::info!(
            condition,
            service = %object.id,
            replica,
            generation,
            held_ms = u64::try_from(held.as_millis()).unwrap_or(u64::MAX),
            "{}",
            if hold == Hold::Backoff {
                "restart back-off over; the replica may be offered again"
            } else {
                "restart policy hold over; the slot has a new generation"
            }
        ),
    }
}

/// Why control offered a permit.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Offer {
    /// The old permit, for its ordered cleanup.
    Cleanup,
    /// The new permit, on a reservation this controller made (`true`) or
    /// one the slot kept.
    Start { reserved_here: bool },
}

impl Offer {
    /// The `purpose` and `reservation` fields of the offer milestone.
    fn fields(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Cleanup => ("cleanup", None),
            Self::Start { reserved_here } => {
                ("start", Some(if reserved_here { "new" } else { "kept" }))
            }
        }
    }
}

fn log_offer(object: Object, replica: u16, node: NodeActor, generation: Version, offer: Offer) {
    let (purpose, reservation) = offer.fields();
    tracing::info!(
        condition = REPLACEMENT_OFFERED,
        service = %object.id,
        replica,
        node = %node.node_id,
        generation,
        purpose,
        reservation,
        "offered a replica permit to its reserved host"
    );
}

pub(crate) fn boot_time() -> Result<PlacementTime, Failure> {
    let (boot, elapsed) = canaveral_supervisor::BootClock::open()
        .and_then(|clock| clock.sample_non_decreasing())
        .ok_or(Failure::Api(ErrorCode::Unavailable))?;
    Ok(PlacementTime {
        boot,
        elapsed_nanos: elapsed.0,
    })
}

pub(crate) async fn submit(
    store: &SqliteStore,
    replicated: bool,
    controller: NodeActor,
    action: RemotePlacement,
    signal: Option<&ChangeSignal>,
) -> Result<Applied, Failure> {
    submit_at(store, replicated, controller, action, signal, boot_time()?).await
}

/// Propose one command on the leader path: through the replicated control
/// log when the cluster has one, straight to the store otherwise.
async fn propose_command(
    store: &SqliteStore,
    replicated: bool,
    command: Command,
) -> Result<Outcome, Failure> {
    fn unavailable<E>(_: E) -> Failure {
        Failure::Api(ErrorCode::Unavailable)
    }
    if replicated {
        Ok(canaverald::control_features::require_ephemeral_clock(store)
            .await
            .map_err(unavailable)?
            .propose(store, command)
            .await
            .map_err(unavailable)?
            .outcome)
    } else {
        store.propose(command).await.map_err(unavailable)
    }
}

pub(crate) async fn submit_at(
    store: &SqliteStore,
    replicated: bool,
    controller: NodeActor,
    action: RemotePlacement,
    signal: Option<&ChangeSignal>,
    time: PlacementTime,
) -> Result<Applied, Failure> {
    let command = Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation: Mutation::RemotePlacement {
            controller,
            time,
            action: Box::new(action),
        },
    });
    let outcome = propose_command(store, replicated, command).await?;
    let Outcome::V1(applied) = outcome;
    if let Applied::Rejected(code) = applied {
        return Err(Failure::Api(code));
    }
    if let Some(signal) = signal {
        signal.notify();
    }
    Ok(applied)
}

pub(crate) struct PlacementReconciler {
    controller: NodeActor,
    after: Option<Uuid>,
    current: Option<(Object, u16, u16, Option<u16>)>,
    images: ImageResolutions,
    #[cfg(test)]
    test_time: Option<PlacementTime>,
    backoff: BackoffHolds,
    /// Slots and generations this controller reserved a host for and has
    /// not yet offered a permit, for the offer milestone only.
    reserved: BTreeSet<(Object, u16, Version)>,
    /// CLOCK_BOOTTIME for permit evidence; `None` records nothing.
    evidence_clock: EvidenceClock,
}

type EvidenceClock = std::sync::Arc<dyn Fn() -> Option<PlacementTime> + Send + Sync>;

/// The protected VM permit this controller's own proposal created, with the
/// proposal bracket on its CLOCK_BOOTTIME. The entry that created the permit
/// was appended after `proposed`, so its commit is no earlier; the outcome
/// came back after it was committed and applied here, so the commit is no
/// later than `returned`. Recorded only for an `Applied::PermanentPermit`
/// outcome of this exact proposal: a timed-out, retried, replayed or
/// rejected proposal, or a permit another leader created, records nothing.
/// See docs/vm-dispatch.md.
fn record_permit(
    requested: (Object, u16, Version, NodeActor),
    permit: ReportPermit,
    index: u64,
    proposed: PlacementTime,
    returned: PlacementTime,
) {
    let (object, replica, generation, node) = requested;
    if replica != 0
        || permit.node != node
        || permit.generation != generation
        || permit.protection != PermanentProtection::FailoverProtected
        || proposed.boot != returned.boot
        || proposed.elapsed_nanos > returned.elapsed_nanos
    {
        return;
    }
    tracing::info!(
        target: "canaveral::vm_permit_evidence",
        event = "permit_committed",
        workload = %permanent_assignment(object, replica),
        permit = %permit.id,
        node = %permit.node.node_id,
        incarnation = %permit.node.incarnation,
        generation = %permit.generation,
        boot = %proposed.boot,
        boot_ns = %proposed.elapsed_nanos,
        committed_by_ns = %returned.elapsed_nanos,
        index,
        "protected VM permit committed by this controller's proposal"
    );
}

impl PlacementReconciler {
    pub(crate) fn new(controller: NodeActor) -> Self {
        Self {
            controller,
            after: None,
            current: None,
            backoff: BackoffHolds::default(),
            reserved: BTreeSet::new(),
            images: ImageResolutions::default(),
            #[cfg(test)]
            test_time: None,
            evidence_clock: std::sync::Arc::new(|| boot_time().ok()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_evidence_clock(
        mut self,
        clock: impl Fn() -> Option<PlacementTime> + Send + Sync + 'static,
    ) -> Self {
        self.evidence_clock = std::sync::Arc::new(clock);
        self
    }

    #[cfg(test)]
    pub(crate) fn new_at(controller: NodeActor, time: PlacementTime) -> Self {
        Self {
            test_time: Some(time),
            ..Self::new(controller)
        }
    }

    fn placement_time(&self) -> Result<PlacementTime, Failure> {
        #[cfg(test)]
        if let Some(time) = self.test_time {
            return Ok(time);
        }
        boot_time()
    }

    async fn submit(
        &self,
        store: &SqliteStore,
        replicated: bool,
        action: RemotePlacement,
        signal: Option<&ChangeSignal>,
    ) -> Result<Applied, Failure> {
        submit_at(
            store,
            replicated,
            self.controller,
            action,
            signal,
            self.placement_time()?,
        )
        .await
    }

    fn next_slot(&mut self) -> Option<(Object, u16)> {
        let (object, next, count, retiring) = self.current?;
        let replica = retiring.unwrap_or(next);
        let next = next + u16::from(retiring.is_none());
        self.current = (next < count).then_some((object, next, count, None));
        Some((object, replica))
    }

    async fn read(&self, store: &SqliteStore, kind: QueryKind) -> Result<View, Failure> {
        Ok(store
            .read(Query {
                actor: Actor::Node(self.controller),
                at: 0,
                kind,
            })
            .await
            .map_err(|_| Failure::Api(ErrorCode::Unavailable))?
            .map_err(Failure::Api)?
            .value)
    }

    pub(crate) async fn step(
        &mut self,
        store: &SqliteStore,
        replicated: bool,
        imports: Option<&ImportCatalogue>,
        signal: Option<&ChangeSignal>,
    ) -> Result<bool, Failure> {
        self.step_with_resolver(store, replicated, signal, |project, spec| {
            imports.map(|imports| {
                let imports = imports.clone();
                let spec = spec.clone();
                bounded_image_lookup(async move { imports.resolve(project, &spec).await.ok() })
            })
        })
        .await
    }

    async fn record_images(
        &mut self,
        store: &SqliteStore,
        replicated: bool,
        signal: Option<&ChangeSignal>,
        work: ImageWork,
        images: Option<ServiceImages>,
    ) -> Result<(), Failure> {
        let success = images.is_some();
        let result = self
            .submit(
                store,
                replicated,
                RemotePlacement::ResolveImages {
                    object: work.object,
                    generation: work.generation,
                    images,
                },
                signal,
            )
            .await;
        match result {
            // The mutation checks the desired generation atomically with
            // the write. A removed service or a concurrent pin is finished too.
            Ok(_) if success => self.images.forget(work.object),
            Ok(_) => self.images.failed(work),
            Err(Failure::Api(
                ErrorCode::PermanentReportStale
                | ErrorCode::NotFound
                | ErrorCode::OperationConflict,
            )) => {}
            Err(Failure::Api(ErrorCode::InvalidRequest)) if success => {
                // For example, policy no longer permits registry images.
                self.images.failed(work);
            }
            Err(error) => {
                self.images.failed(work);
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) async fn step_with_resolver<F>(
        &mut self,
        store: &SqliteStore,
        replicated: bool,
        signal: Option<&ChangeSignal>,
        resolve: impl FnOnce(ProjectScope, &ServiceSpec) -> Option<F>,
    ) -> Result<bool, Failure>
    where
        F: Future<Output = Option<ServiceImages>> + Send + 'static,
    {
        if let Some((work, images)) = self.images.finish() {
            self.record_images(store, replicated, signal, work, images)
                .await?;
        }
        if self.current.is_none() {
            let View::PermanentReconcile { items, next_after } = self
                .read(
                    store,
                    QueryKind::PermanentReconcile {
                        after: self.after,
                        limit: 1,
                    },
                )
                .await?
            else {
                return Err(local("unexpected service reconciliation page"));
            };
            self.after = next_after;
            if let Some(item) = items.first().filter(|item| {
                matches!(
                    item.object.collection,
                    Collection::Permanent {
                        resource_kind: PermanentKind::Route,
                        ..
                    }
                )
            }) {
                self.confirm_route_removal(store, signal, item.object)
                    .await?;
            }
            if let Some(item) = items.first().filter(|item| {
                matches!(
                    item.object.collection,
                    Collection::Permanent {
                        resource_kind: PermanentKind::Vm,
                        ..
                    }
                )
            }) {
                if replicated
                    && store.leader_command_authority().await.is_ok()
                    && store.vm_dispatch_enabled().await.unwrap_or(false)
                {
                    self.reconcile_cluster_vm(store, signal, item.object)
                        .await?;
                }
            }
            self.current = items.first().and_then(|item| {
                matches!(
                    item.object.collection,
                    Collection::Permanent {
                        resource_kind: PermanentKind::Service,
                        ..
                    }
                )
                .then_some((item.object, 0, item.replicas, item.retiring))
            });
            if items.is_empty() {
                self.images.end_scan();
                return Ok(false);
            }
        }
        let Some((object, replica)) = self.next_slot() else {
            return Ok(true);
        };
        // A cleanup offer retires the old permit, so the same slot is
        // visited again at once: its start offer does not wait for the next
        // scan. Each visit makes at most one offer, and a slot gets at most
        // SLOT_VISITS visits in a pass.
        let mut resolve = Some(resolve);
        for _ in 0..SLOT_VISITS {
            if self
                .visit(store, replicated, &mut resolve, signal, object, replica)
                .await?
                != Visit::CleanedUp
            {
                break;
            }
        }
        Ok(true)
    }

    async fn reconcile_cluster_vm(
        &self,
        store: &SqliteStore,
        signal: Option<&ChangeSignal>,
        object: Object,
    ) -> Result<(), Failure> {
        let replica = 0;
        let View::PermanentExecution(view) = self
            .read(store, QueryKind::PermanentExecution { object, replica })
            .await?
        else {
            return Err(local("unexpected VM execution state"));
        };
        if view.protection != PermanentProtection::FailoverProtected {
            return Ok(());
        }
        let generation = view.resource.generation;
        let deleting = view.resource.state == PermanentState::Deleting;
        let finished = view.permit.is_some_and(|permit| {
            view.reservation
                .is_some_and(|slot| slot.node == permit.node)
                && permit.reservation_revision == view.reservation_revision
                && view.resource.observed.iter().any(|report| {
                    report.permit_id == permit.id
                        && report.state == ReplicaState::Stopped
                        && report.stop_evidence.is_some()
                })
        });
        if deleting
            || finished
            || view
                .reservation
                .is_some_and(|slot| slot.generation != generation)
        {
            return self
                .release_cluster_vm(store, signal, object, &view, deleting)
                .await;
        }
        if view.restart_blocked {
            return Ok(());
        }
        let mutation = match view.reservation {
            Some(reservation) if reservation.generation == generation => {
                if view.permit.is_some_and(|permit| {
                    permit.node == reservation.node
                        && permit.generation == generation
                        && permit.reservation_revision == view.reservation_revision
                }) {
                    return Ok(());
                }
                Mutation::PermitPermanentReport {
                    object,
                    replica,
                    generation,
                    node: reservation.node,
                }
            }
            Some(_) => return Ok(()),
            None => {
                let decision = self
                    .read(
                        store,
                        QueryKind::PlanClusterVm {
                            object,
                            generation,
                            observed_at: crate::node_enrolment::now(),
                        },
                    )
                    .await?;
                match decision {
                    View::PlacementDecision(PlacementDecision::Place {
                        node,
                        expected_revision,
                        ..
                    }) => Mutation::AssignPermanent {
                        object,
                        replica,
                        generation,
                        node,
                        expected_revision,
                    },
                    View::PlacementDecision(PlacementDecision::Blocked { .. }) => return Ok(()),
                    _ => return Err(local("unexpected VM placement decision")),
                }
            }
        };
        self.submit_cluster_vm(store, signal, mutation).await?;
        Ok(())
    }

    async fn release_cluster_vm(
        &self,
        store: &SqliteStore,
        signal: Option<&ChangeSignal>,
        object: Object,
        view: &PermanentExecution,
        deleting: bool,
    ) -> Result<(), Failure> {
        let Some(slot) = view.reservation else {
            if deleting {
                self.submit_cluster_vm(store, signal, Mutation::ConfirmPermanentRemoval { object })
                    .await?;
            }
            return Ok(());
        };
        if let Some(permit) = view.permit.filter(|permit| {
            permit.node == slot.node
                && permit.generation == slot.generation
                && permit.reservation_revision == view.reservation_revision
        }) {
            let work = PermanentWork {
                object,
                replica: 0,
                permit,
            };
            if !matches!(
                self.submit_cluster_vm(store, signal, Mutation::WithdrawUnadmittedVm { work })
                    .await?,
                Applied::Rejected(ErrorCode::PermanentBusy)
            ) {
                return Ok(());
            }
        }
        let View::CapacityLedger(ledger) = store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::CapacityLedger { node: slot.node },
            })
            .await
            .map_err(|_| Failure::Network)?
            .map_err(Failure::Api)?
            .value
        else {
            return Err(local("unexpected VM capacity ledger"));
        };
        // Domain apply requires exact stop evidence whenever a permit was admitted.
        self.submit_cluster_vm(
            store,
            signal,
            Mutation::Unassign {
                node: slot.node,
                workload_id: permanent_assignment(object, 0),
                expected_revision: ledger.revision,
            },
        )
        .await?;
        Ok(())
    }

    async fn submit_cluster_vm(
        &self,
        store: &SqliteStore,
        signal: Option<&ChangeSignal>,
        mutation: Mutation,
    ) -> Result<Applied, Failure> {
        let id = Uuid::new_v4();
        let permit = match &mutation {
            Mutation::PermitPermanentReport {
                object,
                replica,
                generation,
                node,
            } => Some((*object, *replica, *generation, *node)),
            _ => None,
        };
        // Sampled last before the proposal: no earlier commit is possible.
        let proposed = permit.and_then(|_| (self.evidence_clock)());
        let (index, Outcome::V1(applied)) = store
            .propose_local_with_index(Command::V2(CommandV2 {
                actor: Actor::Node(self.controller),
                at: 0,
                operation: Some(Operation {
                    id,
                    fingerprint: Fingerprint::of(id.as_bytes()),
                }),
                if_match: None,
                mutation,
            }))
            .await
            .map_err(|_| Failure::Network)?;
        if let (Some(requested), Some(proposed), Applied::PermanentPermit(created)) =
            (permit, proposed, &applied)
        {
            if let Some(returned) = (self.evidence_clock)() {
                record_permit(requested, *created, index, proposed, returned);
            }
        }
        if !matches!(applied, Applied::Rejected(_)) {
            if let Some(signal) = signal {
                signal.notify();
            }
        }
        Ok(applied)
    }

    /// One look at a slot: read its committed state and submit at most one
    /// placement action.
    async fn visit<F: Future<Output = Option<ServiceImages>> + Send + 'static>(
        &mut self,
        store: &SqliteStore,
        replicated: bool,
        resolve: &mut Option<impl FnOnce(ProjectScope, &ServiceSpec) -> Option<F>>,
        signal: Option<&ChangeSignal>,
        object: Object,
        replica: u16,
    ) -> Result<Visit, Failure> {
        let View::PermanentExecution(view) = self
            .read(store, QueryKind::PermanentExecution { object, replica })
            .await?
        else {
            return Err(local("unexpected service execution state"));
        };
        let resource = &view.resource;
        if resource.state != PermanentState::Desired {
            self.images.forget(object);
        }
        let Some(withdrawing) = slot_withdrawing(&view, replica) else {
            return Ok(Visit::Done);
        };
        if !withdrawing {
            let change = self.backoff.note(
                (object, replica),
                Hold::of(view.restart_blocked, view.restart_reserved),
                std::time::Instant::now(),
            );
            if let Some(change) = change {
                log_hold(change, object, replica, resource.generation);
            }
        } else {
            self.backoff.0.remove(&(object, replica));
            self.reserved
                .retain(|(held, slot, _)| (*held, *slot) != (object, replica));
        }
        let generation = resource.generation;
        let mut placement = None;
        let action = loop {
            let action = match plan_visit(&view, placement.as_ref(), replica) {
                VisitAction::Done => return Ok(Visit::Done),
                VisitAction::CleanupOffer {
                    permit,
                    withdrawing: true,
                } => RemotePlacement::Offer {
                    object,
                    replica,
                    generation: permit.generation,
                    node: permit.node,
                },
                VisitAction::Release { withdrawing: true } => {
                    RemotePlacement::Release { object, replica }
                }
                VisitAction::CleanupOffer {
                    permit,
                    withdrawing: false,
                } => {
                    self.submit(
                        store,
                        replicated,
                        RemotePlacement::Offer {
                            object,
                            replica,
                            generation: permit.generation,
                            node: permit.node,
                        },
                        signal,
                    )
                    .await?;
                    log_offer(
                        object,
                        replica,
                        permit.node,
                        permit.generation,
                        Offer::Cleanup,
                    );
                    return Ok(Visit::CleanedUp);
                }
                VisitAction::Release { withdrawing: false } => {
                    self.submit(
                        store,
                        replicated,
                        RemotePlacement::Release { object, replica },
                        signal,
                    )
                    .await?;
                    return Ok(Visit::Done);
                }
                VisitAction::ReadPlacement => {
                    let View::ServicePlacement {
                        images_pinned,
                        registry_allowed,
                        decision,
                    } = self
                        .read(
                            store,
                            QueryKind::ServicePlacement {
                                object,
                                replica,
                                time: self.placement_time()?,
                            },
                        )
                        .await?
                    else {
                        return Err(local("unexpected service placement state"));
                    };
                    if images_pinned {
                        self.images.forget(object);
                    }
                    placement = Some(VisitPlacement {
                        images_pinned,
                        registry_allowed,
                        decision,
                    });
                    continue;
                }
                VisitAction::ResolveImages { registry_allowed } => {
                    let work = ImageWork {
                        object,
                        generation,
                        replicas: resource.spec.replica_count(),
                    };
                    if self.images.eligible(work) {
                        let PermanentConfig::Service(spec) = &resource.spec.workload else {
                            return Err(local("unexpected service specification"));
                        };
                        if let Some(lookup) = registry_allowed
                            .then(|| {
                                resolve
                                    .take()
                                    .and_then(|lookup| lookup(resource.project, spec))
                            })
                            .flatten()
                        {
                            self.images.spawn(work, lookup);
                        } else {
                            self.record_images(store, replicated, signal, work, None)
                                .await?;
                        }
                    }
                    return Ok(Visit::Done);
                }
                VisitAction::StartOffer { node } => RemotePlacement::Offer {
                    object,
                    replica,
                    generation,
                    node,
                },
                VisitAction::Reserve {
                    node,
                    ledger_revision,
                } => RemotePlacement::Reserve {
                    object,
                    replica,
                    generation,
                    node,
                    ledger_revision,
                },
            };
            break action;
        };
        if withdrawing {
            return match self.submit(store, replicated, action, signal).await {
                Ok(_) | Err(Failure::Api(ErrorCode::PermanentBusy)) => Ok(Visit::Done),
                Err(error) => Err(error),
            };
        }
        let milestone = match &action {
            RemotePlacement::Offer { node, .. } => Some((REPLACEMENT_OFFERED, *node)),
            RemotePlacement::Reserve { node, .. } => Some((REPLACEMENT_RESERVED, *node)),
            _ => None,
        };
        self.submit(store, replicated, action, signal).await?;
        match milestone {
            Some((REPLACEMENT_OFFERED, node)) => {
                let reserved_here = self.reserved.remove(&(object, replica, generation));
                log_offer(
                    object,
                    replica,
                    node,
                    generation,
                    Offer::Start { reserved_here },
                );
            }
            Some((_, node)) => {
                if self.reserved.len() >= RESERVED_REMEMBERED {
                    self.reserved.clear();
                }
                self.reserved.insert((object, replica, generation));
                tracing::info!(
                    condition = REPLACEMENT_RESERVED,
                    service = %object.id,
                    replica,
                    node = %node.node_id,
                    generation,
                    "reserved a host for a replica"
                );
            }
            None => {}
        }
        Ok(Visit::Done)
    }
}

/// The activation is independent of the existing container and route scans.
pub(crate) async fn activate_vm_dispatch(store: &SqliteStore) {
    let mut scans = tokio::time::interval(Duration::from_secs(5));
    scans.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        scans.tick().await;
        if store.protected_host_failover().await == Ok(true)
            && store.leader_command_authority().await.is_ok()
        {
            let _ = store.enable_vm_dispatch().await;
        }
    }
}

pub(crate) async fn run(
    store: &SqliteStore,
    controller: NodeActor,
    replicated: bool,
    catalogue: Option<ImportCatalogue>,
    signal: Option<&ChangeSignal>,
) {
    let mut reconciler = PlacementReconciler::new(controller);
    let mut ticks = tokio::time::interval(SCAN_INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        for _ in 0..64 {
            if !matches!(
                reconciler
                    .step(store, replicated, catalogue.as_ref(), signal)
                    .await,
                Ok(true)
            ) {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::images::{IMAGE_LOOKUP_TIMEOUT, IMAGE_RETRY_INITIAL, MAX_IMAGE_LOOKUPS};
    use super::*;
    use crate::private_file;

    /// A slot held by the restart back-off is logged once when the hold is
    /// first seen and once, with the held time, when it ends; other slots
    /// and repeated scans log nothing.
    #[test]
    fn a_restart_backoff_hold_is_logged_once_when_held_and_once_when_released() {
        let object = |id| Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::from_u128(id),
        };
        let start = std::time::Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let backoff = Hold::of(true, true);
        let mut holds = BackoffHolds::default();
        assert_eq!(holds.note((object(4), 0), None, at(0)), None);
        assert_eq!(
            holds.note((object(4), 0), backoff, at(1)),
            Some(BackoffChange::Held(Hold::Backoff))
        );
        assert_eq!(holds.note((object(4), 0), backoff, at(3)), None);
        assert_eq!(
            holds.note((object(4), 1), backoff, at(3)),
            Some(BackoffChange::Held(Hold::Backoff))
        );
        assert_eq!(
            holds.note((object(4), 0), None, at(13)),
            Some(BackoffChange::Released(
                Hold::Backoff,
                Duration::from_secs(12)
            ))
        );
        assert_eq!(holds.note((object(4), 0), None, at(15)), None);
        assert_eq!(holds.note((object(5), 1), None, at(15)), None);
        assert_eq!(
            holds.note((object(4), 1), None, at(16)),
            Some(BackoffChange::Released(
                Hold::Backoff,
                Duration::from_secs(13)
            ))
        );
        assert!(holds.0.is_empty());
    }

    /// A slot whose restart policy declines another execution (blocked with
    /// no retry time) is a policy hold, named apart from the timed back-off
    /// so it is not read as a wait. It is logged once and ends, with its
    /// own name, only when the slot is no longer blocked.
    #[test]
    fn a_policy_hold_is_named_apart_from_the_restart_backoff() {
        assert_eq!(Hold::of(false, false), None);
        assert_eq!(Hold::of(false, true), None);
        assert_eq!(Hold::of(true, true), Some(Hold::Backoff));
        assert_eq!(Hold::of(true, false), Some(Hold::Policy));
        let object = Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::from_u128(4),
        };
        let start = std::time::Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let policy = Hold::of(true, false);
        let mut holds = BackoffHolds::default();
        let held = holds.note((object, 0), policy, at(0)).unwrap();
        assert_eq!(held, BackoffChange::Held(Hold::Policy));
        assert_eq!(hold_condition(&held), "control_restart_policy_held");
        assert_eq!(holds.note((object, 0), policy, at(60)), None);
        let released = holds.note((object, 0), None, at(90)).unwrap();
        assert_eq!(
            released,
            BackoffChange::Released(Hold::Policy, Duration::from_secs(90))
        );
        assert_eq!(hold_condition(&released), "control_restart_policy_released");
        // A hold that changes kind starts again under the new name.
        holds.note((object, 1), Hold::of(true, true), at(0));
        let changed = holds.note((object, 1), policy, at(5)).unwrap();
        assert_eq!(hold_condition(&changed), "control_restart_policy_held");
        assert_eq!(
            hold_condition(&BackoffChange::Held(Hold::Backoff)),
            "control_restart_backoff_held"
        );
        assert_eq!(
            hold_condition(&BackoffChange::Released(Hold::Backoff, Duration::ZERO)),
            "control_restart_backoff_released"
        );
    }

    /// The offer milestone says whether it hands back the old permit for
    /// cleanup or offers the new one, and for a start whether this
    /// controller reserved the host or the slot kept its reservation.
    #[test]
    fn an_offer_names_its_purpose_and_reservation() {
        assert_eq!(Offer::Cleanup.fields(), ("cleanup", None));
        assert_eq!(
            Offer::Start {
                reserved_here: true
            }
            .fields(),
            ("start", Some("new"))
        );
        assert_eq!(
            Offer::Start {
                reserved_here: false
            }
            .fields(),
            ("start", Some("kept"))
        );
    }

    #[test]
    fn visits_highest_retiring_slot_before_desired_replicas() {
        let controller = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        let object = Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::from_u128(4),
        };
        let mut reconciler = PlacementReconciler::new(controller);
        reconciler.current = Some((object, 0, 2, Some(4)));
        assert_eq!(reconciler.next_slot(), Some((object, 4)));
        assert_eq!(reconciler.next_slot(), Some((object, 0)));
        assert_eq!(reconciler.next_slot(), Some((object, 1)));
        assert_eq!(reconciler.next_slot(), None);
    }
    fn image_work(id: u128) -> ImageWork {
        ImageWork {
            object: Object {
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(2),
                        project_id: Uuid::from_u128(3),
                    },
                    resource_kind: PermanentKind::Service,
                },
                id: Uuid::from_u128(id),
            },
            generation: 1,
            replicas: 1,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn image_retries_double_to_the_cap_and_reset() {
        let mut images = ImageResolutions::default();
        let work = image_work(4);
        for seconds in [4, 8, 16, 32, 60, 60] {
            assert!(images.eligible(work));
            images.failed(work);
            assert!(!images.eligible(work));
            assert!(images.eligible(image_work(5)));
            let delay = Duration::from_secs(seconds);
            tokio::time::advance(delay - Duration::from_millis(1)).await;
            assert!(!images.eligible(work));
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        // A successful pin forgets failure history.
        images.forget(work.object);
        images.failed(work);
        assert_eq!(images.retries[&work.object].delay, IMAGE_RETRY_INITIAL);
        // An edited spec is ready immediately, even after a failure.
        for edited in [
            ImageWork {
                generation: 2,
                ..work
            },
            ImageWork {
                replicas: 2,
                ..work
            },
        ] {
            images.failed(work);
            assert!(images.eligible(edited));
            images.failed(edited);
            assert_eq!(images.retries[&work.object].delay, IMAGE_RETRY_INITIAL);
        }
        images.end_scan();
        images.end_scan();
        assert!(images.retries.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn image_lookup_pool_limits_duplicates_and_total_in_flight() {
        let mut images = ImageResolutions::default();
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        for id in 4..4 + MAX_IMAGE_LOOKUPS as u128 {
            let work = image_work(id);
            assert!(images.eligible(work));
            let started = started.clone();
            images.spawn(
                work,
                bounded_image_lookup(async move {
                    started.send(id).unwrap();
                    std::future::pending().await
                }),
            );
            assert!(!images.eligible(work));
        }
        for _ in 0..MAX_IMAGE_LOOKUPS {
            starts.recv().await.unwrap();
        }
        let extra = image_work(99);
        assert!(!images.eligible(extra));
        assert_eq!(images.tasks.len(), MAX_IMAGE_LOOKUPS);
        tokio::time::advance(IMAGE_LOOKUP_TIMEOUT).await;
        tokio::task::yield_now().await;
        let (_, result) = images.finish().expect("hung lookup must time out");
        assert!(result.is_none());
        assert!(images.eligible(extra));
    }

    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn imports_are_private_scoped_and_digest_pinned() {
        let directory = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let file = directory.path().join("imports.json");
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(5),
            project_id: Uuid::from_u128(6),
        };
        let other = ProjectScope {
            project_id: Uuid::from_u128(7),
            ..project
        };
        let image = Uuid::from_u128(8);
        let row = |reference: &str| serde_json::json!({ "project": project, "imageId": image, "reference": reference });
        let digest = format!("registry.example/hello@sha256:{}", "ab".repeat(32));
        let write =
            |rows| private_file::write(&file, &serde_json::to_vec(&rows).unwrap(), true).unwrap();
        write(vec![row(&digest)]);
        let imports = ImportCatalogue::open(&file, directory.path()).unwrap();
        assert!(imports.imports.contains_key(&(project, image)));
        assert!(!imports.imports.contains_key(&(other, image)));
        // The resolution directory must have a trusted parent even if it already exists.
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o770)).unwrap();
        assert!(ImportCatalogue::open(&file, directory.path()).is_err());
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(ImportCatalogue::open(&file, directory.path()).is_err());
        write(vec![row(&digest), row(&digest)]);
        assert!(ImportCatalogue::open(&file, directory.path()).is_err());
        write(vec![row("registry.example/hello:latest")]);
        assert!(ImportCatalogue::open(&file, directory.path()).is_err());
    }
}
