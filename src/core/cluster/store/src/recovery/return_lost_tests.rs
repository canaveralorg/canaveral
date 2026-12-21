//! The offline rehearsal's opt-in `return-lost` stage, for one survivor of
//! two. The lost voter is not a copy here. It is the one listed voter the
//! approved cut left out, named by the cut and by the survivor's frozen node
//! row, which records its incarnation, mesh key and enrolment key. The
//! stage takes that node back as its next incarnation on the verified
//! published image, through the store's own `Join`, promotion and old-epoch
//! paths. It is the one-of-two counterpart of the `rejoin` stage (proofs 7
//! and 8), and it leaves the old stages as they were.
//!
//! The store refuses the node's old-epoch vote and append, an offer from the
//! current or a later epoch, a wrong enrolment key and the revoked mesh key.
//! `Join` quarantines it across a restart under its recorded enrolment key
//! and a fresh mesh key. Wrong or stale cleanup evidence is refused, and an
//! exact report with the full qualified drain promotes it, closing only its
//! own revocation. Afterwards a command addressed to its old incarnation is
//! refused, before and after a further restart, with a matching command at
//! the new incarnation as the positive control.
//!
//! It is not a rejoin as an operator would see it. Nothing restores the
//! control role or a CA, grants permission to operate or claims a vote, and
//! no learner is added: the node returns as a member of the cluster state
//! only. When a predicate it needs is not available the stage reports a
//! fixed `return_lost=skipped:<reason>` and tries nothing.
//!
//! Stand-ins are those of the `rejoin` stage: an in-memory network, a test
//! clock, a synthetic qualified timing profile, a fresh synthetic mesh key,
//! certificate fingerprint and CA, an empty cleanup report and
//! caller-asserted authentication of the returning node. Nothing printed
//! names a node, key or record.

use super::*;
use canaveral_domain::{Node, PlacementHold};

#[path = "guest_return_tests.rs"]
mod guest;

/// A lost voter or the other survivor of an approved cut.
struct ReturningVoter {
    node: Returning,
    /// The old key. Join must refuse its reuse even on a surviving voter.
    frozen_mesh_key: String,
    /// Its old-epoch peer identity, under the frozen roster's incarnation.
    old: PeerIdentity,
    /// Only a survivor has a surrendered store we can try opening.
    surrendered: Option<FencedSurvivor>,
}

/// The lost voter from the approved cut only, or the fixed reason it cannot
/// be rehearsed. A published image that departs from the frozen survivor is
/// a refusal, not a skip.
fn lost_voter(
    published: &VerifiedPublication,
    cut: &Cut,
    expected: &Expected<'_>,
) -> Result<Result<ReturningVoter, &'static str>, Refusal> {
    if cut.survivors.len() != 1 || cut.voters.len() != 2 || cut.lost.len() != 1 {
        return refuse("return-lost requires one survivor of two");
    }
    let Some(&id) = cut.lost.first() else {
        return refuse("return-lost requires one survivor of two");
    };
    if expected.lost != &cut.lost || !cut.voters.contains(&id) {
        return refuse("the lost node is not a listed voter of the approved cut");
    }
    frozen_voter(published, cut, id, None)
}

fn frozen_voter(
    published: &VerifiedPublication,
    cut: &Cut,
    id: Uuid,
    surrendered: Option<FencedSurvivor>,
) -> Result<Result<ReturningVoter, &'static str>, Refusal> {
    if cut.lost.contains(&id) != surrendered.is_none() {
        return refuse("the returning voter's status conflicts with the approved cut");
    }
    let selected = &cut.survivors[cut.selected];
    let roster = &selected.inspection.membership;
    let Some(member) = roster
        .get_node(&id)
        .filter(|_| roster.voter_ids().any(|voter| voter == id))
    else {
        return refuse("the lost node is not a voter of the frozen roster");
    };
    let Some((incarnation, frozen_mesh_key)) = selected.inspection.frozen.node_keys.get(&id) else {
        return Ok(Err("no-frozen-node"));
    };
    let Some(frozen) = nodes(&selected.copy.path).remove(&id) else {
        return Ok(Err("no-frozen-node"));
    };
    let Some(enrolment) = frozen.cluster.identity.enrolment_public_key.clone() else {
        return Ok(Err("no-frozen-enrolment"));
    };
    let previous = NodeActor {
        node_id: id,
        incarnation: *incarnation,
    };
    let node = match returning(&published.target, previous) {
        Ok(node) => node,
        Err(reason) => return Ok(Err(reason)),
    };
    let Some(row) = nodes(&published.target).remove(&id) else {
        return Ok(Err("no-committed-node"));
    };
    if node.enrolment != enrolment
        || row.cluster.identity.mesh_public_key != *frozen_mesh_key
        || actor(&row) != previous
    {
        return refuse("the published node row departs from the frozen survivor's record");
    }
    if row.cluster.roles.control || row.cluster.control_ca.is_some() {
        return Ok(Err("lost-node-keeps-control-authority"));
    }
    let journal = fences(&published.target);
    match journal
        .revocations
        .values()
        .find(|fence| fence.target == previous)
    {
        // Only listed losses must already have been revoked by publication.
        // For a survivor we check the new fence at Join instead.
        None if surrendered.is_some() => {}
        None => return Ok(Err("no-lost-revocation")),
        Some(fence) if fence.public_key != *frozen_mesh_key => {
            return refuse("the lost node's revocation names another key");
        }
        Some(fence) if fence.cleaned.is_some() || fence.recovery_incarnation.is_some() => {
            return Ok(Err("lost-revocation-closed"));
        }
        Some(_) => {}
    }
    let marker = StoreMarker {
        installation_id: cut.installation_id,
        node_id: id,
        epoch: cut.epoch,
    };
    let old = PeerIdentity::from_marker(marker, member.incarnation());
    if surrendered
        .as_ref()
        .is_some_and(|copy| copy.identity != old)
    {
        return refuse("the surrendered voter does not match the frozen roster");
    }
    Ok(Ok(ReturningVoter {
        node,
        frozen_mesh_key: frozen_mesh_key.clone(),
        old,
        surrendered,
    }))
}

/// Rehearse the lost voter's return on the published work image.
pub(in super::super) async fn rehearse(
    published: &VerifiedPublication,
    cut: &Cut,
    expected: &Expected<'_>,
    watch: Option<&super::super::held_return::Watch<'_>>,
    commands: ReturnCommands,
    report: &mut Report,
) -> Result<(), Refusal> {
    let lost = match lost_voter(published, cut, expected)? {
        Ok(lost) => lost,
        Err(reason) => {
            report.put("return_lost", format!("skipped:{reason}"));
            return Ok(());
        }
    };
    let mut session = Session::open(published, cut, expected).await?;
    let limit = crate::STARTUP_TIMEOUT * 4;
    let checked = tokio::time::timeout(
        limit,
        session.returned(&lost, watch, commands, report, None),
    )
    .await;
    // Shut down even if a check refused or timed out.
    session.close().await?;
    checked.or_else(|_| refuse("the return-lost rehearsal timed out"))?
}

/// Only a command sender's own receipt queue may grow in place. The
/// published image can already contain receipts for the leader or, in
/// synthetic stores, for the fixture operator. Both rounds must append at
/// the old tail, with the original head and the same listing preserved.
fn queue_appended(
    old: &[rusqlite::types::Value],
    now: &[Vec<rusqlite::types::Value>],
    returned: NodeActor,
    leader: NodeActor,
    commands: ReturnCommands,
) -> bool {
    use canaveral_domain::persistence::{ReceiptBudget, ReceiptPrincipal};
    use rusqlite::types::Value::Blob;
    let [Blob(key), Blob(value), ..] = old else {
        return false;
    };
    let Ok(RecordKey::ReceiptQueue(budget)) = crate::database::decode(key) else {
        return false;
    };
    let ReceiptBudget::Ordinary(principal) = budget else {
        return false;
    };
    let offset = match principal {
        ReceiptPrincipal::Node(node) if node == returned => 0,
        ReceiptPrincipal::Node(node) if node == leader => 1,
        ReceiptPrincipal::Account(_) if commands == ReturnCommands::WithFixtureOperator => 2,
        _ => return false,
    };
    let Ok(Record::ReceiptQueue(mut queue)) = crate::database::decode(value) else {
        return false;
    };
    let read = |key| {
        let encoded = Blob(encode(&key).ok()?);
        let row = now.iter().find(|row| row.first() == Some(&encoded))?;
        let Blob(data) = row.get(1)? else { return None };
        crate::database::decode::<Record>(data).ok()
    };
    for base in [FIRST_CONTROL, SECOND_CONTROL] {
        let Some(Record::BudgetReceipt { key, .. }) =
            read(RecordKey::BudgetReceipt(budget, queue.tail))
        else {
            return false;
        };
        if key.principal != principal
            || key.operation_id != Uuid::from_u128((base + offset).into())
            || !matches!(
                read(RecordKey::Receipt(key)),
                Some(Record::Receipt {
                    outcome: Outcome::V1(Applied::Resource(_)),
                    ..
                })
            )
        {
            return false;
        }
        let Some(tail) = queue.tail.checked_add(1) else {
            return false;
        };
        queue.tail = tail;
    }
    queue.listed && read(RecordKey::ReceiptQueue(budget)) == Some(Record::ReceiptQueue(queue))
}

const FIRST_CONTROL: u64 = 0x7e_1010;
const SECOND_CONTROL: u64 = 0x7e_2010;

/// Preserve existing rows, including earlier receipts and queue entries.
/// A placement hold may add the returned node's drain.
fn bookkeeping_only(
    before: &[Vec<rusqlite::types::Value>],
    now: &[Vec<rusqlite::types::Value>],
    returned: NodeActor,
    leader: NodeActor,
    commands: ReturnCommands,
) -> Result<(), Refusal> {
    use rusqlite::types::Value;
    let key = |row: &[Value]| match row.first() {
        Some(Value::Blob(key)) => crate::database::decode::<RecordKey>(key).ok(),
        _ => None,
    };
    for row in before.iter().filter(|row| !now.contains(row)) {
        match key(row) {
            Some(RecordKey::Maintenance) if now.iter().any(|new| new.first() == row.first()) => {}
            Some(RecordKey::ReceiptQueue(_)) => {
                if !queue_appended(row, now, returned, leader, commands) {
                    return refuse("a receipt queue changed beyond the two control commands");
                }
            }
            _ => return refuse("a control changed or deleted an unrelated existing record"),
        }
    }
    for row in now.iter().filter(|row| !before.contains(row)) {
        match key(row) {
            Some(
                RecordKey::Maintenance
                | RecordKey::PruneQueue(_)
                | RecordKey::Receipt(_)
                | RecordKey::ReceiptQueue(_)
                | RecordKey::BudgetReceipt(_, _),
            ) => {}
            Some(RecordKey::PermanentDrain(node)) if node == returned => {}
            _ => return refuse("a control added an unrelated record"),
        }
    }
    Ok(())
}

/// The committed roster revision, which no refusal and no return may move.
async fn roster(store: &SqliteStore) -> Result<crate::replication::Revision, Refusal> {
    store
        .view()
        .await
        .ok()
        .and_then(|view| view.committed.revision)
        .ok_or_else(|| Refusal("the committed roster could not be read".into()))
}

#[derive(Clone, Copy, Debug)]
enum Probe {
    Inventory,
    Placement,
    Configuration,
}

impl ReturnCommands {
    fn probes(self) -> &'static [Probe] {
        use Probe::*;
        match self {
            Self::Nodes => &[Inventory, Placement],
            Self::WithFixtureOperator => &[Inventory, Placement, Configuration],
        }
    }
}

impl Session {
    /// Every record but the returning node's own rows and the revocation
    /// journal: what the return must leave exactly as it found it,
    /// including the other nodes' volume ledgers.
    fn unrelated(&self, node: Uuid) -> Vec<Vec<rusqlite::types::Value>> {
        let skipped: Vec<_> = [
            node_key(node),
            RecordKey::CapacityLedger(node),
            RecordKey::MeshFences,
        ]
        .iter()
        .map(|key| rusqlite::types::Value::Blob(encode(key).unwrap()))
        .collect();
        let mut rows = self.records();
        rows.retain(|row| !skipped.contains(&row[0]));
        rows
    }

    /// The node's own report and the scheduler's placement hold can run
    /// on any copy. Only a synthetic fixture supplies an operator.
    fn command(
        &self,
        node: NodeActor,
        at: &Node,
        seq: u64,
        probe: Probe,
    ) -> Result<Command, Refusal> {
        use crate::tests::command;
        Ok(match probe {
            Probe::Inventory => {
                let mut inventory = at.inventory.clone();
                inventory.reported_at = inventory
                    .reported_at
                    .checked_add(1)
                    .ok_or_else(|| Refusal("inventory timestamp overflow".into()))?;
                command(
                    Actor::Node(node),
                    seq,
                    None,
                    Mutation::ReportInventory {
                        node_id: node.node_id,
                        incarnation: node.incarnation,
                        inventory,
                    },
                )
            }
            Probe::Placement => command(
                Actor::Node(actor(&self.row(self.marker.node_id)?)),
                seq + 1,
                None,
                Mutation::SetPlacementHold {
                    node,
                    expected_revision: at.cluster.ledger_revision,
                    hold: PlacementHold {
                        fenced: false,
                        draining: !at.cluster.placement.draining,
                    },
                },
            ),
            Probe::Configuration => command(
                crate::tests::operator(),
                seq + 2,
                Some(at.version),
                Mutation::ConfigureNode {
                    node,
                    name: Some(format!("returned-{seq}")),
                    roles: None,
                    budgets: None,
                    tenancy: None,
                },
            ),
        })
    }

    /// Commands for the returning node's earlier incarnation are refused as
    /// stale, whoever sends them, and leave every record and the roster as
    /// they were. `seq` keeps each round's operations distinct.
    async fn earlier_incarnation_refused(
        &self,
        node: &Returning,
        seq: u64,
        commands: ReturnCommands,
    ) -> Result<(), Refusal> {
        let store = self.store()?;
        let current = self.row(node.previous.node_id)?;
        if actor(&current) != node.next || current.cluster.state != NodeState::Active {
            return refuse("the promoted node is not at its new incarnation");
        }
        let (records, revision) = (self.records(), roster(store).await?);
        for &probe in commands.probes() {
            let command = self.command(node.previous, &current, seq, probe)?;
            let outcome = store
                .propose(command)
                .await
                .or_else(|_| refuse("a command for the earlier incarnation was not decided"))?;
            if outcome != rejected(ErrorCode::StaleIncarnation) {
                return match outcome {
                    Outcome::V1(Applied::Rejected(code)) => refuse(format!(
                        "earlier incarnation {probe:?} returned {code:?} instead of StaleIncarnation"
                    )),
                    _ => refuse(format!("earlier incarnation {probe:?} was not refused")),
                };
            }
        }
        if self.records() != records || roster(store).await? != revision {
            return refuse("a refused earlier-incarnation command changed the store");
        }
        Ok(())
    }

    /// The same commands for the current incarnation apply: the
    /// refusals are the incarnation's, not the cluster state's or the
    /// sender's. They grant the node nothing.
    async fn new_incarnation_applies(
        &self,
        node: &Returning,
        seq: u64,
        commands: ReturnCommands,
    ) -> Result<(), Refusal> {
        let store = self.store()?;
        let revision = roster(store).await?;
        for &probe in commands.probes() {
            let at = self.row(node.next.node_id)?;
            let command = self.command(node.next, &at, seq, probe)?;
            let outcome = store
                .propose(command)
                .await
                .or_else(|_| refuse("a command for the new incarnation was not decided"))?;
            match outcome {
                Outcome::V1(Applied::Resource(_)) => {}
                Outcome::V1(Applied::Rejected(code)) => {
                    return refuse(format!("new incarnation {probe:?} returned {code:?}"))
                }
                _ => return refuse("a command for the new incarnation did not apply"),
            }
        }
        let after = self.row(node.next.node_id)?;
        if after.cluster.roles.control
            || after.cluster.control_ca.is_some()
            || after.cluster.state != NodeState::Active
            || roster(store).await? != revision
        {
            return refuse("the controls at the new incarnation changed its authority");
        }
        Ok(())
    }

    /// The whole return of the lost voter, from the old epoch's refusals to
    /// the old incarnation's refused commands after a further restart.
    /// In the `held-return` stage only: the held executions and
    /// confirmations the selected source had, read again from the running
    /// store's database file, independently of this stage's own records.
    fn checkpoint(
        &self,
        watch: Option<&super::super::held_return::Watch<'_>>,
        checks: &mut usize,
        place: &str,
    ) -> Result<(), Refusal> {
        if let Some(watch) = watch {
            watch.unchanged(&self.path, self.marker, place)?;
            *checks += 1;
        }
        Ok(())
    }

    async fn returned(
        &mut self,
        lost: &ReturningVoter,
        watch: Option<&super::super::held_return::Watch<'_>>,
        commands: ReturnCommands,
        report: &mut Report,
        mut peer: Option<guest::Companion>,
    ) -> Result<(), Refusal> {
        let mut checks = 0;
        let node = &lost.node;
        let id = node.previous.node_id;
        if self.gate.boot.is_some() {
            if peer.is_none() {
                return refuse("the recovering voter has no companion");
            }
            guest::require_lab_profile(self, report).await?;
        } else if !self.commit_profile().await? {
            report.put("return_lost", "skipped:test-timing-profile-refused");
            return Ok(());
        }
        let published = self.row(id)?;
        let others = self.others(id);
        let unrelated = self.unrelated(id);
        let journal = fences(&self.path);
        let revision = roster(self.store()?).await?;
        let before = self.records();
        self.checkpoint(watch, &mut checks, "returning")?;
        let mut fenced_starts = 0;

        // The old epoch's identity is refused outright, and so is any offer
        // that is not from an earlier epoch.
        if let Some(copy) = &lost.surrendered {
            copy.check(self.store()?).await?;
            fenced_starts += 1;
        } else {
            crate::replication::check_old_epoch_vote_and_append(self.store()?, lost.old)
                .await
                .or_else(refuse)?;
        }
        report.put("return_lost_old_epoch_refusals", 2);
        let current = self.marker.epoch;
        for (epoch, code) in [
            (current, ErrorCode::Forbidden),
            (current + 1, ErrorCode::InvalidRequest),
        ] {
            let outcome = self
                .join_offer(node, Some(epoch), &node.enrolment, MESH_KEY)
                .await?;
            if outcome != rejected(code) || self.records() != before {
                return refuse("an offer from the current or a later epoch was accepted");
            }
        }
        report.put("return_lost_current_epoch_offer", "refused");

        // The recorded enrolment key and a fresh mesh key, nothing else.
        if self.join(node, WRONG_ENROLMENT).await? != rejected(ErrorCode::InvalidCredentials)
            || self.records() != before
        {
            return refuse("a wrong enrolment key was accepted or changed domain records");
        }
        report.put("return_lost_wrong_enrolment", "refused");
        if self
            .join_offer(node, None, &node.enrolment, &lost.frozen_mesh_key)
            .await?
            != rejected(ErrorCode::InvalidCredentials)
            || self.records() != before
        {
            return refuse("the old mesh key was accepted or changed domain records");
        }
        if lost.surrendered.is_some() {
            report.put("survivor_old_mesh_key", "refused");
        } else {
            report.put("return_lost_revoked_mesh_key", "refused");
        }
        self.refused_admission(node, 1).await?;
        report.put("return_lost_early_admission", "refused");

        let (decision, mesh) = match &mut peer {
            None => (self.join(node, &node.enrolment).await?, MESH_KEY.to_owned()),
            Some(companion) => {
                let request = companion.join(self, lost).await?;
                let mesh = request.mesh_public_key.clone();
                let decision = self
                    .store()?
                    .rejoin_survivor(AuthenticatedRejoin::from_authenticated(request))
                    .await
                    .or_else(|_| refuse("the authenticated join could not be proposed"))?;
                (decision, mesh)
            }
        };
        match decision {
            Outcome::V1(Applied::Empty) => {}
            outcome if outcome == rejected(ErrorCode::NodeHasReservations) => {
                if self.records() != before {
                    return refuse("a refused join changed the domain state");
                }
                report.put("return_lost", "skipped:node-has-demands");
                return Ok(());
            }
            _ => return refuse("the store refused the join for another reason"),
        }
        let joined = self.fences_after_join(node, &journal)?;
        if !joined
            .revocations
            .values()
            .any(|fence| fence.target == node.previous && fence.public_key == lost.frozen_mesh_key)
        {
            return refuse("join did not fence the old mesh key");
        }
        let row = self.row(id)?;
        if row.cluster.state != NodeState::Joining
            || row.cluster.incarnation != node.next.incarnation
            || row.cluster.identity.mesh_public_key != mesh
            || row.cluster.identity.enrolment_public_key.as_deref() != Some(&node.enrolment)
            || row.cluster.roles.control
            || row.cluster.control_ca.is_some()
            || joined.allows(node.next, &mesh)
            || self.others(id) != others
            || self.unrelated(id) != unrelated
        {
            return refuse("the joined node is not alone in quarantine");
        }
        report.put("return_lost_join", "quarantined");

        self.close().await?;
        self.start().await?;
        if let Some(copy) = &lost.surrendered {
            copy.check(self.store()?).await?;
            fenced_starts += 1;
        }
        if self.row(id)? != row || fences(&self.path) != joined {
            return refuse("the quarantine did not survive a restart");
        }
        report.put("return_lost_quarantine_restart", "verified");
        self.checkpoint(watch, &mut checks, "quarantined")?;
        self.refused_admission(node, 2).await?;
        report.put("return_lost_quarantine_admission", "refused");

        let mut cleanup = Self::exact_cleanup(node, &row, &joined);
        cleanup.mesh_public_key.clone_from(&mesh);
        let mut certificate = self.leader_certificate()?;
        if let Some(companion) = &mut peer {
            (cleanup, certificate) = companion.cleanup(&cleanup, &certificate.issuer).await?;
        }
        let before = self.records();
        if self.gate.boot.is_none() {
            self.gate.set(SECOND);
        }
        let mismatched = self
            .advance(
                node.previous,
                &cleanup,
                &certificate,
                &mut RejoinPromotionObservation::default(),
            )
            .await?;
        let stale = RejoinCleanup {
            revocations_through: cleanup.revocations_through.saturating_sub(1),
            ..cleanup.clone()
        };
        let stale = self.drained(&stale, &certificate, 100 * SECOND).await?;
        let wrong = RejoinCleanup {
            enrolment_public_key: WRONG_ENROLMENT.into(),
            ..cleanup.clone()
        };
        let wrong = self.drained(&wrong, &certificate, 200 * SECOND).await?;
        // A report for the old incarnation is stale, not merely unmatched.
        // It closes nothing, so it needs no drain.
        let earlier = RejoinCleanup {
            node: node.previous,
            ..cleanup.clone()
        };
        let earlier = self
            .advance(
                node.previous,
                &earlier,
                &certificate,
                &mut RejoinPromotionObservation::default(),
            )
            .await?;
        if mismatched != RejoinPromotionStep::SenderMismatch
            || stale != RejoinPromotionStep::Refused(ErrorCode::VersionConflict)
            || wrong != RejoinPromotionStep::Refused(ErrorCode::InvalidCredentials)
            || earlier != RejoinPromotionStep::Refused(ErrorCode::StaleIncarnation)
            || self.records() != before
        {
            return refuse("wrong cleanup evidence was accepted or changed domain records");
        }
        report.put("return_lost_wrong_cleanup_refusals", 4);

        if self.drained(&cleanup, &certificate, 300 * SECOND).await?
            != RejoinPromotionStep::Promoted
        {
            return refuse("exact cleanup and a full drain did not promote the node");
        }
        let promoted = self.row(id)?;
        let mut closed = joined.clone();
        for fence in closed.revocations.values_mut() {
            if fence.target.node_id == id && fence.cleaned.is_none() {
                fence.cleaned = Some(node.next);
            }
        }
        if promoted.cluster.state != NodeState::Active
            || fences(&self.path) != closed
            || !closed.allows(node.next, &mesh)
            || self.others(id) != others
            || self.unrelated(id) != unrelated
        {
            return refuse("the promotion changed more than the returning node's quarantine");
        }
        report.put("return_lost_promotion", "promoted");
        self.checkpoint(watch, &mut checks, "promoted")?;
        report.put("return_lost_other_revocations", "unchanged");
        report.put("return_lost_unrelated_records", "unchanged");

        // No authority came back with the node. It holds the control role
        // and CA it had when published, which is none, it is no voter and
        // no learner, and the domain's learner rule still refuses it.
        if promoted.cluster.roles != published.cluster.roles
            || promoted.cluster.roles.control
            || promoted.cluster.control_ca.is_some()
            || !self
                .store()?
                .is_sole_voter()
                .await
                .or_else(|_| refuse("the roster could not be read"))?
            || roster(self.store()?).await? != revision
        {
            return refuse("the return restored authority or changed the roster");
        }
        *self.effect.evaluated.lock().unwrap() = None;
        self.refused_admission(node, 3).await?;
        if self.effect.evaluated.lock().unwrap().take() != Some((node.next, false)) {
            return refuse("learner admission did not reach the returning node's domain rule");
        }
        report.put("return_lost_authority", "none-restored");
        report.put("return_lost_voter_claim", "none");

        // Commands for the earlier incarnation stay refused, and those for
        // the new one apply, before and after a further restart. The
        // refusals write nothing; the controls write only the node's own
        // rows and the bookkeeping of the commands themselves.
        self.earlier_incarnation_refused(node, 0x7e_1000, commands)
            .await?;
        if self.unrelated(id) != unrelated {
            return refuse("a refused command changed an unrelated record");
        }
        self.new_incarnation_applies(node, FIRST_CONTROL, commands)
            .await?;
        let applied = self.unrelated(id);
        self.close().await?;
        self.start().await?;
        if let Some(copy) = &lost.surrendered {
            copy.check(self.store()?).await?;
            fenced_starts += 1;
            report.put("survivor_fenced_starts", fenced_starts);
        }
        if self.row(id)?.cluster.state != NodeState::Active
            || actor(&self.row(id)?) != node.next
            || !fences(&self.path).allows(node.next, &mesh)
            || self.unrelated(id) != applied
        {
            return refuse("the promotion did not survive a restart");
        }
        self.checkpoint(watch, &mut checks, "restarted")?;
        self.earlier_incarnation_refused(node, 0x7e_2000, commands)
            .await?;
        if self.unrelated(id) != applied {
            return refuse("a refused command changed an unrelated record");
        }
        self.new_incarnation_applies(node, SECOND_CONTROL, commands)
            .await?;
        self.checkpoint(watch, &mut checks, "returned")?;
        if watch.is_some() {
            report.put("held_return_checkpoints", checks);
        }
        report.put(
            "return_lost_commands",
            match commands {
                ReturnCommands::Nodes => "inventory,placement",
                ReturnCommands::WithFixtureOperator => "inventory,placement,configuration",
            },
        );
        report.put(
            "return_lost_earlier_incarnation_refusals",
            2 * commands.probes().len(),
        );
        report.put(
            "return_lost_new_incarnation_controls",
            2 * commands.probes().len(),
        );
        if fences(&self.path) != closed
            || self.others(id) != others
            || roster(self.store()?).await? != revision
        {
            return refuse("a command changed more than the returned node's own rows");
        }
        bookkeeping_only(
            &unrelated,
            &self.unrelated(id),
            node.next,
            actor(&self.row(self.marker.node_id)?),
            commands,
        )?;
        if let Some(companion) = &mut peer {
            companion.confirm().await?;
            report.put("guest_return_confirmed", true);
        }
        report.put("return_lost", "returned:control-role-not-restored");
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Regular tests on private fixture stores.

const LOST: u128 = 2;
/// A host-only node of the fixture roster, and a node that left no row.
const HOST: u128 = 7;
const RETIRED: u128 = 20;

/// How the frozen survivor differs from the plain one-of-two fixture.
#[derive(Clone, Copy, Default)]
pub(in super::super) struct Frozen {
    /// The lost voter's frozen row records no enrolment key.
    pub(in super::super) no_enrolment: bool,
    /// The lost voter holds a volume copy.
    pub(in super::super) lost_copy: bool,
    /// The lost voter's current key was already revoked as an ordinary
    /// loss, before the recovery.
    pub(in super::super) already_revoked: bool,
}

/// One survivor of two, frozen on a roster whose lost voter's row records an
/// enrolment key, beside unrelated state a return must leave alone: the
/// survivor's own volume copy, a revoked host and a retired node's revocation.
pub(in super::super) async fn enrolled_lone(frozen: Frozen) -> Survivor {
    let lone = Survivor::with_snapshot(CANDIDATE, false).await;
    pin_solo_roster(&lone).await;
    plant_roster(&[&lone], 2, lone.membership().log_id().unwrap());
    enroll(&lone, frozen);
    lone
}

/// Give the planted roster's lost voter the enrolment key, volume copy and
/// revocation journal `frozen` asks for, beside the unrelated state.
pub(in super::super) fn enroll(lone: &Survivor, frozen: Frozen) {
    let lost = Uuid::from_u128(LOST);
    let db = lone.db();
    let mut rows = crate::records::Rows::new(&db, None);
    let mut row = nodes(&lone.path).remove(&lost).unwrap();
    if !frozen.no_enrolment {
        let spki =
            rcgen::PublicKeyData::subject_public_key_info(&rcgen::KeyPair::generate().unwrap());
        row.cluster.identity.enrolment_public_key =
            Some(base64::engine::general_purpose::STANDARD.encode(spki));
    }
    rows.put(node_key(lost), Record::Resource(Resource::Node(row)))
        .unwrap();
    for (id, copy) in [(lone.local.node_id, true), (lost, frozen.lost_copy)] {
        if copy {
            let mut ledger = match rows.get(&RecordKey::CapacityLedger(id)).unwrap() {
                Some(Record::CapacityLedger(ledger)) => ledger,
                _ => Default::default(),
            };
            ledger.volume_copies.insert(Uuid::from_u128(9), 1);
            rows.put(
                RecordKey::CapacityLedger(id),
                Record::CapacityLedger(ledger),
            )
            .unwrap();
        }
    }
    let mut journal = canaveral_domain::MeshFences::default();
    journal
        .revocations
        .insert(MeshRevision::at(1), fence(RETIRED, 1, "retired-20"));
    journal
        .revocations
        .insert(MeshRevision::at(2), fence(HOST, 1, "mesh-key-7"));
    if frozen.already_revoked {
        journal
            .revocations
            .insert(MeshRevision::at(3), fence(LOST, 1, "mesh-key-2"));
    }
    rows.put(RecordKey::MeshFences, Record::MeshFences(journal))
        .unwrap();
}

async fn return_lost_run(survivors: &[&Survivor]) -> Result<Report, Refusal> {
    let root = Root::new(survivors);
    let (_, digest) = root.derive_and_sign(survivors.len()).await;
    root.run(Stage::ReturnLost, &digest).await
}

/// What a returned lost voter must report, in order.
const RETURNED: [(&str, &str); 22] = [
    ("stage", "return-lost"),
    ("survivors", "1"),
    ("voters", "2"),
    ("lost_voters", "1"),
    ("readback", "verified"),
    ("first_start", "verified"),
    ("restart", "verified"),
    ("return_lost_old_epoch_refusals", "2"),
    ("return_lost_current_epoch_offer", "refused"),
    ("return_lost_wrong_enrolment", "refused"),
    ("return_lost_revoked_mesh_key", "refused"),
    ("return_lost_early_admission", "refused"),
    ("return_lost_join", "quarantined"),
    ("return_lost_quarantine_restart", "verified"),
    ("return_lost_quarantine_admission", "refused"),
    ("return_lost_wrong_cleanup_refusals", "4"),
    ("return_lost_promotion", "promoted"),
    ("return_lost_other_revocations", "unchanged"),
    ("return_lost_unrelated_records", "unchanged"),
    ("return_lost_authority", "none-restored"),
    ("return_lost_voter_claim", "none"),
    ("return_lost_earlier_incarnation_refusals", "6"),
];

fn assert_returned(result: &Report, lost: Uuid, candidate: Uuid) {
    assert_eq!(
        result.get("return_lost_commands"),
        Some("inventory,placement,configuration")
    );
    for (key, value) in RETURNED {
        assert_eq!(result.get(key), Some(value), "{key}");
    }
    assert_eq!(
        result.get("return_lost_new_incarnation_controls"),
        Some("6")
    );
    assert_eq!(
        result.get("return_lost"),
        Some("returned:control-role-not-restored")
    );
    assert_eq!(result.get("inputs_unchanged"), Some("true"));
    // Nothing the stage prints names a node, a key or a certificate.
    let printed = format!("{:?}", result.0);
    for id in [lost, candidate] {
        assert!(!printed.contains(&id.to_string()));
    }
    for secret in [MESH_KEY, CERTIFICATE, WRONG_ENROLMENT, "mesh-key-2"] {
        assert!(!printed.contains(secret));
    }
}

#[tokio::test]
async fn the_driver_returns_the_lost_voter_of_one_of_two_through_the_actual_store() {
    let lone = enrolled_lone(Frozen::default()).await;
    let original = frozen_bytes(&lone);
    let result = return_lost_run(&[&lone]).await.unwrap();
    assert_returned(&result, Uuid::from_u128(LOST), lone.local.node_id);
    assert_eq!(result.get("survivor_0_renewal_roster_pinned"), Some("true"));
    // The stage is the one-of-two stage: no other survivor is fenced, and
    // it reports nothing of the `rejoin` stage.
    for field in FENCED_COUNTERS {
        assert_eq!(result.get(field), None, "{field}");
    }
    assert_eq!(result.get("rejoin"), None);
    assert_eq!(frozen_bytes(&lone), original);
}

#[tokio::test]
async fn a_leaders_existing_queue_accepts_only_the_two_matching_control_receipts() {
    use canaveral_domain::persistence::{ReceiptBudget, ReceiptKey, ReceiptPrincipal};
    use canaveral_domain::{Fingerprint, ReceiptQueue};
    use rusqlite::types::Value::Blob;
    let lone = enrolled_lone(Frozen::default()).await;
    let mut roster = nodes(&lone.path);
    let node = roster.remove(&Uuid::from_u128(LOST)).unwrap();
    let returned = actor(&node);
    let leader = actor(&roster[&Uuid::from_u128(CANDIDATE)]);
    let principal = ReceiptPrincipal::Node(leader);
    let budget = ReceiptBudget::Ordinary(principal);
    let row = |key: RecordKey, value: Record| {
        vec![Blob(encode(&key).unwrap()), Blob(encode(&value).unwrap())]
    };
    let queue = |head, tail| {
        row(
            RecordKey::ReceiptQueue(budget),
            Record::ReceiptQueue(ReceiptQueue {
                head,
                tail,
                listed: true,
            }),
        )
    };
    let before = vec![queue(0, 5)];
    let mut after = vec![queue(0, 7)];
    for (position, base) in [(5, FIRST_CONTROL), (6, SECOND_CONTROL)] {
        let key = ReceiptKey {
            principal,
            method: "INTERNAL".into(),
            path: "/test".into(),
            operation_id: Uuid::from_u128((base + 1).into()),
        };
        after.push(row(
            RecordKey::BudgetReceipt(budget, position),
            Record::BudgetReceipt {
                at: 10,
                key: key.clone(),
            },
        ));
        after.push(row(
            RecordKey::Receipt(key),
            Record::Receipt {
                at: 10,
                fingerprint: Fingerprint::of(b"test"),
                outcome: Applied::Resource(Resource::Node(node.clone())).into(),
            },
        ));
    }
    let check =
        |rows: &[_]| bookkeeping_only(&before, rows, returned, leader, ReturnCommands::Nodes);
    check(&after).unwrap();
    for index in 0..after.len() {
        let mut missing = after.clone();
        missing.remove(index);
        assert!(check(&missing).is_err());
    }
    for wrong in [queue(1, 7), queue(0, 8), queue(0, 6)] {
        let mut changed = after.clone();
        changed[0] = wrong;
        assert!(check(&changed).is_err());
    }
    // A receipt in a different position is not the expected append.
    after[1][0] = Blob(encode(&RecordKey::BudgetReceipt(budget, 3)).unwrap());
    assert!(check(&after).is_err());
}

#[tokio::test]
async fn a_detached_return_needs_no_fixture_operator_session() {
    let lone = enrolled_lone(Frozen::default()).await;
    let Actor::Session(session) = crate::tests::operator() else {
        unreachable!()
    };
    assert_eq!(
        lone.db()
            .execute(
                "DELETE FROM records WHERE key = ?1",
                [encode(&RecordKey::Session(session)).unwrap()],
            )
            .unwrap(),
        1
    );
    let root = Root::new(&[&lone]);
    let (_, digest) = root.derive_and_sign(1).await;
    let before = root.snapshot();
    let result = run(root.path(), Stage::ReturnLost, &digest, NOW)
        .await
        .unwrap();
    root.assert_clean();
    assert_eq!(root.snapshot(), before);
    assert_eq!(
        result.get("return_lost"),
        Some("returned:control-role-not-restored")
    );
    assert_eq!(
        result.get("return_lost_earlier_incarnation_refusals"),
        Some("4")
    );
    assert_eq!(
        result.get("return_lost_new_incarnation_controls"),
        Some("4")
    );
    assert_eq!(
        result.get("return_lost_commands"),
        Some("inventory,placement")
    );
}

#[tokio::test]
async fn the_driver_returns_a_lost_voter_whose_key_was_already_revoked() {
    // An ordinary loss revoked the key before the recovery. The recovery
    // keeps that revocation and marks it for the next incarnation.
    let lone = enrolled_lone(Frozen {
        already_revoked: true,
        ..Frozen::default()
    })
    .await;
    let result = return_lost_run(&[&lone]).await.unwrap();
    assert_eq!(result.get("readback_lost_already_revoked"), Some("1"));
    assert_eq!(result.get("readback_lost_revocations"), Some("0"));
    assert_returned(&result, Uuid::from_u128(LOST), lone.local.node_id);
}

#[tokio::test]
async fn the_driver_skips_a_return_it_cannot_rehearse_from_the_cut_and_frozen_row() {
    // The frozen row records no enrolment key to rejoin under.
    let lone = enrolled_lone(Frozen {
        no_enrolment: true,
        ..Frozen::default()
    })
    .await;
    let missing = return_lost_run(&[&lone]).await.unwrap();
    assert_eq!(missing.get("restart"), Some("verified"));
    assert_eq!(
        missing.get("return_lost"),
        Some("skipped:no-frozen-enrolment")
    );
    assert_eq!(missing.get("return_lost_join"), None);

    // A volume copy whose presence the driver cannot report.
    let lone = enrolled_lone(Frozen {
        lost_copy: true,
        ..Frozen::default()
    })
    .await;
    let held = return_lost_run(&[&lone]).await.unwrap();
    assert_eq!(
        held.get("return_lost"),
        Some("skipped:node-has-volume-copies")
    );
    assert_eq!(held.get("return_lost_join"), None);

    // No publication, so nothing to return to.
    let lone = enrolled_lone(Frozen::default()).await;
    lone.extend(lone.applied().committed_leader_id().term + 1);
    let unpublished = return_lost_run(&[&lone]).await.unwrap();
    assert_eq!(
        unpublished.get("return_lost"),
        Some("skipped:publication-skipped")
    );
    assert_eq!(
        unpublished.get("restart"),
        Some("skipped:publication-skipped")
    );
}

#[tokio::test]
async fn the_driver_refuses_return_lost_unless_one_of_two_survived() {
    let candidate = Survivor::with_snapshot(CANDIDATE, false).await;
    let source = Survivor::with_snapshot(SOURCE, true).await;
    let activation = candidate.membership().log_id().unwrap();
    plant_roster(&[&candidate, &source], 4, activation);
    assert_eq!(
        return_lost_run(&[&candidate, &source]).await.err(),
        Some(Refusal("return-lost requires one survivor of two".into()))
    );
    // The `rejoin` stage's own one-of-two skip is unchanged.
    let lone = enrolled_lone(Frozen::default()).await;
    let root = Root::new(&[&lone]);
    let (_, digest) = root.derive_and_sign(1).await;
    let rejoin = root.run(Stage::Rejoin, &digest).await.unwrap();
    assert_eq!(rejoin.get("rejoin"), Some("skipped:no-other-survivor"));
    assert_eq!(rejoin.get("return_lost"), None);
}

#[tokio::test]
async fn the_stage_names_the_lost_voter_from_the_cut_and_refuses_a_published_image_that_departs() {
    let lone = enrolled_lone(Frozen::default()).await;
    let (_work, mut cut, winner, published) = published_copies(&[&lone]).await;
    let receipt = published.receipt.clone();
    let lost = Uuid::from_u128(LOST);
    let name = |cut: &Cut, published: &VerifiedPublication| {
        let expected = Expected::of(cut, winner, &receipt).unwrap();
        lost_voter(published, cut, &expected)
    };

    // As published, it is the cut's lost voter under its frozen identity.
    let found = name(&cut, &published).unwrap().ok().unwrap();
    assert_eq!(found.node.previous.node_id, lost);
    assert_eq!(
        found.node.next.incarnation,
        found.node.previous.incarnation + 1
    );
    assert_eq!(found.frozen_mesh_key, "mesh-key-2");
    assert_eq!(found.old.node_id, lost);
    assert_eq!(found.old.epoch, cut.epoch);

    // A frozen survivor with no row for it has nothing to return.
    let frozen_keys = cut.survivors[0].inspection.frozen.node_keys.clone();
    cut.survivors[0].inspection.frozen.node_keys.remove(&lost);
    assert_eq!(
        name(&cut, &published).unwrap().err(),
        Some("no-frozen-node")
    );
    cut.survivors[0].inspection.frozen.node_keys = frozen_keys;

    // A cut that does not list it as a lost voter is not the cut approved.
    let listed = std::mem::take(&mut cut.lost);
    assert_eq!(
        name(&cut, &published).err(),
        Some(Refusal("return-lost requires one survivor of two".into()))
    );
    cut.lost = listed;

    let edit = |change: &dyn Fn(&mut canaveral_domain::Node)| {
        let db = Connection::open(&published.target).unwrap();
        let mut row = nodes(&published.target).remove(&lost).unwrap();
        change(&mut row);
        crate::records::Rows::new(&db, None)
            .put(node_key(lost), Record::Resource(Resource::Node(row)))
            .unwrap();
    };
    let original = nodes(&published.target).remove(&lost).unwrap();
    let restore = || edit(&|row| *row = original.clone());

    // The published row changed the enrolment key the frozen row recorded.
    edit(&|row| {
        row.cluster.identity.enrolment_public_key =
            Some(base64::engine::general_purpose::STANDARD.encode(
                rcgen::PublicKeyData::subject_public_key_info(&rcgen::KeyPair::generate().unwrap()),
            ));
    });
    assert_eq!(
        name(&cut, &published).err(),
        Some(Refusal(
            "the published node row departs from the frozen survivor's record".into()
        ))
    );
    restore();
    // Or its mesh key, or its incarnation.
    edit(&|row| row.cluster.identity.mesh_public_key = "another-key".into());
    assert_eq!(
        name(&cut, &published).err(),
        Some(Refusal(
            "the published node row departs from the frozen survivor's record".into()
        ))
    );
    restore();
    edit(&|row| row.cluster.incarnation += 1);
    assert_eq!(
        name(&cut, &published).unwrap().err(),
        Some("stale-incarnation")
    );
    restore();
    // A node that is not active cannot be taken back.
    edit(&|row| row.cluster.state = NodeState::Joining);
    assert_eq!(
        name(&cut, &published).unwrap().err(),
        Some("node-not-active")
    );
    restore();
    // A row still holding control authority is not the published one.
    edit(&|row| row.cluster.roles.control = true);
    assert_eq!(
        name(&cut, &published).unwrap().err(),
        Some("lost-node-keeps-control-authority")
    );
    restore();
    assert!(name(&cut, &published).unwrap().is_ok());

    // The revocation the publication wrote is the one the return closes.
    let db = Connection::open(&published.target).unwrap();
    let revision = fences(&published.target)
        .revocations
        .iter()
        .find(|(_, fence)| fence.target.node_id == lost)
        .map(|(revision, _)| *revision)
        .unwrap();
    let original = fences(&published.target);
    let change = |edit: &dyn Fn(&mut canaveral_domain::MeshRevocation)| {
        let mut journal = original.clone();
        edit(journal.revocations.get_mut(&revision).unwrap());
        crate::records::Rows::new(&db, None)
            .put(RecordKey::MeshFences, Record::MeshFences(journal))
            .unwrap();
    };
    change(&|fence| fence.public_key = "another-key".into());
    assert_eq!(
        name(&cut, &published).err(),
        Some(Refusal(
            "the lost node's revocation names another key".into()
        ))
    );
    change(&|fence| {
        fence.cleaned = Some(NodeActor {
            node_id: lost,
            incarnation: 2,
        })
    });
    assert_eq!(
        name(&cut, &published).unwrap().err(),
        Some("lost-revocation-closed")
    );
    change(&|fence| fence.recovery_incarnation = Some(2));
    assert_eq!(
        name(&cut, &published).unwrap().err(),
        Some("lost-revocation-closed")
    );
    crate::records::Rows::new(&db, None)
        .put(
            RecordKey::MeshFences,
            Record::MeshFences(canaveral_domain::MeshFences::default()),
        )
        .unwrap();
    assert_eq!(
        name(&cut, &published).unwrap().err(),
        Some("no-lost-revocation")
    );
}
