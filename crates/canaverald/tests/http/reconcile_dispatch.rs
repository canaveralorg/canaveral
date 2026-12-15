//! The local reconciler through the shared dispatcher: receipts, conditional
//! writes, project watches, lost replies and the local lane's failure cases.
//! Virtual machines only: the local lane runs no services.

use super::reconcile_cases::{
    commit, engine_steps, inspect_execution, Fake, Fault, ReconcileFixture,
};
use super::*;
use canaverald::{
    reconcile::{AttachmentCall, ExecutionPath, FakeAttachments, ReconcileError, ReconcileStep},
    workload_host::{DriverOperation, DriverStep, Execution},
};
use std::collections::BTreeMap;

/// Which mutation kinds lose their reply, and how many times each.
type Losses = BTreeMap<&'static str, u32>;

fn kind(mutation: &Mutation) -> Option<&'static str> {
    Some(match mutation {
        Mutation::AssignPermanent { .. } => "AssignPermanent",
        Mutation::PermitPermanentReport { .. } => "PermitPermanentReport",
        Mutation::UpdatePermanentRun {
            update: PermanentRunUpdate::MarkDispatched { .. },
            ..
        } => "MarkDispatched",
        Mutation::UpdatePermanentRun { .. } => "UpdatePermanentRun",
        Mutation::EditPermanent { .. } => "EditPermanent",
        _ => return None,
    })
}

/// Forwards every call to the fixture's store, records each proposal with
/// its committed outcome and drops scripted replies after the commit.
struct Recorder<'a> {
    store: &'a MemoryStore,
    log: Mutex<Vec<(CommandV2, Applied)>>,
    losses: Mutex<Losses>,
}

impl<'a> Recorder<'a> {
    fn new(store: &'a MemoryStore, losses: &[(&'static str, u32)]) -> Self {
        Self {
            store,
            log: Mutex::new(Vec::new()),
            losses: Mutex::new(losses.iter().copied().collect()),
        }
    }

    fn entries(&self, name: &str) -> Vec<(CommandV2, Applied)> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(command, _)| kind(&command.mutation) == Some(name))
            .cloned()
            .collect()
    }
}

impl Store for Recorder<'_> {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        let Command::V2(ref body) = command;
        let body = body.clone();
        let outcome = self.store.propose(command).await?;
        let Outcome::V1(ref applied) = outcome;
        self.log
            .lock()
            .unwrap()
            .push((body.clone(), applied.clone()));
        if let Some(name) = kind(&body.mutation) {
            if let Some(left) = self.losses.lock().unwrap().get_mut(name) {
                if *left > 0 {
                    *left -= 1;
                    return Err(StoreError::Unavailable);
                }
            }
        }
        Ok(outcome)
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.store.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.store.changes(scope, cursor).await
    }
}

/// Commits `edit` through the fixture's owner once, right after the first
/// proposal that `when` selects commits (or before it, with `before`).
struct EditAround<'a> {
    fixture: &'a ReconcileFixture,
    when: fn(&Mutation) -> bool,
    before: bool,
    edited: std::sync::atomic::AtomicBool,
}

impl<'a> EditAround<'a> {
    fn new(fixture: &'a ReconcileFixture, when: fn(&Mutation) -> bool, before: bool) -> Self {
        Self {
            fixture,
            when,
            before,
            edited: false.into(),
        }
    }

    async fn edit(&self) {
        let resource = self.fixture.view().await.unwrap().resource;
        commit(
            &self.fixture.store,
            self.fixture.owner,
            Mutation::EditPermanent {
                object: self.fixture.object,
                patch: json!({"name":"edited"}),
                manager: PermanentManager::Direct,
            },
            Some(resource.version),
        )
        .await;
    }

    fn edited(&self) -> bool {
        self.edited.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Store for EditAround<'_> {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        let Command::V2(ref body) = command;
        let selected = (self.when)(&body.mutation) && !self.edited();
        if selected && self.before {
            self.edited
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.edit().await;
        }
        let outcome = self.fixture.store.propose(command).await?;
        if selected && !self.before && !matches!(outcome, Outcome::V1(Applied::Rejected(_))) {
            self.edited
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.edit().await;
        }
        Ok(outcome)
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.fixture.store.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.fixture.store.changes(scope, cursor).await
    }
}

async fn ledger(f: &ReconcileFixture) -> CapacityLedger {
    let View::CapacityLedger(ledger) = f
        .read_as(Actor::Internal, QueryKind::CapacityLedger { node: f.node })
        .await
    else {
        panic!("no ledger");
    };
    ledger
}

/// Every engine call the fake driver received, by permit.
fn engine_calls(fake: &Fake) -> BTreeMap<Version, Vec<DriverOperation>> {
    fake.0
        .lock()
        .unwrap()
        .iter()
        .map(|(permit, engine)| (*permit, engine.calls.clone()))
        .collect()
}

/// The invariants every local lane case keeps: at most one Create per
/// operation ID and per permit, and no attachment ensured (so no Create or
/// Start) for a permit while an earlier permit of the slot is unreleased.
fn audit(f: &ReconcileFixture, attachments: &FakeAttachments) {
    let mut creates = BTreeSet::new();
    for (permit, calls) in engine_calls(&f.fake) {
        let created: Vec<_> = calls
            .iter()
            .filter(|call| call.step == DriverStep::Create)
            .collect();
        assert!(created.len() <= 1, "permit {permit} created twice");
        for call in created {
            assert!(creates.insert(call.id), "operation {} reused", call.id);
        }
    }
    let calls = attachments.calls();
    for (index, call) in calls.iter().enumerate() {
        let AttachmentCall::Ensure(work) = call else {
            continue;
        };
        for earlier in calls[..index].iter().filter_map(|call| match call {
            AttachmentCall::Ensure(other) if other.permit.id < work.permit.id => Some(*other),
            _ => None,
        }) {
            assert!(
                calls[..index].contains(&AttachmentCall::Release(earlier)),
                "permit {} ensured before permit {} was released",
                work.permit.id,
                earlier.permit.id
            );
        }
    }
}

fn update_run(mutation: &Mutation) -> bool {
    matches!(mutation, Mutation::UpdatePermanentRun { .. })
}

fn first_mark(mutation: &Mutation) -> bool {
    matches!(
        mutation,
        Mutation::UpdatePermanentRun {
            update: PermanentRunUpdate::MarkDispatched {
                unstarted: true,
                ..
            },
            ..
        }
    )
}

/// The resource version an `UpdatePermanentRun` commit reports.
fn receipt_version(applied: &Applied) -> Option<Version> {
    match applied {
        Applied::PermanentReceipt { version } => Some(*version),
        Applied::Resource(Resource::Permanent(resource)) => Some(resource.version),
        _ => None,
    }
}

fn observation(mutation: &Mutation) -> bool {
    matches!(
        mutation,
        Mutation::UpdatePermanentRun {
            update: PermanentRunUpdate::Observe(_),
            ..
        }
    )
}

/// Each `UpdatePermanentRun` commit that changes the resource or its run
/// returns the version it left, and the reconciler's next run proposal is
/// conditional on exactly that version. An observation that changes
/// nothing commits as `Empty` and leaves the version where it was.
#[tokio::test]
async fn observation_commits_return_receipts_that_the_next_proposal_matches() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();
    let mut controller = f.with_attachments(&attachments);
    let store = Recorder::new(&f.store, &[]);
    for _ in 0..24 {
        controller.step(&store).await.unwrap();
    }
    let view = f.view().await.unwrap();
    assert_eq!(view.resource.observed[0].state, ReplicaState::Ready);
    let log = store.log.lock().unwrap().clone();
    let mut receipts = 0;
    let mut expected = None;
    for (command, applied) in &log {
        if !update_run(&command.mutation) {
            // Another kind of commit may move the version.
            expected = None;
            continue;
        }
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        let if_match = command.if_match.expect("run updates are conditional");
        if let Some(version) = expected {
            assert_eq!(if_match, version, "{command:?}");
        }
        match receipt_version(applied) {
            Some(version) => {
                assert!(version >= if_match);
                receipts += 1;
                expected = Some(version);
            }
            None => {
                assert_eq!(*applied, Applied::Empty, "{command:?}");
                expected = Some(if_match);
            }
        }
    }
    assert!(
        log.iter()
            .filter(|(command, applied)| observation(&command.mutation)
                && receipt_version(applied).is_some())
            .count()
            >= 1,
        "no observation receipt"
    );
    assert!(receipts >= 1);
    assert_eq!(expected, Some(view.resource.version));
    audit(&f, &attachments);
}

/// Proposes the first observation that `when` selects twice: a duplicate
/// writer commits it first, so the reconciler's own conditional write
/// carries a stale version.
struct DuplicateObservation<'a> {
    store: &'a MemoryStore,
    duplicated: std::sync::atomic::AtomicBool,
}

impl Store for DuplicateObservation<'_> {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        let Command::V2(ref body) = command;
        if observation(&body.mutation)
            && !self
                .duplicated
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let Outcome::V1(applied) = self.store.propose(command.clone()).await?;
            assert!(
                matches!(applied, Applied::PermanentReceipt { .. }),
                "{applied:?}"
            );
        }
        self.store.propose(command).await
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.store.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.store.changes(scope, cursor).await
    }
}

/// A live run is fenced by its permit: an edit that lands between the
/// view read and the run update makes the update stale. A detached cleanup
/// run is fenced by its revision: a concurrent write makes the update a
/// version conflict. Neither refused update stages a write or reaches the
/// driver, and the next turn proceeds.
#[tokio::test]
async fn concurrent_write_between_read_and_update_is_refused_without_effect() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();
    let mut controller = f.with_attachments(&attachments);
    let grant = f.grant(&mut controller).await;
    let before = f.view().await.unwrap();
    let store = EditAround::new(&f, update_run, true);
    let result = controller
        .dispatch(&store, grant, ExecutionPath::Local)
        .await;
    assert!(
        matches!(
            result,
            Err(ReconcileError::Rejected(ErrorCode::PermanentReportStale))
        ),
        "{result:?}"
    );
    assert!(store.edited());
    // The run is tracked so it can retire, but the refused dispatch staged
    // nothing: no first dispatch, no sample, no report.
    let after = f.view().await.unwrap();
    assert!(before.runs.is_empty());
    assert_eq!(after.runs.len(), 1);
    assert_eq!(after.runs[0].work, grant);
    assert_eq!(after.runs[0].first_dispatch, None);
    assert_eq!(after.runs[0].sample, None);
    assert_eq!(after.resource.observed, before.resource.observed);
    assert_eq!(after.resource.generation, before.resource.generation + 1);
    assert_eq!(ledger(&f).await.reservations.len(), 1);
    assert!(f.fake.0.lock().unwrap().is_empty(), "the driver was called");
    assert_eq!(attachments.calls(), [AttachmentCall::Ensure(grant)]);
    // The next turns proceed from the edited intent.
    f.passes(&mut controller, 48).await;
    let view = f.view().await.unwrap();
    assert_ne!(view.permit, Some(grant.permit));
    assert_eq!(view.resource.observed[0].state, ReplicaState::Ready);
    assert!(engine_steps(&f, grant).is_empty());
    audit(&f, &attachments);

    // A detached cleanup run: fenced, then its resource removed.
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();
    let mut controller = f.with_attachments(&attachments);
    let work = f.grant(&mut controller).await;
    f.passes(&mut controller, 16).await;
    let actor = Actor::Node(f.node);
    commit(
        &f.store,
        actor,
        Mutation::FencePermanentExecution {
            object: f.object,
            replica: 0,
            permit_id: work.permit.id,
        },
        None,
    )
    .await;
    f.delete().await;
    commit(
        &f.store,
        actor,
        Mutation::Unassign {
            node: f.node,
            expected_revision: ledger(&f).await.revision,
            workload_id: permanent_assignment(f.object, 0),
        },
        None,
    )
    .await;
    commit(
        &f.store,
        actor,
        Mutation::ConfirmPermanentRemoval { object: f.object },
        None,
    )
    .await;
    let cleanup = QueryKind::PermanentCleanupRun { work };
    let View::PermanentCleanupRun { revision, .. } = f.read(cleanup.clone()).await.unwrap() else {
        panic!("no detached run");
    };
    let store = DuplicateObservation {
        store: &f.store,
        duplicated: false.into(),
    };
    let result = controller.step(&store).await;
    assert!(
        matches!(
            result,
            Err(ReconcileError::Rejected(ErrorCode::VersionConflict))
        ),
        "{result:?}"
    );
    // Only the duplicate writer's observation was committed, and no effect
    // reached the engine.
    let View::PermanentCleanupRun {
        revision: after, ..
    } = f.read(cleanup).await.unwrap()
    else {
        panic!("no detached run");
    };
    assert_eq!(after, revision + 1);
    assert_eq!(
        engine_steps(&f, work),
        [DriverStep::Create, DriverStep::Start]
    );
    // The next turns proceed and clean the run up.
    f.passes(&mut controller, 24).await;
    assert_eq!(
        engine_steps(&f, work),
        [
            DriverStep::Create,
            DriverStep::Start,
            DriverStep::Stop,
            DriverStep::Destroy
        ]
    );
    assert!(matches!(
        f.read(QueryKind::PermanentRunScan { after: None })
            .await
            .unwrap(),
        View::PermanentRunScan { work: None, .. }
    ));
    audit(&f, &attachments);
}

#[tokio::test]
async fn project_watch_sees_dispatcher_changes_in_commit_order() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let View::Me(me) = f.read_as(f.owner, QueryKind::Me).await else {
        panic!("no account");
    };
    let person = session(&f.store, me.account.id).await;
    let mut controller = f.reconciler();
    let execution = f.grant(&mut controller).await;
    let holds = controller.holds();
    // Hold the first Start so the watch opens before the dispatcher's
    // remaining changes.
    f.fake.change(execution, |engine| {
        engine.fault = Some((DriverStep::Start, Fault::Indeterminate));
    });
    let object = f.object;
    let project = object.collection.project().unwrap();
    let fake = f.fake.clone();
    let directory = f.directory;
    let store = Arc::new(f.store);
    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, wait) = oneshot::channel();
    let daemon = tokio::spawn(canaverald::serve_with_workloads(
        listener,
        store.clone(),
        async {
            let _ = wait.await;
        },
        None,
        controller,
    ));
    let held = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(held) = holds.read(execution).await.unwrap() {
                break held;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no hold");
    let path = format!(
        "/watch?scope=project&organisationId={}&projectId={}",
        project.organisation_id, project.project_id
    );
    let mut request = format!("ws://{address}/api/v1{path}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("sec-websocket-protocol", PROTOCOL.parse().unwrap());
    request.headers_mut().insert(
        "authorization",
        person.auth.0.clone().unwrap().parse().unwrap(),
    );
    let (mut ws, _) = connect_async(request).await.unwrap();
    fake.change(execution, |engine| engine.unknown = None);
    assert!(holds.clear(held).await.unwrap());

    let mut versions = Vec::new();
    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = frame(&mut ws).await;
            if event["type"] != "upsert" || event["subject"]["id"] != object.id.to_string() {
                continue;
            }
            let resource = &event["resource"];
            assert!(resource.get("conditions").is_some(), "{event}");
            assert!(resource.get("observed").is_some(), "{event}");
            assert!(
                !event.to_string().contains("output"),
                "the watch carried output: {event}"
            );
            versions.push(event["resourceVersion"].as_u64().unwrap());
            if resource["observed"]
                .as_array()
                .is_some_and(|observed| observed.iter().any(|report| report["state"] == "ready"))
            {
                break resource.clone();
            }
        }
    })
    .await
    .expect("the watch never showed the replica ready");
    assert!(
        versions.windows(2).all(|pair| pair[0] < pair[1]),
        "{versions:?}"
    );
    let current = inspect_execution(&*store, f.node, object).await.unwrap();
    assert!(*versions.last().unwrap() <= current.resource.version);
    assert_eq!(ready["generation"], current.resource.generation);
    drop(ws);
    stop.send(()).unwrap();
    daemon.await.unwrap().unwrap();
    drop(directory);
}

#[tokio::test]
async fn lost_replies_replay_the_recorded_outcome() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();
    let mut controller = f.with_attachments(&attachments);
    let store = Recorder::new(
        &f.store,
        &[
            ("AssignPermanent", 1),
            ("PermitPermanentReport", 1),
            ("MarkDispatched", 1),
        ],
    );
    for _ in 0..24 {
        controller.step(&store).await.unwrap();
    }
    let view = f.view().await.unwrap();
    assert_eq!(view.resource.observed[0].state, ReplicaState::Ready);
    for name in ["AssignPermanent", "PermitPermanentReport", "MarkDispatched"] {
        let entries = store.entries(name);
        // The lost reply and its retry under the same operation ID.
        let (first, retry) = (&entries[0], &entries[1]);
        assert!(first.0.operation.is_some(), "{name}");
        assert_eq!(first.0, retry.0, "{name}");
        assert_eq!(first.1, retry.1, "{name}");
        assert!(!matches!(first.1, Applied::Rejected(_)), "{name}");
    }
    assert_eq!(ledger(&f).await.reservations.len(), 1);
    let permit = view.permit.unwrap();
    assert_eq!(
        engine_calls(&f.fake).keys().copied().collect::<Vec<_>>(),
        [permit.id]
    );
    let work = Execution {
        object: f.object,
        replica: 0,
        permit,
    };
    let creates: Vec<_> = engine_calls(&f.fake)[&permit.id]
        .iter()
        .filter(|call| call.step == DriverStep::Create)
        .copied()
        .collect();
    assert_eq!(creates.len(), 1);
    assert_eq!(view.runs[0].work, work);
    assert_eq!(view.runs[0].first_dispatch, Some(creates[0].id));
    audit(&f, &attachments);
}

#[tokio::test]
async fn stale_grant_after_mark_never_reaches_the_driver() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();
    let mut controller = f.with_attachments(&attachments);
    let grant = f.grant(&mut controller).await;
    let store = EditAround::new(&f, first_mark, false);
    assert!(matches!(
        controller
            .dispatch(&store, grant, ExecutionPath::Local)
            .await,
        Err(ReconcileError::Rejected(ErrorCode::PermanentReportStale))
    ));
    assert!(store.edited());
    assert!(
        f.view().await.unwrap().runs[0].first_dispatch.is_some(),
        "the first dispatch was committed before the edit"
    );
    f.passes(&mut controller, 64).await;
    let view = f.view().await.unwrap();
    assert_ne!(view.permit, Some(grant.permit));
    assert_eq!(view.resource.observed[0].state, ReplicaState::Ready);
    assert!(view.runs.iter().all(|run| run.work != grant));
    // The old permit's Create never reached the engine.
    assert!(engine_calls(&f.fake)
        .get(&grant.permit.id)
        .is_none_or(Vec::is_empty));
    let calls = attachments.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| **call == AttachmentCall::Ensure(grant))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| **call == AttachmentCall::Release(grant))
            .count(),
        1
    );
    audit(&f, &attachments);
}

#[tokio::test]
async fn partial_reservation_with_lost_replies_recovers_after_restart() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();

    // Both replies of the reservation are lost: the commit stands.
    let store = Recorder::new(&f.store, &[("AssignPermanent", 2)]);
    let mut controller = f.with_attachments(&attachments);
    assert!(matches!(
        controller.step(&store).await,
        Err(ReconcileError::Store(StoreError::Unavailable))
    ));
    drop(controller);
    let reserved = f.view().await.unwrap();
    assert!(reserved.reservation.is_some());
    assert!(reserved.permit.is_none());
    assert_eq!(ledger(&f).await.reservations.len(), 1);

    // A restarted reconciler over the same journal loses both permit replies.
    let store = Recorder::new(&f.store, &[("PermitPermanentReport", 2)]);
    let mut controller = f.with_attachments(&attachments);
    let mut lost = false;
    for _ in 0..4 {
        match controller.step(&store).await {
            Err(ReconcileError::Store(StoreError::Unavailable)) => {
                lost = true;
                break;
            }
            other => {
                other.unwrap();
            }
        }
    }
    assert!(lost);
    assert!(store.entries("AssignPermanent").is_empty());
    drop(controller);
    let permitted = f.view().await.unwrap();
    let permit = permitted.permit.expect("the permit commit stands");
    assert!(f.fake.0.lock().unwrap().is_empty());
    assert!(attachments.calls().is_empty());

    // A second restart resumes with one reservation, one permit, one Create.
    let mut controller = f.with_attachments(&attachments);
    f.passes(&mut controller, 24).await;
    let view = f.view().await.unwrap();
    assert_eq!(view.permit, Some(permit));
    assert_eq!(view.resource.observed[0].state, ReplicaState::Ready);
    assert_eq!(ledger(&f).await.reservations.len(), 1);
    assert_eq!(
        engine_calls(&f.fake).keys().copied().collect::<Vec<_>>(),
        [permit.id]
    );
    assert_eq!(
        engine_steps(
            &f,
            Execution {
                object: f.object,
                replica: 0,
                permit
            }
        ),
        [DriverStep::Create, DriverStep::Start]
    );
    audit(&f, &attachments);
}

#[tokio::test]
async fn uncertain_stop_holds_until_definite_evidence() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();
    let mut controller = f
        .with_attachments(&attachments)
        .with_driver_timeout(Duration::from_millis(50));
    let grant = f.grant(&mut controller).await;
    f.passes(&mut controller, 16).await;
    assert_eq!(
        f.view().await.unwrap().resource.observed[0].state,
        ReplicaState::Ready
    );
    f.fake.change(grant, |engine| {
        engine.fault = Some((DriverStep::Stop, Fault::Timeout));
    });
    f.delete().await;
    let mut held = false;
    for _ in 0..16 {
        if controller.step(&f.store).await.unwrap() == ReconcileStep::Held(DriverStep::Stop) {
            held = true;
            break;
        }
    }
    assert!(held, "the uncertain Stop was not held");
    let view = f.view().await.expect("the resource stays charged");
    let run = view.runs.iter().find(|run| run.work == grant).unwrap();
    assert_eq!(run.hold, Some(PermanentHold::Stop));
    let version = view.resource.version;
    let pending = controller.hold(&f.store, grant).await.unwrap().unwrap();
    assert_eq!(pending.step, DriverStep::Stop);
    // Further turns keep the hold and send nothing new.
    for _ in 0..8 {
        let step = controller.step(&f.store).await.unwrap();
        assert!(
            matches!(
                step,
                ReconcileStep::Held(DriverStep::Stop) | ReconcileStep::Idle
            ),
            "{step:?}"
        );
    }
    assert_eq!(
        engine_steps(&f, grant),
        [DriverStep::Create, DriverStep::Start]
    );
    let view = f.view().await.unwrap();
    assert_eq!(view.resource.version, version);
    assert_eq!(ledger(&f).await.reservations.len(), 1);

    // Definite evidence: the engine resolves the operation, the operator
    // clears the hold, and cleanup finishes with one Destroy.
    f.fake.change(grant, |engine| engine.unknown = None);
    assert!(controller.clear_hold(&f.store, pending).await.unwrap());
    f.passes(&mut controller, 32).await;
    assert_eq!(f.view().await, None);
    let steps = engine_steps(&f, grant);
    assert_eq!(steps.first(), Some(&DriverStep::Create));
    assert_eq!(
        steps
            .iter()
            .filter(|step| **step == DriverStep::Destroy)
            .count(),
        1
    );
    assert_eq!(steps.last(), Some(&DriverStep::Destroy));
    assert!(!engine_calls(&f.fake)[&grant.permit.id].contains(&pending));
    audit(&f, &attachments);
}

#[tokio::test]
async fn late_absence_for_an_old_permit_cannot_clean_the_replacement() {
    let f = ReconcileFixture::build(true, 100).await;
    f.create(permanent_spec(PermanentKind::Vm)).await;
    let attachments = FakeAttachments::default();
    let mut controller = f.with_attachments(&attachments);
    let old = f.grant(&mut controller).await;
    f.passes(&mut controller, 16).await;
    let resource = f.view().await.unwrap().resource;
    commit(
        &f.store,
        f.owner,
        Mutation::EditPermanent {
            object: f.object,
            patch: json!({"name":"replacement"}),
            manager: PermanentManager::Direct,
        },
        Some(resource.version),
    )
    .await;
    f.passes(&mut controller, 64).await;
    let before = f.view().await.unwrap();
    let replacement = Execution {
        object: f.object,
        replica: 0,
        permit: before.permit.unwrap(),
    };
    assert_ne!(replacement, old);
    assert_eq!(before.resource.observed[0].state, ReplicaState::Ready);
    assert_eq!(before.resource.observed[0].permit_id, replacement.permit.id);

    // A late Absent sample and a late Cleaned for the old permit.
    for update in [
        PermanentRunUpdate::Observe(PermanentObservation {
            sequence: 1_000,
            exits: 0,
            restarts: 0,
            state: PermanentObservationState::Absent,
            uncertain_if_live: false,
        }),
        PermanentRunUpdate::Cleaned,
    ] {
        let Outcome::V1(applied) = f
            .store
            .propose(Command::V2(CommandV2 {
                actor: Actor::Node(f.node),
                at: 0,
                if_match: Some(before.resource.version),
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(b"late sample"),
                }),
                mutation: Mutation::UpdatePermanentRun { work: old, update },
            }))
            .await
            .unwrap();
        assert!(matches!(applied, Applied::Rejected(_)), "{applied:?}");
    }
    let after = f.view().await.unwrap();
    assert_eq!(after.resource.version, before.resource.version);
    assert_eq!(after.runs, before.runs);
    assert!(after.runs.iter().any(|run| run.work == replacement));
    assert_eq!(after.resource.observed, before.resource.observed);
    f.passes(&mut controller, 8).await;
    assert_eq!(
        engine_steps(&f, replacement),
        [DriverStep::Create, DriverStep::Start]
    );
    assert_eq!(
        engine_steps(&f, old),
        [
            DriverStep::Create,
            DriverStep::Start,
            DriverStep::Stop,
            DriverStep::Destroy
        ]
    );
    audit(&f, &attachments);
}

async fn local_host(f: &ReconcileFixture) -> Node {
    let View::Resource(Resource::Node(host)) = f
        .store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LocalNode {
                node_id: f.node.node_id,
            },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing local node")
    };
    host
}

/// Give the fixture's node the volume role and disk, then create, place and
/// provision `volume`.
async fn provisioned_volume(f: &ReconcileFixture, volume: Object, copy_id: Uuid) {
    let actor = Actor::Node(f.node);
    let node = local_host(f).await;
    commit(
        &f.store,
        actor,
        Mutation::ReportInventory {
            node_id: f.node.node_id,
            incarnation: f.node.incarnation,
            inventory: NodeInventory {
                reported_at: node.inventory.reported_at + 1,
                disk: Some(DiskInventory {
                    total_bytes: 8192,
                    available_bytes: 8192,
                }),
                ..node.inventory
            },
        },
        None,
    )
    .await;
    let node = local_host(f).await;
    let mut roles = node.cluster.roles.clone();
    roles.host.insert(HostRole::Volume);
    commit(
        &f.store,
        f.owner,
        Mutation::ConfigureNode {
            node: f.node,
            name: None,
            roles: Some(roles),
            tenancy: None,
            budgets: Some(NodeBudgets {
                volume_bytes: 8192,
                ..node.cluster.budgets
            }),
        },
        Some(node.version),
    )
    .await;
    commit(
        &f.store,
        f.owner,
        Mutation::CreateVolume {
            object: volume,
            spec: VolumeSpec {
                size_bytes: 4096,
                placement: VolumePlacement::Scheduled,
            },
        },
        None,
    )
    .await;
    let View::VolumeAllocation(Some(plan)) = f
        .read(QueryKind::PlanVolume { object: volume })
        .await
        .unwrap()
    else {
        panic!("no storage placement")
    };
    commit(
        &f.store,
        actor,
        Mutation::AllocateVolume {
            object: volume,
            copy_id,
            node: plan.node,
            expected_ledger: plan.ledger_revision,
        },
        Some(plan.volume_version),
    )
    .await;
    let dispatch = volume_operation(f, volume, copy_id, VolumeOperation::Provision, 1).await;
    finish_volume(
        f,
        volume,
        copy_id,
        dispatch,
        1,
        VolumeEvent::Provisioned { size_bytes: 4096 },
    )
    .await;
}

async fn volume_operation(
    f: &ReconcileFixture,
    volume: Object,
    copy_id: Uuid,
    operation: VolumeOperation,
    epoch: Version,
) -> VolumeDispatch {
    let Outcome::V1(applied) = f
        .store
        .propose(Command::V2(CommandV2 {
            actor: Actor::Node(f.node),
            at: time(),
            if_match: None,
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"volume engine"),
            }),
            mutation: Mutation::BeginVolumeOperation {
                object: volume,
                copy_id,
                generation: 1,
                epoch,
                operation,
            },
        }))
        .await
        .unwrap();
    let Applied::VolumeDispatch(dispatch) = applied else {
        panic!("{applied:?}")
    };
    dispatch
}

async fn finish_volume(
    f: &ReconcileFixture,
    volume: Object,
    copy_id: Uuid,
    dispatch: VolumeDispatch,
    sequence: Version,
    event: VolumeEvent,
) {
    commit(
        &f.store,
        Actor::Node(f.node),
        Mutation::ReportVolume {
            object: volume,
            report: VolumeReport {
                operation_id: dispatch.operation_id,
                copy_id,
                generation: dispatch.generation,
                epoch: dispatch.epoch,
                sequence,
                consumer: dispatch.consumer,
                event,
            },
        },
        None,
    )
    .await;
}

#[tokio::test]
async fn no_second_writer_while_the_old_volume_run_is_held() {
    let f = ReconcileFixture::build(true, 200).await;
    let project = f.object.collection.project().unwrap();
    let volume = volume_object(project, id(7100));
    let copy_id = id(7101);
    provisioned_volume(&f, volume, copy_id).await;
    let mut spec = permanent_spec(PermanentKind::Vm);
    let PermanentConfig::Vm(vm) = &mut spec.workload else {
        unreachable!()
    };
    vm.volumes.push(VolumeRef { id: volume.id });
    f.create(spec).await;
    let attachments = FakeAttachments::default();
    let mut controller = f.with_attachments(&attachments);
    f.passes(&mut controller, 24).await;
    let Ok(View::VolumeCopy {
        copy: Some(copy), ..
    }) = f.read(QueryKind::VolumeCopy { object: volume }).await
    else {
        panic!("missing copy")
    };
    let attach = volume_operation(
        &f,
        volume,
        copy_id,
        VolumeOperation::Attach {
            exposure: VolumeExposure::Descriptor,
        },
        copy.epoch,
    )
    .await;
    finish_volume(&f, volume, copy_id, attach, 2, VolumeEvent::Attached).await;
    f.passes(&mut controller, 24).await;
    let view = f.view().await.unwrap();
    assert_eq!(view.resource.observed[0].state, ReplicaState::Ready);
    let old = Execution {
        object: f.object,
        replica: 0,
        permit: view.permit.unwrap(),
    };

    // Replace the writer while its Stop is uncertain.
    f.fake.change(old, |engine| {
        engine.fault = Some((DriverStep::Stop, Fault::Indeterminate));
    });
    commit(
        &f.store,
        f.owner,
        Mutation::EditPermanent {
            object: f.object,
            patch: json!({"name":"replacement"}),
            manager: PermanentManager::Direct,
        },
        Some(view.resource.version),
    )
    .await;
    f.passes(&mut controller, 48).await;
    let held = f.view().await.unwrap();
    let run = held.runs.iter().find(|run| run.work == old).unwrap();
    assert!(run.retiring);
    assert_eq!(run.hold, Some(PermanentHold::Stop));
    // The replacement gets no Create and no attachment while the old run
    // owes cleanup.
    assert!(held.permit.is_none_or(|permit| permit == old.permit) || !held.runnable);
    assert_eq!(
        engine_calls(&f.fake).keys().copied().collect::<Vec<_>>(),
        [old.permit.id]
    );
    assert!(attachments
        .calls()
        .iter()
        .all(|call| matches!(call, AttachmentCall::Ensure(work) if *work == old)));
    assert_eq!(
        engine_steps(&f, old),
        [DriverStep::Create, DriverStep::Start]
    );
    audit(&f, &attachments);
}

impl ReconcileFixture {
    async fn read_as(&self, actor: Actor, kind: QueryKind) -> View {
        self.store
            .read(Query { actor, at: 0, kind })
            .await
            .unwrap()
            .unwrap()
            .value
    }
}
