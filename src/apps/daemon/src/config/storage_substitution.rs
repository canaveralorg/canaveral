//! The storage host with the driver selected by composition. Every test runs
//! the same committed lifecycle and refusals against the fake root and the
//! real local volume engine.

use super::{local_storage_host, storage_host};
use crate::storage_host::{
    fake::FakeVolumes, local::LocalVolumeDriver, StorageHost, StorageHostError, StorageScan,
    StorageStep, VolumeCall, VolumeDriver, VolumeFault, VolumeHold,
};
use canaveral_domain::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use uuid::Uuid;

#[path = "storage_writer.rs"]
mod writer;

const BLOCK: u64 = 4096;
const LIMITS: canaveral_volume::Limits = canaveral_volume::Limits {
    max_volumes: 8,
    max_receipts: 64,
    max_logical_bytes: 64 * 1024 * 1024,
};

/// Counts the calls that reach a driver, so a test can prove that a refused
/// step made none.
struct Counted<D> {
    inner: D,
    calls: Calls,
}

impl<D: VolumeDriver> VolumeDriver for Counted<D> {
    fn open(&mut self, floors: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
        self.inner.open(floors)
    }

    fn call(
        &mut self,
        call: VolumeCall,
        floor: VolumeEngineFloor,
    ) -> Result<VolumeEvent, VolumeFault> {
        self.calls.lock().unwrap().push(call);
        self.inner.call(call, floor)
    }
}

/// A root that a test can reopen, as after a restart, or lose.
trait Root {
    type Driver: VolumeDriver;
    fn driver_with_limit(&self, max_logical_bytes: u64) -> Self::Driver;
    fn driver(&self) -> Self::Driver {
        self.driver_with_limit(LIMITS.max_logical_bytes)
    }
    /// Replace the root with an empty one, as a restore from an old backup.
    fn lose(&mut self);

    fn host(&self, node: NodeActor) -> StorageHost<Self::Driver> {
        storage_host(node, self.driver())
    }

    fn counted(&self, node: NodeActor) -> (StorageHost<Counted<Self::Driver>>, Calls) {
        let calls = Calls::default();
        let driver = Counted {
            inner: self.driver(),
            calls: Arc::clone(&calls),
        };
        (storage_host(node, driver), calls)
    }
}

type Calls = Arc<Mutex<Vec<VolumeCall>>>;

struct Fake(FakeVolumes);

impl Root for Fake {
    type Driver = FakeVolumes;

    fn driver_with_limit(&self, max_logical_bytes: u64) -> FakeVolumes {
        self.0.reopen(max_logical_bytes)
    }

    fn lose(&mut self) {
        self.0.lose_root();
    }
}

struct Local {
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
}

impl Local {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        // The engine refuses tmpfs, which Linux runners often mount at /tmp.
        #[cfg(target_os = "linux")]
        let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        #[cfg(target_os = "macos")]
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            _directory: directory,
            path,
        }
    }
}

impl Root for Local {
    type Driver = LocalVolumeDriver;

    fn driver_with_limit(&self, max_logical_bytes: u64) -> LocalVolumeDriver {
        LocalVolumeDriver::new(
            self.path.clone(),
            canaveral_volume::Limits {
                max_logical_bytes,
                ..LIMITS
            },
        )
    }

    fn lose(&mut self) {
        *self = Self::new();
    }

    fn host(&self, node: NodeActor) -> StorageHost<LocalVolumeDriver> {
        local_storage_host(node, self.path.clone(), LIMITS)
    }
}

struct Fixture<S = MemoryStore> {
    store: S,
    node: NodeActor,
    owner: Actor,
    object: Object,
}

async fn apply(
    store: &impl Store,
    actor: Actor,
    mutation: Mutation,
    if_match: Option<Version>,
) -> Applied {
    let Outcome::V1(applied) = store
        .propose(Command::V2(CommandV2 {
            actor,
            at: 1,
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"storage composition fixture"),
            }),
            if_match,
            mutation,
        }))
        .await
        .unwrap();
    applied
}

async fn commit(
    store: &impl Store,
    actor: Actor,
    mutation: Mutation,
    if_match: Option<Version>,
) -> Applied {
    let applied = apply(store, actor, mutation, if_match).await;
    assert!(
        !matches!(
            applied,
            Applied::Rejected(_) | Applied::PermanentVersionConflict { .. }
        ),
        "{applied:?}"
    );
    applied
}

impl Fixture {
    async fn new() -> Self {
        Self::with_store(MemoryStore::default()).await
    }
}

impl<S: Store> Fixture<S> {
    async fn with_store(store: S) -> Self {
        let setup = CredentialKind::Setup
            .verifier(&CredentialKind::Setup.generate().unwrap())
            .unwrap();
        let Applied::Resource(Resource::Node(local)) = commit(
            &store,
            Actor::Internal,
            Mutation::Initialise {
                control_only: false,
                lab_loss_timing: false,
                protected_host_failover: false,
                installation_id: Uuid::from_u128(10),
                node_id: Uuid::from_u128(11),
                installation_name: "Canaveral".into(),
                node_name: "fixture".into(),
                inventory: NodeInventory {
                    platform: HostPlatform::Linux,
                    architecture: "aarch64".into(),
                    logical_cpus: 2,
                    memory_bytes: 4096,
                    disk: Some(DiskInventory {
                        total_bytes: 1 << 30,
                        available_bytes: 1 << 30,
                    }),
                    os_name: None,
                    os_version: None,
                    health: None,
                    gpu_memory_bytes: None,
                    virtualisation: None,
                    reported_at: 1,
                },
                operator_setup: SetupGrant {
                    id: Uuid::from_u128(12),
                    verifier: setup,
                    expires_at: 1801,
                },
            },
            None,
        )
        .await
        else {
            panic!("bootstrap did not create its node");
        };
        let node = NodeActor {
            node_id: local.id,
            incarnation: local.cluster.incarnation,
        };
        let account_id = setup.setup_account_id();
        commit(
            &store,
            Actor::Setup(setup),
            Mutation::RedeemSetup {
                account_id,
                display_name: "Operator".into(),
                password: PasswordHash::prepare("fixture storage password").unwrap(),
            },
            None,
        )
        .await;
        let verifier = CredentialKind::Session
            .verifier(&CredentialKind::Session.generate().unwrap())
            .unwrap();
        let owner = Actor::Session(verifier);
        commit(
            &store,
            Actor::Internal,
            Mutation::SignIn {
                account_id,
                checked_version: 1,
                session_id: Uuid::new_v4(),
                verifier,
                expires_at: 1801,
            },
            None,
        )
        .await;
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        };
        commit(
            &store,
            owner,
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "fixture".into(),
                first_owner_id: Uuid::from_u128(5),
                setup: None,
            },
            None,
        )
        .await;
        commit(
            &store,
            owner,
            Mutation::CreateProject {
                project,
                name: "fixture".into(),
                first_owner_id: Uuid::from_u128(6),
            },
            None,
        )
        .await;
        commit(
            &store,
            owner,
            Mutation::ConfigureNode {
                node,
                name: None,
                roles: Some(NodeRoles {
                    control: true,
                    host: [HostRole::Volume].into(),
                }),
                tenancy: Some(NodeTenancy::Dedicated {
                    organisation_id: project.organisation_id,
                }),
                budgets: Some(NodeBudgets {
                    volume_bytes: 1 << 20,
                    ..NodeBudgets::default()
                }),
            },
            Some(local.version),
        )
        .await;
        let object = volume_object(project, Uuid::from_u128(20));
        commit(
            &store,
            owner,
            Mutation::CreateVolume {
                object,
                spec: VolumeSpec {
                    size_bytes: 2 * BLOCK,
                    placement: VolumePlacement::Scheduled,
                },
            },
            None,
        )
        .await;
        Self {
            store,
            node,
            owner,
            object,
        }
    }

    async fn volume(&self) -> (Volume, Option<(u64, Option<u64>, bool)>) {
        let View::VolumeCopy { volume, copy } = self
            .store
            .read(Query {
                actor: Actor::Node(self.node),
                at: 1,
                kind: QueryKind::VolumeCopy {
                    object: self.object,
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("expected the volume copy view");
        };
        let copy = copy.map(|copy| {
            (
                copy.reserved_bytes,
                copy.observed_bytes,
                copy.dispatch.is_some(),
            )
        });
        (*volume, copy)
    }

    async fn floor(&self) -> Option<VolumeEngineFloor> {
        let View::VolumeEngineFloor(floor) = self
            .store
            .read(Query {
                actor: Actor::Node(self.node),
                at: 1,
                kind: QueryKind::VolumeEngineFloor {
                    volume_id: volume_engine_id(self.object),
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("expected the engine floor view");
        };
        floor
    }

    async fn grow(&self, size_bytes: u64) -> Applied {
        let (volume, _) = self.volume().await;
        apply(
            &self.store,
            self.owner,
            Mutation::GrowVolume {
                object: self.object,
                size_bytes,
            },
            Some(volume.version),
        )
        .await
    }

    async fn delete(&self) {
        let (volume, _) = self.volume().await;
        commit(
            &self.store,
            self.owner,
            Mutation::DeleteVolume {
                object: self.object,
            },
            Some(volume.version),
        )
        .await;
    }

    /// Allocate on this node and provision through `host`.
    async fn provision<D: VolumeDriver>(&self, host: &mut StorageHost<D>) {
        assert!(matches!(
            host.allocate(&self.store, self.object).await.unwrap(),
            StorageStep::Allocated { .. }
        ));
        assert_eq!(
            host.step(&self.store, self.object).await.unwrap(),
            StorageStep::Reported {
                operation: VolumeOperation::Provision,
                event: VolumeEvent::Provisioned {
                    size_bytes: 2 * BLOCK
                },
            }
        );
    }
}

fn grown(size_bytes: u64) -> StorageStep {
    StorageStep::Reported {
        operation: VolumeOperation::Grow,
        event: VolumeEvent::Grown { size_bytes },
    }
}

/// Fails the first matching proposal before it reaches the store.
struct Losing<'a> {
    store: &'a MemoryStore,
    lose: fn(&Mutation) -> bool,
    lost: AtomicUsize,
}

impl Store for Losing<'_> {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        let Command::V2(inner) = &command;
        if (self.lose)(&inner.mutation) && self.lost.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(StoreError::Unavailable);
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

/// Commits the owner's grow just before the host's first dispatch.
struct GrowFirst<'a> {
    fixture: &'a Fixture,
    size_bytes: u64,
    done: AtomicUsize,
}

impl Store for GrowFirst<'_> {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        if matches!(
            &command,
            Command::V2(CommandV2 {
                mutation: Mutation::BeginVolumeOperation { .. },
                ..
            })
        ) && self.done.fetch_add(1, Ordering::Relaxed) == 0
        {
            assert!(matches!(
                self.fixture.grow(self.size_bytes).await,
                Applied::Resource(_)
            ));
        }
        self.fixture.store.propose(command).await
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.fixture.store.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.fixture.store.changes(scope, cursor).await
    }
}

/// Run the installed worker until its change notification exposes the
/// requested size, then shut it down as serve does before closing the store.
async fn drive_to_size<S: Store + 'static>(
    f: Fixture<S>,
    state: &std::path::Path,
    size: u64,
) -> Fixture<S> {
    let store = Arc::new(f.store);
    let signal = crate::watch::ChangeSignal::default();
    let mut changes = signal.subscribe();
    let (stop, receiver) = tokio::sync::watch::channel(());
    let worker = crate::host::NodeIdentity::from_local_replica(f.node).run_local_volumes(
        store.clone(),
        state,
        Some(signal),
        receiver,
    );
    let observe = async {
        loop {
            changes.changed().await.unwrap();
            let View::VolumeCopy { copy, .. } = store
                .read(Query {
                    actor: Actor::Node(f.node),
                    at: 1,
                    kind: QueryKind::VolumeCopy { object: f.object },
                })
                .await
                .unwrap()
                .unwrap()
                .value
            else {
                panic!("missing volume view")
            };
            if copy.is_some_and(|c| c.observed_bytes == Some(size)) {
                stop.send(()).unwrap();
                break;
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(worker, observe);
    })
    .await
    .expect("worker did not report and shut down");
    Fixture {
        store: Arc::into_inner(store).expect("worker retained the daemon store"),
        ..f
    }
}

async fn pinned_fixture<S: Store>(store: S) -> (Fixture<S>, Object) {
    let mut f = Fixture::with_store(store).await;
    let scheduled = f.object;
    f.object = volume_object(f.volume().await.0.project, Uuid::from_u128(21));
    commit(
        &f.store,
        f.owner,
        Mutation::CreateVolume {
            object: f.object,
            spec: VolumeSpec {
                size_bytes: BLOCK,
                placement: VolumePlacement::Local {
                    node_id: f.node.node_id,
                },
            },
        },
        None,
    )
    .await;
    (f, scheduled)
}

#[tokio::test]
async fn control_host_provisions_its_pin_and_recovers_the_same_copy_to_grow() {
    use canaveral_store::{OpenOptions, SqliteStore};

    let state = Local::new();
    let db = state.path.join("store.db");
    let store = SqliteStore::create(
        &db,
        OpenOptions {
            installation_id: Some(Uuid::from_u128(10)),
            node_id: Some(Uuid::from_u128(11)),
        },
    )
    .await
    .unwrap();
    let (f, scheduled) = pinned_fixture(store).await;
    let f = drive_to_size(f, &state.path, BLOCK).await;
    let original = f.volume().await.0.observed.unwrap();
    assert!(!original.attached);
    let marker = f.store.marker();
    f.store.shutdown().await.unwrap();
    let f = Fixture {
        store: SqliteStore::open(&db, marker).await.unwrap(),
        ..f
    };
    assert!(matches!(f.grow(2 * BLOCK).await, Applied::Resource(_)));
    let mut f = drive_to_size(f, &state.path, 2 * BLOCK).await;
    let grown = f.volume().await.0.observed.unwrap();
    assert_eq!(grown.copy_id, original.copy_id);
    assert!(!grown.attached);
    f.object = scheduled;
    assert!(f.volume().await.1.is_none());
    f.store.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_host_requires_its_current_role_and_a_private_root_before_allocating() {
    use super::worker;
    let (f, _) = pinned_fixture(MemoryStore::default()).await;
    let View::Resource(Resource::Node(mut node)) = f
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
    assert!(worker::eligible(&node, f.node));
    let stale = NodeActor {
        incarnation: f.node.incarnation + 1,
        ..f.node
    };
    assert!(!worker::eligible(&node, stale));
    let initial = node.cluster.clone();
    node.cluster.budgets.volume_bytes = 0;
    assert!(!worker::eligible(&node, f.node));
    node.cluster = initial.clone();
    node.cluster.roles.host.clear();
    assert!(!worker::eligible(&node, f.node));
    node.cluster = initial.clone();
    node.cluster.roles.control = false;
    assert!(!worker::eligible(&node, f.node));
    node.cluster = initial.clone();
    node.cluster.placement.draining = true;
    assert!(!worker::eligible(&node, f.node));
    node.cluster = initial;
    node.cluster.placement.fenced = true;
    assert!(!worker::eligible(&node, f.node));

    let root = Local::new();
    let target = Local::new();
    let link = root.path.join("volumes");
    std::os::unix::fs::symlink(&target.path, &link).unwrap();
    let mut host = local_storage_host(f.node, link, LIMITS);
    assert!(!worker::scan(&mut host, &f.store, None).await);
    assert!(f.volume().await.1.is_none());
    assert_eq!(std::fs::read_dir(&target.path).unwrap().count(), 0);
}

async fn discover_local_intent_then_provision_after_restart(root: impl Root) {
    let f = Fixture::new().await;
    let project = f.volume().await.0.project;
    let other = ProjectScope {
        project_id: Uuid::from_u128(30),
        ..project
    };
    commit(
        &f.store,
        f.owner,
        Mutation::CreateProject {
            project: other,
            name: "second".into(),
            first_owner_id: Uuid::from_u128(31),
        },
        None,
    )
    .await;
    // The same public ID in a different project must not confuse discovery.
    let object = volume_object(other, f.object.id);
    commit(
        &f.store,
        f.owner,
        Mutation::CreateVolume {
            object,
            spec: VolumeSpec {
                size_bytes: BLOCK,
                placement: VolumePlacement::Local {
                    node_id: f.node.node_id,
                },
            },
        },
        None,
    )
    .await;
    let (mut host, calls) = root.counted(f.node);
    let unavailable = Losing {
        store: &f.store,
        lose: |mutation| matches!(mutation, Mutation::AllocateVolume { .. }),
        lost: AtomicUsize::new(0),
    };
    // The first project's scheduled volume is not a local pin.
    for _ in 0..5 {
        assert_eq!(
            host.allocate_next_local(&unavailable).await.unwrap(),
            StorageScan::Skipped
        );
    }
    assert!(matches!(
        host.allocate_next_local(&unavailable).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert!(matches!(
        host.allocate_next_local(&f.store).await.unwrap(),
        StorageScan::Visited { object: found, step: StorageStep::Allocated { .. } } if found == object
    ));
    assert!(calls.lock().unwrap().is_empty());
    assert!(f.volume().await.1.is_none());
    drop(host);

    // Starting over neither reserves twice nor needs an ID from the caller.
    let (mut host, calls) = root.counted(f.node);
    for _ in 0..8 {
        assert_eq!(
            host.allocate_next_local(&f.store).await.unwrap(),
            StorageScan::Skipped
        );
    }
    assert_eq!(
        host.allocate_next_local(&f.store).await.unwrap(),
        StorageScan::End
    );
    assert_eq!(
        host.step_next(&f.store).await.unwrap(),
        StorageScan::Visited {
            object,
            step: StorageStep::Reported {
                operation: VolumeOperation::Provision,
                event: VolumeEvent::Provisioned { size_bytes: BLOCK },
            },
        }
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(f.volume().await.1.is_none());
}

async fn provision_grow_restart_and_delete(root: impl Root) {
    let f = Fixture::new().await;
    let mut host = root.host(f.node);
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Unallocated
    );
    f.provision(&mut host).await;
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Idle
    );
    let floor = f.floor().await.unwrap();
    assert_eq!(floor.answered_epoch, Some(1));
    assert!(!floor.deleted && !floor.attach_authorized);

    assert!(matches!(f.grow(4 * BLOCK).await, Applied::Resource(_)));
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        grown(4 * BLOCK)
    );
    let (volume, copy) = f.volume().await;
    assert_eq!(volume.generation, 2);
    assert_eq!(copy, Some((4 * BLOCK, Some(4 * BLOCK), false)));

    // A restarted host opens the same root with the committed floors.
    drop(host);
    let mut host = root.host(f.node);
    assert!(matches!(f.grow(5 * BLOCK).await, Applied::Resource(_)));
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        grown(5 * BLOCK)
    );
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Idle
    );

    f.delete().await;
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Reported {
            operation: VolumeOperation::Delete,
            event: VolumeEvent::Deleted,
        }
    );
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Gone
    );
    assert!(f.floor().await.unwrap().deleted);
    // Stepping a deleted object never opens the driver. Place a different
    // volume so the next open has to receive the retired floor too.
    struct CheckRetired<D>(D, VolumeEngineFloor);
    impl<D: VolumeDriver> VolumeDriver for CheckRetired<D> {
        fn open(&mut self, floors: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
            assert!(floors.contains(&self.1));
            self.0.open(floors)
        }
        fn call(
            &mut self,
            call: VolumeCall,
            floor: VolumeEngineFloor,
        ) -> Result<VolumeEvent, VolumeFault> {
            self.0.call(call, floor)
        }
    }
    let retired = f.floor().await.unwrap();
    let next = Fixture {
        object: Object {
            id: Uuid::from_u128(21),
            ..f.object
        },
        ..f
    };
    commit(
        &next.store,
        next.owner,
        Mutation::CreateVolume {
            object: next.object,
            spec: VolumeSpec {
                size_bytes: 2 * BLOCK,
                placement: VolumePlacement::Scheduled,
            },
        },
        None,
    )
    .await;
    let mut host = storage_host(next.node, CheckRetired(root.driver(), retired));
    next.provision(&mut host).await;
}

async fn restart_discovers_the_copy_and_replays_its_dispatch(root: impl Root) {
    let f = Fixture::new().await;
    let (mut host, first) = root.counted(f.node);
    assert_eq!(host.step_next(&f.store).await.unwrap(), StorageScan::End);
    assert!(matches!(
        host.allocate(&f.store, f.object).await.unwrap(),
        StorageStep::Allocated { .. }
    ));
    let losing = Losing {
        store: &f.store,
        lose: |mutation| matches!(mutation, Mutation::ReportVolume { .. }),
        lost: AtomicUsize::new(0),
    };
    assert!(matches!(
        host.step_next(&losing).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    drop(host);

    // Only the node identity and the persistent root survive the restart.
    let (mut host, calls) = root.counted(f.node);
    let visited = |step| StorageScan::Visited {
        object: f.object,
        step,
    };
    assert_eq!(
        host.step_next(&f.store).await.unwrap(),
        visited(StorageStep::Reported {
            operation: VolumeOperation::Provision,
            event: VolumeEvent::Provisioned {
                size_bytes: 2 * BLOCK
            },
        })
    );
    assert_eq!(first.lock().unwrap().len(), 1);
    assert_eq!(*calls.lock().unwrap(), *first.lock().unwrap());
    assert_eq!(host.step_next(&f.store).await.unwrap(), StorageScan::End);
    assert_eq!(
        host.step_next(&f.store).await.unwrap(),
        visited(StorageStep::Idle)
    );
    assert_eq!(host.step_next(&f.store).await.unwrap(), StorageScan::End);
    f.delete().await;
    assert_eq!(
        host.step_next(&f.store).await.unwrap(),
        visited(StorageStep::Reported {
            operation: VolumeOperation::Delete,
            event: VolumeEvent::Deleted,
        })
    );
    assert_eq!(host.step_next(&f.store).await.unwrap(), StorageScan::End);
    assert_eq!(
        host.step_next(&f.store).await.unwrap(),
        StorageScan::Skipped
    );
    assert_eq!(host.step_next(&f.store).await.unwrap(), StorageScan::End);
    assert_eq!(calls.lock().unwrap().len(), 2);
}

async fn lost_report_replays_the_recorded_answer(root: impl Root) {
    let f = Fixture::new().await;
    let (mut host, calls) = root.counted(f.node);
    assert!(matches!(
        host.allocate(&f.store, f.object).await.unwrap(),
        StorageStep::Allocated { .. }
    ));
    let losing = Losing {
        store: &f.store,
        lose: |mutation| matches!(mutation, Mutation::ReportVolume { .. }),
        lost: AtomicUsize::new(0),
    };
    assert!(matches!(
        host.step(&losing, f.object).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    // The dispatch stays outstanding, so the owner cannot grow meanwhile.
    assert_eq!(f.volume().await.1, Some((2 * BLOCK, None, true)));
    assert_eq!(
        f.grow(4 * BLOCK).await,
        Applied::Rejected(ErrorCode::VolumeWriterBusy)
    );
    assert_eq!(
        host.step(&losing, f.object).await.unwrap(),
        StorageStep::Reported {
            operation: VolumeOperation::Provision,
            event: VolumeEvent::Provisioned {
                size_bytes: 2 * BLOCK
            },
        }
    );
    let calls = calls.lock().unwrap().clone();
    let [first, replay] = calls.as_slice() else {
        panic!("expected one call and its replay, got {calls:?}");
    };
    assert_eq!(first, replay);
    assert_eq!(
        f.volume().await.1,
        Some((2 * BLOCK, Some(2 * BLOCK), false))
    );
    assert!(matches!(f.grow(4 * BLOCK).await, Applied::Resource(_)));
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        grown(4 * BLOCK)
    );
}

async fn lost_grow_and_delete_reports_replay_after_a_restart(root: impl Root) {
    let f = Fixture::new().await;
    let mut host = root.host(f.node);
    f.provision(&mut host).await;
    let lose_report = || Losing {
        store: &f.store,
        lose: |mutation| matches!(mutation, Mutation::ReportVolume { .. }),
        lost: AtomicUsize::new(0),
    };

    // The engine grew the copy and the report never committed.
    assert!(matches!(f.grow(4 * BLOCK).await, Applied::Resource(_)));
    assert!(matches!(
        host.step(&lose_report(), f.object).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert_eq!(f.volume().await.1, Some((4 * BLOCK, Some(2 * BLOCK), true)));
    // A restarted host opens with the floors committed so far and replays
    // the outstanding dispatch by its operation ID.
    drop(host);
    let (mut host, calls) = root.counted(f.node);
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        grown(4 * BLOCK)
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        f.volume().await.1,
        Some((4 * BLOCK, Some(4 * BLOCK), false))
    );

    // The engine deleted the copy and the report never committed. Running
    // the delete again would find nothing to delete; a replay answers as the
    // first run did.
    f.delete().await;
    assert!(matches!(
        host.step(&lose_report(), f.object).await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    drop(host);
    let (mut host, calls) = root.counted(f.node);
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Reported {
            operation: VolumeOperation::Delete,
            event: VolumeEvent::Deleted,
        }
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Gone
    );
    assert!(f.floor().await.unwrap().deleted);
}

async fn out_of_date_dispatch_is_refused_before_the_engine(root: impl Root) {
    let f = Fixture::new().await;
    let (mut host, calls) = root.counted(f.node);
    f.provision(&mut host).await;
    assert!(matches!(f.grow(4 * BLOCK).await, Applied::Resource(_)));
    let racing = GrowFirst {
        fixture: &f,
        size_bytes: 6 * BLOCK,
        done: AtomicUsize::new(0),
    };
    assert_eq!(
        host.step(&racing, f.object).await.unwrap(),
        StorageStep::Rejected(ErrorCode::VolumeReportStale)
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        f.volume().await.1,
        Some((6 * BLOCK, Some(2 * BLOCK), false))
    );
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        grown(6 * BLOCK)
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
}

async fn superseded_incarnation_cannot_step(root: impl Root) {
    let f = Fixture::new().await;
    let mut host = root.host(f.node);
    f.provision(&mut host).await;
    assert!(matches!(f.grow(4 * BLOCK).await, Applied::Resource(_)));
    let other = NodeActor {
        incarnation: f.node.incarnation + 1,
        ..f.node
    };
    let (mut competing, calls) = root.counted(other);
    assert!(matches!(
        competing.step_next(&f.store).await.unwrap(),
        StorageScan::Rejected(_)
    ));
    assert!(matches!(
        competing.step(&f.store, f.object).await.unwrap(),
        StorageStep::Rejected(_)
    ));
    assert!(matches!(
        competing.allocate(&f.store, f.object).await.unwrap(),
        StorageStep::Rejected(_)
    ));
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(
        f.volume().await.1,
        Some((4 * BLOCK, Some(2 * BLOCK), false))
    );
    assert_eq!(
        host.step(&f.store, f.object).await.unwrap(),
        grown(4 * BLOCK)
    );
}

async fn a_root_behind_committed_floors_is_held(mut root: impl Root) {
    let f = Fixture::new().await;
    let mut host = root.host(f.node);
    f.provision(&mut host).await;
    drop(host);
    root.lose();
    assert!(matches!(f.grow(4 * BLOCK).await, Applied::Resource(_)));
    let (mut host, calls) = root.counted(f.node);
    for _ in 0..2 {
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            StorageStep::Held(VolumeHold::Fault(VolumeFault::Behind))
        );
    }
    assert!(calls.lock().unwrap().is_empty());
    // No dispatch was committed, so the copy stays as committed.
    assert_eq!(
        f.volume().await.1,
        Some((4 * BLOCK, Some(2 * BLOCK), false))
    );
}

/// Simulate a partially successful first operation. Bytes exist on the
/// engine, but the committed reply contains no confirmed epoch. A later
/// observation of those bytes cannot stand in for the provision receipt.
async fn ready_without_a_confirmed_provision_never_publishes_a_copy(root: impl Root) {
    struct Uncertain<D>(D);
    impl<D: VolumeDriver> VolumeDriver for Uncertain<D> {
        fn open(&mut self, floors: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
            self.0.open(floors)
        }

        fn call(
            &mut self,
            call: VolumeCall,
            floor: VolumeEngineFloor,
        ) -> Result<VolumeEvent, VolumeFault> {
            let event = self.0.call(call, floor)?;
            assert_eq!(
                event,
                VolumeEvent::Provisioned {
                    size_bytes: 2 * BLOCK
                }
            );
            Ok(VolumeEvent::Refused {
                reason: VolumeRefusal::OwnershipMismatch,
            })
        }
    }

    let f = Fixture::new().await;
    let mut host = storage_host(f.node, Uncertain(root.driver()));
    assert!(matches!(
        host.allocate(&f.store, f.object).await.unwrap(),
        StorageStep::Allocated { .. }
    ));
    assert!(matches!(
        host.step(&f.store, f.object).await.unwrap(),
        StorageStep::Reported {
            operation: VolumeOperation::Provision,
            event: VolumeEvent::Refused {
                reason: VolumeRefusal::OwnershipMismatch
            },
        }
    ));
    drop(host);
    let (mut host, calls) = root.counted(f.node);
    for _ in 0..2 {
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            StorageStep::Held(VolumeHold::Floor)
        );
        assert_eq!(f.floor().await.unwrap().answered_epoch, None);
        assert_eq!(f.volume().await.1, Some((2 * BLOCK, None, true)));
    }
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[0].effect, crate::storage_host::VolumeEffect::Observe);
}

async fn detached_observation_checks_epoch_and_consumer(root: impl Root) {
    use crate::storage_host::VolumeEffect;
    let f = Fixture::new().await;
    let (mut host, calls) = root.counted(f.node);
    f.provision(&mut host).await;
    let original = calls.lock().unwrap()[0];
    let floor = f.floor().await.unwrap();
    let mut driver = root.driver();
    driver.open(&[floor]).unwrap();
    let observe = VolumeCall {
        effect: VolumeEffect::Observe,
        ..original
    };
    assert!(matches!(
        driver.call(observe, floor),
        Ok(VolumeEvent::Observed {
            state: VolumeEngineState::Ready,
            ..
        })
    ));
    for changed in [
        VolumeCall {
            consumer: Uuid::new_v4(),
            ..observe
        },
        VolumeCall {
            epoch: 0,
            ..observe
        },
    ] {
        assert!(matches!(
            driver.call(changed, floor),
            Err(VolumeFault::Diverged(_))
        ));
    }
}

async fn failed_delete_replays_the_same_dispatch_and_keeps_the_reservation(root: impl Root) {
    struct Refuse<D>(D);
    impl<D: VolumeDriver> VolumeDriver for Refuse<D> {
        fn open(&mut self, floors: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
            self.0.open(floors)
        }
        fn call(
            &mut self,
            call: VolumeCall,
            _: VolumeEngineFloor,
        ) -> Result<VolumeEvent, VolumeFault> {
            assert_eq!(call.effect, crate::storage_host::VolumeEffect::Delete);
            Ok(VolumeEvent::Refused {
                reason: VolumeRefusal::Missing,
            })
        }
    }
    let f = Fixture::new().await;
    f.provision(&mut root.host(f.node)).await;
    f.delete().await;
    let calls = Calls::default();
    for _ in 0..3 {
        let mut host = storage_host(
            f.node,
            Counted {
                inner: Refuse(root.driver()),
                calls: calls.clone(),
            },
        );
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            StorageStep::Held(VolumeHold::Refused(VolumeRefusal::Missing))
        );
        assert_eq!(f.volume().await.1, Some((2 * BLOCK, Some(2 * BLOCK), true)));
        assert!(!f.floor().await.unwrap().deleted);
    }
    let log = calls.lock().unwrap();
    assert_eq!(log.len(), 3);
    assert!(log.iter().all(|call| *call == log[0]));
}

async fn a_rejected_first_provision_can_be_retired_without_repeated_deletes(root: impl Root) {
    let f = Fixture::new().await;
    let host = || storage_host(f.node, root.driver_with_limit(BLOCK));
    let mut first = host();
    assert!(matches!(
        first.allocate(&f.store, f.object).await.unwrap(),
        StorageStep::Allocated { .. }
    ));
    assert_eq!(
        first.step(&f.store, f.object).await.unwrap(),
        StorageStep::Reported {
            operation: VolumeOperation::Provision,
            event: VolumeEvent::Refused {
                reason: VolumeRefusal::Rejected
            },
        }
    );
    assert_eq!(f.floor().await.unwrap().answered_epoch, None);
    drop(first);
    f.delete().await;
    let mut second = host();
    assert_eq!(
        second.step(&f.store, f.object).await.unwrap(),
        StorageStep::Reported {
            operation: VolumeOperation::Delete,
            event: VolumeEvent::Deleted,
        }
    );
    assert!(f.floor().await.unwrap().deleted);
    assert_eq!(
        second.step(&f.store, f.object).await.unwrap(),
        StorageStep::Gone
    );
}

macro_rules! both {
    ($($test:ident),* $(,)?) => {
        mod fake {
            $(
                #[tokio::test]
                async fn $test() {
                    super::$test(super::Fake(super::FakeVolumes::default())).await;
                }
            )*
        }
        mod local {
            $(
                #[tokio::test]
                async fn $test() {
                    super::$test(super::Local::new()).await;
                }
            )*
        }
    };
}

both!(
    discover_local_intent_then_provision_after_restart,
    provision_grow_restart_and_delete,
    restart_discovers_the_copy_and_replays_its_dispatch,
    a_rejected_first_provision_can_be_retired_without_repeated_deletes,
    lost_report_replays_the_recorded_answer,
    lost_grow_and_delete_reports_replay_after_a_restart,
    out_of_date_dispatch_is_refused_before_the_engine,
    superseded_incarnation_cannot_step,
    a_root_behind_committed_floors_is_held,
    ready_without_a_confirmed_provision_never_publishes_a_copy,
    failed_delete_replays_the_same_dispatch_and_keeps_the_reservation,
    detached_observation_checks_epoch_and_consumer,
);

/// Cases that need the real root's directory, where the fake has no
/// counterpart.
mod local_root {
    use super::{Calls, Fixture, Local, Root, BLOCK};
    use crate::storage_host::{StorageStep, VolumeEffect};
    use canaveral_domain::{
        volume_engine_id, VolumeEngineState, VolumeEvent, VolumeOperation, VolumeRefusal,
    };

    fn refused_as_unowned() -> StorageStep {
        StorageStep::Reported {
            operation: VolumeOperation::Provision,
            event: VolumeEvent::Refused {
                reason: VolumeRefusal::OwnershipMismatch,
            },
        }
    }

    fn observed(state: VolumeEngineState) -> StorageStep {
        StorageStep::Reported {
            operation: VolumeOperation::Observe,
            event: VolumeEvent::Observed {
                state,
                size_bytes: None,
            },
        }
    }

    #[tokio::test]
    async fn a_declined_provision_retires_only_after_the_operator_frees_the_name() {
        let f = Fixture::new().await;
        let root = Local::new();
        let (mut host, calls) = root.counted(f.node);
        let StorageStep::Allocated { copy } = host.allocate(&f.store, f.object).await.unwrap()
        else {
            panic!("the host did not allocate");
        };
        let name = root
            .path
            .join(format!("volume-{}-{}-1", volume_engine_id(f.object), copy));
        std::fs::write(&name, b"unowned").unwrap();
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            refused_as_unowned()
        );
        assert_eq!(f.floor().await.unwrap().answered_epoch, None);
        drop(host);
        f.delete().await;

        let reopen = || {
            super::storage_host(
                f.node,
                super::Counted {
                    inner: root.driver(),
                    calls: calls.clone(),
                },
            )
        };
        for _ in 0..2 {
            assert_eq!(
                reopen().step(&f.store, f.object).await.unwrap(),
                StorageStep::Held(super::VolumeHold::Refused(VolumeRefusal::Missing))
            );
            assert_eq!(std::fs::read(&name).unwrap(), b"unowned");
            assert_eq!(f.volume().await.1, Some((2 * BLOCK, None, true)));
            assert!(!f.floor().await.unwrap().deleted);
        }
        // Only the operator can clear a name the engine did not create.
        std::fs::remove_file(&name).unwrap();
        assert_eq!(
            reopen().step(&f.store, f.object).await.unwrap(),
            StorageStep::Reported {
                operation: VolumeOperation::Delete,
                event: VolumeEvent::Deleted,
            }
        );
        assert!(f.floor().await.unwrap().deleted);
        assert_eq!(
            reopen().step(&f.store, f.object).await.unwrap(),
            StorageStep::Gone
        );
        let log = calls.lock().unwrap();
        assert_eq!(log.len(), 4);
        assert_eq!(log[1].effect, VolumeEffect::Delete);
        assert!(log[1..].iter().all(|call| *call == log[1]));
    }

    /// A file the engine did not create sits where the copy would live. The
    /// host must not report the copy missing and provision into the same
    /// refusal again: each refusal is a receipt in the root's journal.
    #[tokio::test]
    async fn an_unowned_entry_is_never_reported_missing_or_provisioned_again() {
        let f = Fixture::new().await;
        let root = Local::new();
        let (mut host, calls) = root.counted(f.node);
        let StorageStep::Allocated { copy } = host.allocate(&f.store, f.object).await.unwrap()
        else {
            panic!("the host did not allocate");
        };
        let taken = root
            .path
            .join(format!("volume-{}-{}-1", volume_engine_id(f.object), copy));
        std::fs::write(&taken, b"unowned").unwrap();
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            refused_as_unowned()
        );
        for _ in 0..3 {
            assert_eq!(
                host.step(&f.store, f.object).await.unwrap(),
                observed(VolumeEngineState::Unowned)
            );
        }
        let provisions = |calls: &Calls| {
            calls
                .lock()
                .unwrap()
                .iter()
                .filter(|call| matches!(call.effect, VolumeEffect::Provision { .. }))
                .count()
        };
        assert_eq!(provisions(&calls), 1);
        assert_eq!(std::fs::read(&taken).unwrap(), b"unowned");
        assert_eq!(f.volume().await.1, Some((2 * BLOCK, None, false)));

        // Once the operator frees the name the copy is absent, and the next
        // provision succeeds.
        std::fs::remove_file(&taken).unwrap();
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            observed(VolumeEngineState::Missing)
        );
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            StorageStep::Reported {
                operation: VolumeOperation::Provision,
                event: VolumeEvent::Provisioned {
                    size_bytes: 2 * BLOCK
                },
            }
        );
        assert_eq!(provisions(&calls), 2);
        assert_eq!(
            host.step(&f.store, f.object).await.unwrap(),
            StorageStep::Idle
        );
    }
}
