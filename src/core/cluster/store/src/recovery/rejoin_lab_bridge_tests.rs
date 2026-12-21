//! A narrow, test-only door from the two-guest lab's `return` phase to the
//! `rejoin` stage's session. It lives below `rejoin_stage` only to reach its
//! private helpers (`Session`, `Returning`, the rehearsal gate and the
//! domain-rule effect); it adds no production path and no rule of its own.
//!
//! [`Authority`] is the recovered leader's side of one returning survivor on
//! its separate published store. It answers three questions, each for a
//! sender the caller took from the authenticated channel, never from a
//! frame: `Join`, a cleanup report, and a node's inventory report. Every
//! answer goes through the store's own rejoin and command paths, so the
//! store, not this file, refuses a wrong epoch, a recorded mesh key, a
//! mismatched sender, a stale watermark, a wrong enrolment key or a stale
//! incarnation, and each refusal is checked to have left the records as
//! they were.
//!
//! Stand-ins are those of the `rejoin` stage: an in-memory network, the
//! stage's test clock and qualified timing profile, a fixed fresh mesh key,
//! certificate fingerprint and CA, and an empty cleanup report whose
//! watermark is the real one the store reported. Nothing restores the
//! control role or a CA, and nothing printed names a node, key or record.

use super::*;
use canaveral_domain::{Node, PlacementHold};
use serde::{Deserialize, Serialize};

/// The fresh mesh key the fixture's returning node offers.
pub(in crate::recovery::tests::publish) const FRESH_MESH_KEY: &str = MESH_KEY;
/// An enrolment key that is not the committed one.
pub(in crate::recovery::tests::publish) const OTHER_ENROLMENT: &str = WRONG_ENROLMENT;

/// What the leader decided, in fixed words only.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::recovery::tests::publish) enum Verdict {
    /// The node is in quarantine as its next incarnation. The watermark is
    /// what the committed state holds, for the node's cleanup report.
    Joined {
        ledger_revision: u64,
        revocations_through: u64,
    },
    /// The exact cleanup and a full drain promoted the node.
    Promoted,
    /// A command of the current incarnation applied.
    Applied,
    /// The store refused, with the name of its own code or step.
    Refused(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Standing {
    Published,
    Quarantined,
    Promoted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Pending {
    Quarantine,
    Promotion,
}

pub(in crate::recovery::tests::publish) struct Authority {
    session: Session,
    node: Returning,
    /// The returning node's identity under the frozen roster, which the
    /// recovered epoch must refuse.
    old: PeerIdentity,
    stage: Standing,
    pending: Option<Pending>,
    others: BTreeMap<Uuid, Node>,
    unrelated: Vec<Vec<rusqlite::types::Value>>,
    journal: canaveral_domain::MeshFences,
    quarantined: Option<(Node, canaveral_domain::MeshFences)>,
    promoted: Option<(Node, canaveral_domain::MeshFences)>,
    clock: u64,
    seq: u64,
    report_applied: bool,
}

fn text<T>(result: Result<T, Refusal>) -> Result<T, String> {
    result.map_err(|Refusal(reason)| reason)
}

/// Every record but the returning node's own rows and the revocation
/// journal: what the return must leave exactly as it found it.
fn unrelated_of(session: &Session, node: Uuid) -> Vec<Vec<rusqlite::types::Value>> {
    let skipped: Vec<_> = [
        node_key(node),
        RecordKey::CapacityLedger(node),
        RecordKey::MeshFences,
    ]
    .iter()
    .map(|key| rusqlite::types::Value::Blob(encode(key).unwrap()))
    .collect();
    let mut rows = session.records();
    rows.retain(|row| !skipped.contains(&row[0]));
    rows
}

async fn committed_revision(store: &SqliteStore) -> Result<crate::replication::Revision, Refusal> {
    store
        .view()
        .await
        .ok()
        .and_then(|view| view.committed.revision)
        .ok_or_else(|| Refusal("the committed roster could not be read".into()))
}

/// The three commands that can name a node's incarnation: its own report,
/// the scheduler's placement hold and an operator's reconfiguration.
fn commands(
    session: &Session,
    node: NodeActor,
    at: &Node,
    seq: u64,
) -> Result<[Command; 3], Refusal> {
    let leader = actor(&session.row(session.marker.node_id)?);
    let mut inventory = at.inventory.clone();
    inventory.reported_at += 1;
    Ok([
        crate::tests::command(
            Actor::Node(node),
            seq,
            None,
            Mutation::ReportInventory {
                node_id: node.node_id,
                incarnation: node.incarnation,
                inventory,
            },
        ),
        crate::tests::command(
            Actor::Node(leader),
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
        crate::tests::command(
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
    ])
}

/// Freeze the lab's survivors on one trusted roster whose rows carry the
/// returning node's committed enrolment key: the SubjectPublicKeyInfo of its
/// own generated leaf. Both stores hold the same rows, so the selected
/// image, and the published store made from it, record that key.
pub(in crate::recovery::tests::publish) fn bind_enrolment(
    survivors: &[&Survivor],
    activation: LogId,
    returning: Uuid,
    leaf_spki: &[u8],
) {
    plant_roster(survivors, 4, activation);
    let enrolment = base64::engine::general_purpose::STANDARD.encode(leaf_spki);
    for survivor in survivors {
        let mut row = nodes(&survivor.path).remove(&returning).unwrap();
        row.cluster.identity.enrolment_public_key = Some(enrolment.clone());
        let db = survivor.db();
        crate::records::Rows::new(&db, None)
            .put(node_key(returning), Record::Resource(Resource::Node(row)))
            .unwrap();
    }
}

impl Authority {
    /// The published store of the recovered leader, started under the test
    /// clock and the stage's domain-rule effect, with the returning node
    /// read from the committed state only.
    pub(in crate::recovery::tests::publish) async fn open(
        target: &Path,
        marker: StoreMarker,
        incarnation: u64,
        publication: Arc<dyn crate::replication::MembershipDomainEffect>,
        previous: NodeActor,
        old: PeerIdentity,
    ) -> Result<Self, String> {
        text(Self::opened(target, marker, incarnation, publication, previous, old).await)
    }

    async fn opened(
        target: &Path,
        marker: StoreMarker,
        incarnation: u64,
        publication: Arc<dyn crate::replication::MembershipDomainEffect>,
        previous: NodeActor,
        old: PeerIdentity,
    ) -> Result<Self, Refusal> {
        let node = match returning(target, previous) {
            Ok(node) => node,
            Err(reason) => return refuse(format!("not-rehearsable:{reason}")),
        };
        let mut session = Session {
            path: target.to_owned(),
            marker,
            incarnation,
            effect: Arc::new(DomainRuleEffect {
                publication,
                evaluated: Mutex::default(),
            }),
            gate: Arc::default(),
            store: None,
            network: None,
        };
        session.start().await?;
        if !session.commit_profile().await? {
            return refuse("the test timing profile was refused");
        }
        let id = previous.node_id;
        Ok(Self {
            others: session.others(id),
            unrelated: unrelated_of(&session, id),
            journal: fences(target),
            session,
            node,
            old,
            stage: Standing::Published,
            pending: None,
            quarantined: None,
            promoted: None,
            clock: 0,
            seq: 0x7e_1000,
            report_applied: false,
        })
    }

    /// The enrolment key as a leaf public key (DER SubjectPublicKeyInfo),
    /// read from the committed row. The channel's pin is exactly this.
    pub(in crate::recovery::tests::publish) fn pin(&self) -> &[u8] {
        &self.node.spki
    }

    pub(in crate::recovery::tests::publish) fn previous(&self) -> NodeActor {
        self.node.previous
    }

    pub(in crate::recovery::tests::publish) fn next(&self) -> NodeActor {
        self.node.next
    }

    /// The new incarnation's report was decided.
    pub(in crate::recovery::tests::publish) fn done(&self) -> bool {
        self.report_applied
    }

    /// `Join` for `sender`, whom the caller took from the channel.
    pub(in crate::recovery::tests::publish) async fn join(
        &mut self,
        sender: NodeActor,
        epoch: Option<u64>,
        mesh: &str,
    ) -> Result<Verdict, String> {
        text(self.joined(sender, epoch, mesh).await)
    }

    async fn joined(
        &mut self,
        sender: NodeActor,
        epoch: Option<u64>,
        mesh: &str,
    ) -> Result<Verdict, Refusal> {
        let id = self.node.previous.node_id;
        let before = self.session.records();
        // The enrolment key is the committed one the channel's pin proved
        // the sender holds; nothing from a frame reaches the request.
        let outcome = self
            .session
            .store()?
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(RejoinRequest {
                node: sender,
                epoch,
                enrolment_public_key: self.node.enrolment.clone(),
                mesh_public_key: mesh.into(),
            }))
            .await
            .or_else(|_| refuse("the join could not be proposed"))?;
        match outcome {
            Outcome::V1(Applied::Rejected(code)) => {
                if self.session.records() != before {
                    return refuse("a refused join changed the domain records");
                }
                return Ok(Verdict::Refused(format!("{code:?}")));
            }
            Outcome::V1(Applied::Empty) => {}
            _ => return refuse("the store answered the join with something else"),
        }
        if sender != self.node.previous || self.stage != Standing::Published {
            return refuse("a join was accepted from the wrong sender or stage");
        }
        let joined = self.session.fences_after_join(&self.node, &self.journal)?;
        let row = self.session.row(id)?;
        if row.cluster.state != NodeState::Joining
            || row.cluster.incarnation != self.node.next.incarnation
            || row.cluster.identity.mesh_public_key != mesh
            || row.cluster.identity.enrolment_public_key.as_deref() != Some(&self.node.enrolment)
            || row.cluster.roles.control
            || row.cluster.control_ca.is_some()
            || joined.allows(self.node.next, mesh)
            || self.session.others(id) != self.others
            || unrelated_of(&self.session, id) != self.unrelated
        {
            return refuse("the joined node is not alone in quarantine");
        }
        let verdict = Verdict::Joined {
            ledger_revision: row.cluster.ledger_revision,
            revocations_through: joined.latest_index().unwrap_or_default(),
        };
        self.quarantined = Some((row, joined));
        self.stage = Standing::Quarantined;
        self.pending = Some(Pending::Quarantine);
        Ok(verdict)
    }

    /// A cleanup report received from `sender`, the incarnation the channel
    /// proved. A report for any other incarnation, one made before `Join`
    /// or one that is not exact is the store's to refuse.
    pub(in crate::recovery::tests::publish) async fn clean(
        &mut self,
        sender: NodeActor,
        report: RejoinCleanup,
    ) -> Result<Verdict, String> {
        text(self.cleaned(sender, report).await)
    }

    async fn cleaned(
        &mut self,
        sender: NodeActor,
        report: RejoinCleanup,
    ) -> Result<Verdict, Refusal> {
        let before = self.session.records();
        let certificate = self.session.leader_certificate()?;
        let drain = sender == report.node
            && report.node == self.node.next
            && self.stage == Standing::Quarantined;
        let step = if drain {
            self.clock += 100 * SECOND;
            self.session
                .drained(&report, &certificate, self.clock)
                .await?
        } else {
            self.session.gate.set(SECOND);
            self.session
                .advance(
                    sender,
                    &report,
                    &certificate,
                    &mut RejoinPromotionObservation::default(),
                )
                .await?
        };
        if step != RejoinPromotionStep::Promoted {
            if self.session.records() != before {
                return refuse("a refused cleanup changed the domain records");
            }
            return Ok(Verdict::Refused(format!("{step:?}")));
        }
        if !drain || self.stage != Standing::Quarantined {
            return refuse("a promotion was reached from the wrong sender or stage");
        }
        self.verify_promotion().await?;
        self.stage = Standing::Promoted;
        self.pending = Some(Pending::Promotion);
        Ok(Verdict::Promoted)
    }

    /// Exact cleanup closes only the returning node's own revocation and
    /// activates it without a role or a CA.
    async fn verify_promotion(&mut self) -> Result<(), Refusal> {
        let node = &self.node;
        let id = node.previous.node_id;
        let Some((_, joined)) = self.quarantined.as_ref() else {
            return refuse("promotion without a quarantine");
        };
        let promoted = self.session.row(id)?;
        let mut closed = joined.clone();
        for fence in closed.revocations.values_mut() {
            if fence.target.node_id == id && fence.cleaned.is_none() {
                fence.cleaned = Some(node.next);
            }
        }
        if promoted.cluster.state != NodeState::Active
            || promoted.cluster.control_ca.is_some()
            || promoted.cluster.roles.control
            || fences(&self.session.path) != closed
            || !closed.allows(node.next, MESH_KEY)
            || self.session.others(id) != self.others
            || unrelated_of(&self.session, id) != self.unrelated
        {
            return refuse("the promotion changed more than the returning node's quarantine");
        }
        // The control role is the one predicate the promotion leaves
        // missing, and the domain's own learner rule still refuses.
        let ca = learner_ca();
        let eligible =
            |row: &Node| eligible_control_learner(Some(row), node.next, &ca, Some(&node.spki));
        let mut with_role = promoted.clone();
        with_role.cluster.roles.control = true;
        if eligible(&promoted) || !eligible(&with_role) {
            return refuse("the control role is not the one missing learner predicate");
        }
        *self.session.effect.evaluated.lock().unwrap() = None;
        self.session.refused_admission(node, 3).await?;
        if self.session.effect.evaluated.lock().unwrap().take() != Some((node.next, false)) {
            return refuse("learner admission did not reach the returning node's domain rule");
        }
        self.promoted = Some((promoted, closed));
        self.earlier_refused().await
    }

    /// Commands for the earlier incarnation are refused as stale, whoever
    /// sends them, and leave every record and the roster as they were.
    async fn earlier_refused(&mut self) -> Result<(), Refusal> {
        let store = self.session.store()?;
        let current = self.session.row(self.node.previous.node_id)?;
        if actor(&current) != self.node.next || current.cluster.state != NodeState::Active {
            return refuse("the promoted node is not at its new incarnation");
        }
        let (records, revision) = (self.session.records(), committed_revision(store).await?);
        self.seq += 3;
        for command in commands(&self.session, self.node.previous, &current, self.seq)? {
            let outcome = store
                .propose(command)
                .await
                .or_else(|_| refuse("a command for the earlier incarnation was not decided"))?;
            if outcome != rejected(ErrorCode::StaleIncarnation) {
                return refuse("a command for the earlier incarnation was not refused as stale");
            }
        }
        if self.session.records() != records || committed_revision(store).await? != revision {
            return refuse("a refused earlier-incarnation command changed the store");
        }
        Ok(())
    }

    /// The store's old-epoch refusals: the earlier epoch's vote and append,
    /// for the returning node's identity under the frozen roster.
    async fn old_epoch_refused(&self) -> Result<(), Refusal> {
        crate::replication::check_old_epoch_vote_and_append(self.session.store()?, self.old)
            .await
            .or_else(refuse)
    }

    /// What must follow a reply, which may restart the store: the label of
    /// the check that passed.
    pub(in crate::recovery::tests::publish) async fn settle(
        &mut self,
    ) -> Result<Option<&'static str>, String> {
        text(self.settled().await)
    }

    async fn settled(&mut self) -> Result<Option<&'static str>, Refusal> {
        let id = self.node.previous.node_id;
        match self.pending.take() {
            None => Ok(None),
            Some(Pending::Quarantine) => {
                let Some((row, joined)) = self.quarantined.clone() else {
                    return refuse("a quarantine check without a quarantine");
                };
                self.session.close().await?;
                self.session.start().await?;
                if self.session.row(id)? != row || fences(&self.session.path) != joined {
                    return refuse("the quarantine did not survive a restart");
                }
                self.session.refused_admission(&self.node, 2).await?;
                Ok(Some("quarantine-restart-verified"))
            }
            Some(Pending::Promotion) => {
                let Some((row, closed)) = self.promoted.clone() else {
                    return refuse("a promotion check without a promotion");
                };
                self.session.close().await?;
                self.session.start().await?;
                if self.session.row(id)? != row || fences(&self.session.path) != closed {
                    return refuse("the promotion did not survive a restart");
                }
                self.earlier_refused().await?;
                self.old_epoch_refused().await?;
                Ok(Some("promotion-restart-verified"))
            }
        }
    }

    /// A node's inventory report from `sender`, the incarnation the channel
    /// proved. The current incarnation's applies and grants it nothing.
    pub(in crate::recovery::tests::publish) async fn report(
        &mut self,
        sender: NodeActor,
    ) -> Result<Verdict, String> {
        text(self.reported(sender).await)
    }

    async fn reported(&mut self, sender: NodeActor) -> Result<Verdict, Refusal> {
        let id = self.node.previous.node_id;
        if self.stage != Standing::Promoted {
            return refuse("a report before the promotion");
        }
        let store = self.session.store()?;
        let at = self.session.row(id)?;
        let (before, revision) = (self.session.records(), committed_revision(store).await?);
        self.seq += 3;
        let [command, ..] = commands(&self.session, sender, &at, self.seq)?;
        let outcome = store
            .propose(command)
            .await
            .or_else(|_| refuse("a report was not decided"))?;
        match outcome {
            Outcome::V1(Applied::Rejected(code)) => {
                if self.session.records() != before {
                    return refuse("a refused report changed the domain records");
                }
                Ok(Verdict::Refused(format!("{code:?}")))
            }
            Outcome::V1(Applied::Resource(_)) => {
                let after = self.session.row(id)?;
                if sender != self.node.next
                    || after.cluster.roles.control
                    || after.cluster.control_ca.is_some()
                    || after.cluster.state != NodeState::Active
                    || committed_revision(store).await? != revision
                    || self.session.others(id) != self.others
                {
                    return refuse("the report changed the node's authority");
                }
                self.report_applied = true;
                Ok(Verdict::Applied)
            }
            _ => refuse("the store answered the report with something else"),
        }
    }

    /// The end of the return: the current incarnation's own and its
    /// controllers' commands apply and grant nothing, and after a further
    /// restart the earlier incarnation's commands and the earlier epoch's
    /// vote and append are still refused.
    pub(in crate::recovery::tests::publish) async fn finish(&mut self) -> Result<(), String> {
        text(self.finished().await)
    }

    async fn finished(&mut self) -> Result<(), Refusal> {
        if !self.done() {
            return refuse("the return finished before the report was decided");
        }
        let id = self.node.previous.node_id;
        let revision = committed_revision(self.session.store()?).await?;
        for index in 0..3 {
            let at = self.session.row(id)?;
            self.seq += 3;
            let Some(command) = commands(&self.session, self.node.next, &at, self.seq)?
                .into_iter()
                .nth(index)
            else {
                return refuse("a command for the new incarnation could not be built");
            };
            let outcome = self
                .session
                .store()?
                .propose(command)
                .await
                .or_else(|_| refuse("a command for the new incarnation was not decided"))?;
            if !matches!(outcome, Outcome::V1(Applied::Resource(_))) {
                return refuse("a command for the new incarnation was refused");
            }
        }
        let after = self.session.row(id)?;
        if after.cluster.roles.control
            || after.cluster.control_ca.is_some()
            || after.cluster.state != NodeState::Active
            || committed_revision(self.session.store()?).await? != revision
        {
            return refuse("the controls at the new incarnation changed its authority");
        }
        let committed = (after, fences(&self.session.path));
        self.session.close().await?;
        self.session.start().await?;
        if (self.session.row(id)?, fences(&self.session.path)) != committed {
            return refuse("the new incarnation did not survive a restart");
        }
        self.earlier_refused().await?;
        self.old_epoch_refused().await?;
        self.session.close().await
    }
}
