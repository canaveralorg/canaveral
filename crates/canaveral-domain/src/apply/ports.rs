//! Owner ports: the typed facts and reservations one owner publishes for the
//! others, each with an adapter over today's code and an in-memory fake.
//!
//! Downstream owners switch their callers to these ports one extraction at a
//! time: CVRL-94 consumes [`GrantFacts`]; CVRL-95 (slice S7, Cluster's
//! reservation view) implements [`NodeFacts`], [`CapacityReservations`] and
//! [`ExecutionPermits`] on Cluster's view; CVRL-96, CVRL-98, CVRL-100 and
//! CVRL-101 consume [`CapacityReservations`]. Each extraction switches its
//! callers and deletes its `LEGACY_FOREIGN_WRITES` rows in its own commit.
//!
//! The ports are crate-internal. Persistence-side views, facts and
//! reservations belong here; API handler interfaces do not.
//!
//! Cluster's adapter bodies live with its view, in
//! `mutation/cluster/view.rs`, so its record keys stay sealed there.

// Each port gains its consumers in a later extraction.
#![allow(dead_code)]

use super::identity::grant::{self, GrantActor};
use super::*;

/// A grant decided at one transaction revision.
#[derive(Clone, Copy)]
pub(in crate::apply) struct GrantAt {
    pub actor: GrantActor,
    pub action: Action,
    pub target: Target,
    /// The latest committed position of the transaction it was decided on.
    pub revision: Cursor,
}

/// Identity's policy decisions, as other owners see them.
pub(in crate::apply) trait GrantFacts {
    /// Whether `identity` may take `action` on `target`.
    fn decide(&self, identity: Identity, action: Action, target: Target) -> Decision<GrantAt>;
}

/// The [`GrantFacts`] adapter over Identity's `authorize`.
#[derive(Clone, Copy)]
pub(in crate::apply) struct IdentityGrants<'r> {
    reader: &'r dyn Reader,
}

impl<'r> IdentityGrants<'r> {
    pub(in crate::apply) fn new(reader: &'r dyn Reader) -> Self {
        Self { reader }
    }
}

impl GrantFacts for IdentityGrants<'_> {
    fn decide(&self, identity: Identity, action: Action, target: Target) -> Decision<GrantAt> {
        let grant = grant::authorize(&self.reader, identity, action, target)?;
        Ok(GrantAt {
            actor: grant.actor(),
            action: grant.action(),
            target: grant.target(),
            revision: self.reader.change_bounds()?.1,
        })
    }
}

/// What other owners may know about a node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct NodeFact {
    pub node_id: Uuid,
    pub incarnation: u64,
    pub state: NodeState,
    /// Whether the node holds the control role.
    pub control: bool,
    pub fenced: bool,
    pub ledger_revision: Version,
}

/// Cluster's node facts.
pub(in crate::apply) trait NodeFacts {
    /// The node `node` names, refused when it is missing or its incarnation
    /// is stale.
    fn current(&self, node: NodeActor) -> Decision<NodeFact>;
}

/// A node's capacity ledger.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::apply) struct LedgerFact {
    pub node_id: Uuid,
    pub ledger: CapacityLedger,
}

/// A reservation taken on a node's ledger.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct ReservationId {
    pub workload_id: Uuid,
    pub node_id: Uuid,
    /// The ledger revision the reservation produced.
    pub revision: Version,
}

/// Cluster's typed reservation interface.
///
/// Each call reads the committed ledger, so a plan stages at most one
/// reservation change per node, as the handlers do today.
pub(in crate::apply) trait CapacityReservations {
    /// A node's ledger, empty when none is stored.
    fn ledger(&self, node_id: Uuid) -> StorageResult<LedgerFact>;

    /// Reserves `request` on `node` at the ledger's current revision.
    fn reserve(
        &self,
        plan: &mut Plan,
        node: &Node,
        request: ReservationRequest,
    ) -> Decision<ReservationId>;

    /// Refuses `node` as the host of a new or attached volume copy of
    /// `organisation_id`: it must hold the Volume role, be active, neither
    /// draining nor fenced, and admit the organisation's general work.
    fn volume_host(&self, node: &Node, organisation_id: Uuid) -> Decision<()> {
        volume_host(node, organisation_id)
    }

    /// The ledger revision read, when a volume copy of `bytes` would fit on
    /// `node`; nothing is staged.
    fn probe_volume(&self, node: &Node, bytes: u64) -> StorageResult<Option<Version>>;

    /// Charges `bytes` of a volume copy to `node`'s ledger.
    fn charge_volume(
        &self,
        plan: &mut Plan,
        node: &Node,
        volume_id: Uuid,
        bytes: u64,
    ) -> Decision<()>;

    /// Releases the `bytes` volume copy `copy_id` holds on `node`'s ledger.
    /// A charge that does not match is corrupt.
    fn release_volume(
        &self,
        plan: &mut Plan,
        node: &Node,
        copy_id: Uuid,
        bytes: u64,
    ) -> Decision<()>;

    /// Releases the reservation `workload_id` holds on `node`.
    fn release(&self, plan: &mut Plan, node: NodeActor, workload_id: Uuid) -> Decision<()>;
}

/// Cluster's rule for a volume copy host, shared by the adapter and the fake.
fn volume_host(node: &Node, organisation_id: Uuid) -> Decision<()> {
    if !node.cluster.roles.host.contains(&HostRole::Volume) {
        return Err(ErrorCode::NoRole.into());
    }
    if node.cluster.state != NodeState::Active
        || node.cluster.placement.draining
        || node.cluster.placement.fenced
    {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    if !node
        .cluster
        .tenancy
        .permits(Some(organisation_id), WorkloadKind::General)
    {
        return Err(ErrorCode::NodeTenancyMismatch.into());
    }
    Ok(())
}

/// Cluster's protected-execution permits: admission, renewal and retirement
/// of a lease ledger.
pub(in crate::apply) trait ExecutionPermits {
    /// An execution's lease ledger, retired or not.
    fn ledger(
        &self,
        reader: &dyn Reader,
        execution_generation: Uuid,
    ) -> StorageResult<Option<LeaseLedger>>;

    /// Admits an execution; an identical live admission stages nothing.
    fn admit(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        admission: &LeaseAdmission,
    ) -> Decision<()>;

    /// Records an accepted renewal.
    fn renew(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        renewal: &LeaseRenewal,
        committing_term: u64,
    ) -> Decision<()>;

    /// Retires an execution's ledger, `NotFound` when it was never admitted.
    fn retire(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        execution_generation: Uuid,
    ) -> Decision<()>;

    /// Retires the live admission bound to `work`, if there is one.
    fn retire_for_work(
        &self,
        plan: &mut Plan,
        reader: &dyn Reader,
        work: PermanentWork,
    ) -> StorageResult<bool>;
}

/// Cluster's [`NodeFacts`] adapter over one transaction.
#[derive(Clone, Copy)]
pub(in crate::apply) struct ClusterFacts<'r> {
    pub(in crate::apply) reader: &'r dyn Reader,
}

impl<'r> ClusterFacts<'r> {
    pub(in crate::apply) fn new(reader: &'r dyn Reader) -> Self {
        Self { reader }
    }
}

/// Cluster's [`CapacityReservations`] adapter over one transaction, writing
/// at `at`.
#[derive(Clone, Copy)]
pub(in crate::apply) struct ClusterReservations<'r> {
    pub(in crate::apply) reader: &'r dyn Reader,
    pub(in crate::apply) at: Timestamp,
}

impl<'r> ClusterReservations<'r> {
    pub(in crate::apply) fn new(reader: &'r dyn Reader, at: Timestamp) -> Self {
        Self { reader, at }
    }

    /// The adapter for checks and probes that stage nothing, so they need
    /// no write time.
    pub(in crate::apply) fn reading(reader: &'r dyn Reader) -> Self {
        Self::new(reader, 0)
    }
}

/// Cluster's [`ExecutionPermits`] adapter.
#[derive(Clone, Copy, Default)]
pub(in crate::apply) struct ClusterPermits;

#[cfg(any(test, feature = "testing"))]
pub(in crate::apply) mod fake {
    //! In-memory fakes of the owner ports. They write nothing to the plan
    //! and keep their state in maps, refusing with the adapters' codes.

    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    type Policy = dyn Fn(GrantActor, Action, Target) -> Result<(), ErrorCode>;

    /// Decides grants by a fixed policy at a fixed revision.
    pub(in crate::apply) struct FakeGrants {
        pub policy: Box<Policy>,
        pub revision: Cursor,
    }

    impl GrantFacts for FakeGrants {
        fn decide(&self, identity: Identity, action: Action, target: Target) -> Decision<GrantAt> {
            let actor = identity.grant_actor();
            (self.policy)(actor, action, target)?;
            Ok(GrantAt {
                actor,
                action,
                target,
                revision: self.revision,
            })
        }
    }

    /// Nodes and their ledgers.
    #[derive(Default)]
    pub(in crate::apply) struct FakeCluster {
        nodes: RefCell<BTreeMap<Uuid, Node>>,
        ledgers: RefCell<BTreeMap<Uuid, CapacityLedger>>,
        assignments: RefCell<BTreeMap<Uuid, Uuid>>,
    }

    impl FakeCluster {
        pub(in crate::apply) fn put_node(&self, node: Node) {
            self.nodes.borrow_mut().insert(node.id, node);
        }

        pub(in crate::apply) fn node(&self, actor: NodeActor) -> Decision<Node> {
            let node = self
                .nodes
                .borrow()
                .get(&actor.node_id)
                .cloned()
                .ok_or(ErrorCode::NotFound)?;
            if node.cluster.incarnation != actor.incarnation {
                return Err(ErrorCode::StaleIncarnation.into());
            }
            Ok(node)
        }

        fn store(&self, node: &Node, ledger: CapacityLedger) {
            let mut node = node.clone();
            node.cluster.ledger_revision = ledger.revision;
            self.nodes.borrow_mut().insert(node.id, node.clone());
            self.ledgers.borrow_mut().insert(node.id, ledger);
        }
    }

    /// The adapter's volume-copy charge, on the fake's ledger.
    fn charge(ledger: &mut CapacityLedger, node: &Node, copy_id: Uuid, bytes: u64) -> Decision<()> {
        if !ledger.volume_copies.contains_key(&copy_id)
            && ledger.volume_copies.len() >= MAX_NODE_VOLUME_COPIES
        {
            return Err(ErrorCode::VolumeContribution.into());
        }
        ledger.volume_copies.insert(copy_id, bytes);
        let (permanent, ephemeral, borrowed) = ledger.usage();
        ledger.check_totals(
            node.cluster.budgets,
            node.inventory.capacity(),
            permanent,
            ephemeral,
            borrowed,
        )?;
        ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
        Ok(())
    }

    impl NodeFacts for FakeCluster {
        fn current(&self, node: NodeActor) -> Decision<NodeFact> {
            let node = self.node(node)?;
            Ok(NodeFact {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
                state: node.cluster.state,
                control: node.cluster.roles.control,
                fenced: node.cluster.placement.fenced,
                ledger_revision: node.cluster.ledger_revision,
            })
        }
    }

    impl CapacityReservations for FakeCluster {
        fn ledger(&self, node_id: Uuid) -> StorageResult<LedgerFact> {
            Ok(LedgerFact {
                node_id,
                ledger: self
                    .ledgers
                    .borrow()
                    .get(&node_id)
                    .cloned()
                    .unwrap_or_default(),
            })
        }

        fn reserve(
            &self,
            _plan: &mut Plan,
            node: &Node,
            request: ReservationRequest,
        ) -> Decision<ReservationId> {
            let mut ledger = self.ledger(node.id)?.ledger;
            if self.assignments.borrow().contains_key(&request.workload_id) {
                return Err(ErrorCode::AssignmentAlreadyReserved.into());
            }
            if node.cluster.state == NodeState::Active && node.cluster.placement.fenced {
                return Err(ErrorCode::NodeFenced.into());
            }
            let workload_id = request.workload_id;
            ledger.reserve(node, ledger.revision, request)?;
            let revision = ledger.revision;
            self.store(node, ledger);
            self.assignments.borrow_mut().insert(workload_id, node.id);
            Ok(ReservationId {
                workload_id,
                node_id: node.id,
                revision,
            })
        }

        fn charge_volume(
            &self,
            _plan: &mut Plan,
            node: &Node,
            volume_id: Uuid,
            bytes: u64,
        ) -> Decision<()> {
            let mut ledger = self.ledger(node.id)?.ledger;
            charge(&mut ledger, node, volume_id, bytes)?;
            self.store(node, ledger);
            Ok(())
        }

        fn probe_volume(&self, node: &Node, bytes: u64) -> StorageResult<Option<Version>> {
            let mut ledger = self.ledger(node.id)?.ledger;
            let revision = ledger.revision;
            Ok(charge(&mut ledger, node, Uuid::nil(), bytes)
                .is_ok()
                .then_some(revision))
        }

        fn release_volume(
            &self,
            _plan: &mut Plan,
            node: &Node,
            copy_id: Uuid,
            bytes: u64,
        ) -> Decision<()> {
            let mut ledger = self.ledger(node.id)?.ledger;
            if ledger.volume_copies.remove(&copy_id) != Some(bytes) {
                return Err(StoreError::Corrupt.into());
            }
            ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
            self.store(node, ledger);
            Ok(())
        }

        fn release(&self, _plan: &mut Plan, node: NodeActor, workload_id: Uuid) -> Decision<()> {
            let mut ledger = self.ledger(node.node_id)?.ledger;
            if !ledger.reservations.contains_key(&workload_id) {
                return Err(StoreError::Corrupt.into());
            }
            let value = self.node(node)?;
            ledger.release(workload_id, ledger.revision)?;
            if self.assignments.borrow_mut().remove(&workload_id) != Some(node.node_id) {
                return Err(StoreError::Corrupt.into());
            }
            self.store(&value, ledger);
            Ok(())
        }
    }

    /// Lease ledgers by execution generation, and the permits they bind.
    /// A renewal is accepted without its history: `last` stays empty.
    #[derive(Default)]
    pub(in crate::apply) struct FakePermits {
        ledgers: RefCell<BTreeMap<Uuid, LeaseLedger>>,
        permits: RefCell<BTreeSet<Version>>,
    }

    impl ExecutionPermits for FakePermits {
        fn ledger(
            &self,
            _reader: &dyn Reader,
            execution_generation: Uuid,
        ) -> StorageResult<Option<LeaseLedger>> {
            Ok(self.ledgers.borrow().get(&execution_generation).copied())
        }

        fn admit(
            &self,
            _plan: &mut Plan,
            _reader: &dyn Reader,
            admission: &LeaseAdmission,
        ) -> Decision<()> {
            let id = admission.execution.execution_generation;
            let mut ledgers = self.ledgers.borrow_mut();
            match ledgers.get(&id) {
                Some(current) if !current.retired && current.admission == *admission => Ok(()),
                Some(_) => Err(ErrorCode::AlreadyExists.into()),
                None if self.permits.borrow_mut().insert(admission.permit_id) => {
                    ledgers.insert(
                        id,
                        LeaseLedger {
                            admission: *admission,
                            retired: false,
                            last: None,
                        },
                    );
                    Ok(())
                }
                None => Err(ErrorCode::AlreadyExists.into()),
            }
        }

        fn renew(
            &self,
            _plan: &mut Plan,
            _reader: &dyn Reader,
            renewal: &LeaseRenewal,
            _committing_term: u64,
        ) -> Decision<()> {
            match self
                .ledgers
                .borrow()
                .get(&renewal.execution.execution_generation)
            {
                Some(current)
                    if !current.retired
                        && current.admission.execution == renewal.execution
                        && current.admission.permit_id == renewal.permit_id =>
                {
                    Ok(())
                }
                _ => Err(ErrorCode::InvalidRequest.into()),
            }
        }

        fn retire(
            &self,
            _plan: &mut Plan,
            _reader: &dyn Reader,
            execution_generation: Uuid,
        ) -> Decision<()> {
            match self.ledgers.borrow_mut().get_mut(&execution_generation) {
                Some(current) => {
                    current.retired = true;
                    Ok(())
                }
                None => Err(ErrorCode::NotFound.into()),
            }
        }

        fn retire_for_work(
            &self,
            _plan: &mut Plan,
            _reader: &dyn Reader,
            work: PermanentWork,
        ) -> StorageResult<bool> {
            for current in self.ledgers.borrow_mut().values_mut() {
                if let LeaseBinding::Container { work: bound, .. } = current.admission.binding {
                    if bound == work && !current.retired {
                        current.retired = true;
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeCluster, FakeGrants, FakePermits};
    use super::*;
    use crate::apply::cluster_tests::{
        admitted_protected_execution, fixture, fixture_node, placement_request, put_node, AT, HOST,
    };
    use crate::store::MemoryTransaction;

    type Seen<T> = StorageResult<Result<T, ErrorCode>>;

    fn seen<T>(decision: Decision<T>) -> Seen<T> {
        read_result(decision)
    }

    /// Commits a plan's writes, as apply would.
    fn commit(tx: &mut MemoryTransaction, plan: Plan) {
        for (key, record) in plan.writes {
            tx.put(key, record).unwrap();
        }
    }

    fn request(workload: u128) -> ReservationRequest {
        let request = placement_request();
        ReservationRequest {
            workload_id: Uuid::from_u128(workload),
            organisation_id: request.organisation_id,
            workload_kind: request.workload_kind,
            preemptible: request.preemptible,
            bucket: request.bucket,
            architecture: request.architecture,
            role: request.role,
            resources: request.resources,
            borrowed: Resources::default(),
            failover: false,
        }
    }

    /// One step of a reservation script.
    #[derive(Clone, Copy)]
    enum Step {
        Reserve(u128),
        Release(NodeActor, u128),
        Charge(u128, u64),
        Probe(u64),
        ReleaseVolume(u128, u64),
        Host(u128),
        Current(NodeActor),
    }

    #[derive(Debug, PartialEq)]
    enum Out {
        Reserved(Seen<ReservationId>),
        Done(Seen<()>),
        Fact(Seen<NodeFact>),
        Probed(StorageResult<Option<Version>>),
    }

    /// Runs `script` against the adapter over `tx` and returns each result
    /// with the ledger revision after it.
    fn on_adapter(tx: &mut MemoryTransaction, script: &[Step]) -> Vec<(Out, Version)> {
        let mut seen_steps = Vec::new();
        for step in script {
            let node = fixture_node(&*tx, HOST);
            let mut plan = Plan::new(Applied::Empty);
            let out = {
                let reservations = ClusterReservations::new(&*tx, AT);
                match *step {
                    Step::Reserve(id) => {
                        Out::Reserved(seen(reservations.reserve(&mut plan, &node, request(id))))
                    }
                    Step::Release(actor, id) => Out::Done(seen(reservations.release(
                        &mut plan,
                        actor,
                        Uuid::from_u128(id),
                    ))),
                    Step::Charge(id, bytes) => Out::Done(seen(reservations.charge_volume(
                        &mut plan,
                        &node,
                        Uuid::from_u128(id),
                        bytes,
                    ))),
                    Step::Probe(bytes) => Out::Probed(reservations.probe_volume(&node, bytes)),
                    Step::ReleaseVolume(id, bytes) => Out::Done(seen(reservations.release_volume(
                        &mut plan,
                        &node,
                        Uuid::from_u128(id),
                        bytes,
                    ))),
                    Step::Host(organisation) => Out::Done(seen(
                        reservations.volume_host(&node, Uuid::from_u128(organisation)),
                    )),
                    Step::Current(actor) => Out::Fact(seen(ClusterFacts::new(&*tx).current(actor))),
                }
            };
            commit(tx, plan);
            let revision = ClusterReservations::new(&*tx, AT)
                .ledger(HOST.node_id)
                .unwrap()
                .ledger
                .revision;
            seen_steps.push((out, revision));
        }
        seen_steps
    }

    fn on_fake(fake: &FakeCluster, script: &[Step]) -> Vec<(Out, Version)> {
        script
            .iter()
            .map(|step| {
                let node = fake.node(HOST).ok().unwrap();
                let mut plan = Plan::new(Applied::Empty);
                let out = match *step {
                    Step::Reserve(id) => {
                        Out::Reserved(seen(fake.reserve(&mut plan, &node, request(id))))
                    }
                    Step::Release(actor, id) => {
                        Out::Done(seen(fake.release(&mut plan, actor, Uuid::from_u128(id))))
                    }
                    Step::Charge(id, bytes) => Out::Done(seen(fake.charge_volume(
                        &mut plan,
                        &node,
                        Uuid::from_u128(id),
                        bytes,
                    ))),
                    Step::Probe(bytes) => Out::Probed(fake.probe_volume(&node, bytes)),
                    Step::ReleaseVolume(id, bytes) => Out::Done(seen(fake.release_volume(
                        &mut plan,
                        &node,
                        Uuid::from_u128(id),
                        bytes,
                    ))),
                    Step::Host(organisation) => {
                        Out::Done(seen(fake.volume_host(&node, Uuid::from_u128(organisation))))
                    }
                    Step::Current(actor) => Out::Fact(seen(fake.current(actor))),
                };
                assert!(plan.writes.is_empty());
                (out, fake.ledger(HOST.node_id).unwrap().ledger.revision)
            })
            .collect()
    }

    fn fake_of(tx: &MemoryTransaction) -> FakeCluster {
        let fake = FakeCluster::default();
        fake.put_node(fixture_node(tx, HOST));
        fake
    }

    fn stale() -> NodeActor {
        NodeActor {
            incarnation: HOST.incarnation + 1,
            ..HOST
        }
    }

    #[test]
    fn reservations_agree_to_exhaustion_release_and_a_stale_incarnation() {
        let (mut tx, _) = fixture();
        let fake = fake_of(&tx);
        let mut script = vec![Step::Current(HOST), Step::Current(stale())];
        // The fixture node's budgets hold only a few reservations; keep going
        // well past the point where both refuse.
        script.extend((0..12).map(|n| Step::Reserve(500 + n)));
        script.extend([
            Step::Reserve(500),
            Step::Release(stale(), 500),
            Step::Release(HOST, 500),
            Step::Release(HOST, 500),
            Step::Reserve(600),
            Step::Charge(700, 1),
            Step::Current(HOST),
        ]);
        let adapter = on_adapter(&mut tx, &script);
        assert_eq!(adapter, on_fake(&fake, &script));
        assert!(adapter
            .iter()
            .any(|(out, _)| matches!(out, Out::Reserved(Ok(Err(_))))));
        assert!(adapter
            .iter()
            .any(|(out, _)| *out == Out::Done(Ok(Err(ErrorCode::StaleIncarnation)))));
    }

    #[test]
    fn volume_charges_agree_and_release_a_charge_once() {
        let (mut tx, _) = fixture();
        let mut host = fixture_node(&tx, HOST);
        host.cluster.roles.host.extend([HostRole::Volume]);
        host.inventory.disk = Some(DiskInventory {
            total_bytes: 1 << 20,
            available_bytes: 1 << 20,
        });
        host.cluster.budgets.volume_bytes = 1 << 20;
        put_node(&mut tx, host);
        let fake = fake_of(&tx);
        let script = [
            Step::Host(1),
            Step::Probe(4096),
            Step::Charge(700, 4096),
            Step::Probe(u64::MAX),
            Step::ReleaseVolume(700, 8192),
            Step::ReleaseVolume(700, 4096),
            Step::ReleaseVolume(700, 4096),
        ];
        let adapter = on_adapter(&mut tx, &script);
        assert_eq!(adapter, on_fake(&fake, &script));
        let start = adapter[0].1;
        assert_eq!(adapter[0].0, Out::Done(Ok(Ok(()))));
        // A probe reports the revision it read and moves nothing.
        assert_eq!(adapter[1], (Out::Probed(Ok(Some(start))), start));
        assert_eq!(adapter[2], (Out::Done(Ok(Ok(()))), start + 1));
        assert_eq!(adapter[3], (Out::Probed(Ok(None)), start + 1));
        // A charge that does not match is corrupt; the matching release
        // happens once, and a second release of the same copy is corrupt.
        assert_eq!(adapter[4], (Out::Done(Err(StoreError::Corrupt)), start + 1));
        assert_eq!(adapter[5], (Out::Done(Ok(Ok(()))), start + 2));
        assert_eq!(adapter[6], (Out::Done(Err(StoreError::Corrupt)), start + 2));
    }

    #[test]
    fn volume_hosts_agree_on_role_state_and_tenancy() {
        let (mut tx, _) = fixture();
        let fake = fake_of(&tx);
        let script = [Step::Host(1)];
        let adapter = on_adapter(&mut tx, &script);
        assert_eq!(adapter, on_fake(&fake, &script));
        assert_eq!(adapter[0].0, Out::Done(Ok(Err(ErrorCode::NoRole))));

        let mut host = fixture_node(&tx, HOST);
        host.cluster.roles.host.extend([HostRole::Volume]);
        host.cluster.placement.draining = true;
        put_node(&mut tx, host.clone());
        let fake = fake_of(&tx);
        let adapter = on_adapter(&mut tx, &script);
        assert_eq!(adapter, on_fake(&fake, &script));
        assert_eq!(adapter[0].0, Out::Done(Ok(Err(ErrorCode::VolumeNotReady))));

        host.cluster.placement.draining = false;
        host.cluster.tenancy = NodeTenancy::Dedicated {
            organisation_id: Uuid::from_u128(2),
        };
        put_node(&mut tx, host);
        let fake = fake_of(&tx);
        let adapter = on_adapter(&mut tx, &script);
        assert_eq!(adapter, on_fake(&fake, &script));
        assert_eq!(
            adapter[0].0,
            Out::Done(Ok(Err(ErrorCode::NodeTenancyMismatch)))
        );
    }

    #[test]
    fn reservations_agree_on_a_fenced_node() {
        let (mut tx, _) = fixture();
        let mut fenced = fixture_node(&tx, HOST);
        fenced.cluster.placement.fenced = true;
        put_node(&mut tx, fenced);
        let fake = fake_of(&tx);
        let script = [Step::Current(HOST), Step::Reserve(500)];
        let adapter = on_adapter(&mut tx, &script);
        assert_eq!(adapter, on_fake(&fake, &script));
        let Out::Fact(Ok(Ok(fact))) = &adapter[0].0 else {
            panic!("no node fact");
        };
        assert!(fact.fenced);
        assert_eq!(adapter[1].0, Out::Reserved(Ok(Err(ErrorCode::NodeFenced))));
    }

    #[test]
    fn permits_agree_on_admit_renew_and_retire() {
        let (mut tx, _) = fixture();
        let renewal = admitted_protected_execution(&mut tx);
        let admission = ClusterPermits
            .ledger(&tx, renewal.execution.execution_generation)
            .unwrap()
            .unwrap()
            .admission;
        let generation = renewal.execution.execution_generation;
        let mut taken = admission;
        taken.required_revocation += 1;
        let fake = FakePermits::default();
        // The fake starts with the admission the fixture committed.
        fake.admit(&mut Plan::new(Applied::Empty), &tx, &admission)
            .ok()
            .unwrap();

        #[derive(Clone, Copy)]
        enum Permit {
            Admit(LeaseAdmission),
            Renew(LeaseRenewal),
            Retire(Uuid),
        }
        let script = [
            Permit::Admit(admission),
            Permit::Admit(taken),
            Permit::Renew(renewal),
            Permit::Retire(generation),
            Permit::Retire(generation),
            Permit::Renew(renewal),
            Permit::Retire(Uuid::from_u128(999)),
        ];
        let run = |permits: &dyn ExecutionPermits, tx: &mut MemoryTransaction| {
            script
                .iter()
                .map(|step| {
                    let mut plan = Plan::new(Applied::Empty);
                    let out = seen(match *step {
                        Permit::Admit(value) => permits.admit(&mut plan, &*tx, &value),
                        Permit::Renew(value) => permits.renew(&mut plan, &*tx, &value, 1),
                        Permit::Retire(id) => permits.retire(&mut plan, &*tx, id),
                    });
                    commit(tx, plan);
                    out
                })
                .collect::<Vec<_>>()
        };
        let mut untouched = tx.clone();
        let adapter = run(&ClusterPermits, &mut tx);
        assert_eq!(adapter, run(&fake, &mut untouched));
        assert_eq!(
            adapter,
            [
                Ok(Ok(())),
                Ok(Err(ErrorCode::AlreadyExists)),
                Ok(Ok(())),
                Ok(Ok(())),
                Ok(Ok(())),
                Ok(Err(ErrorCode::InvalidRequest)),
                Ok(Err(ErrorCode::NotFound)),
            ]
        );
        // Both end with the same retired admission; only the adapter keeps
        // the renewal history.
        let ledgers = [
            ClusterPermits.ledger(&tx, generation).unwrap().unwrap(),
            fake.ledger(&tx, generation).unwrap().unwrap(),
        ];
        assert_eq!(
            ledgers.map(|ledger| (ledger.admission, ledger.retired)),
            [(admission, true); 2]
        );
    }

    #[test]
    fn grants_carry_the_decision_and_the_revision() {
        let (tx, _) = fixture();
        let granted = IdentityGrants::new(&tx)
            .decide(Identity::Internal, Action::Internal, Target::Public)
            .ok()
            .unwrap();
        assert_eq!(granted.actor, GrantActor::Internal);
        assert_eq!(granted.action, Action::Internal);
        assert!(matches!(granted.target, Target::Public));
        assert_eq!(granted.revision, tx.change_bounds().unwrap().1);
        // The adapter refuses what `authorize` refuses.
        assert!(seen(IdentityGrants::new(&tx).decide(
            Identity::Anonymous,
            Action::Internal,
            Target::Public
        ))
        .unwrap()
        .is_err());
        let fake = FakeGrants {
            policy: Box::new(|actor, _, _| match actor {
                GrantActor::Internal => Ok(()),
                _ => Err(ErrorCode::Forbidden),
            }),
            revision: Cursor(7),
        };
        let faked = fake
            .decide(Identity::Internal, Action::Internal, Target::Public)
            .ok()
            .unwrap();
        assert_eq!(
            (faked.actor, faked.revision),
            (GrantActor::Internal, Cursor(7))
        );
        assert!(matches!(
            seen(fake.decide(Identity::Anonymous, Action::Internal, Target::Public)),
            Ok(Err(ErrorCode::Forbidden))
        ));
    }
}
