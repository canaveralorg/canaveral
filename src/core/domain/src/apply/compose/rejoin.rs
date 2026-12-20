//! A survivor's return after recovery by approval (D32), composed across
//! Cluster, Storage and Compute.
//!
//! `Join` makes the returning node the next incarnation of its node ID,
//! revokes its earlier incarnation's mesh key, marks the volume copies that
//! incarnation held as stale copies, keeps their bytes charged and drops its
//! cleanup-run tracking. `Promote` confirms the node's cleanup against the
//! still-current revision and only then gives it its certificate, its
//! roles and mesh admission for its fresh key.
//!
//! Neither step is reachable from a command. Both refuse outside an epoch
//! a recovery started, and no such store exists while recovery by approval
//! is disabled. The store must apply each under its own savepoint, at a
//! committed log position, after authenticating the sender as described
//! on each type.

use super::*;
use std::collections::BTreeSet;

/// A returning node's request to rejoin. The transport must have proved
/// possession of `enrolment_public_key` over the authenticated join path
/// before this is applied; the request carries nothing the node could use
/// to act as its earlier incarnation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RejoinRequest {
    /// The incarnation the node last ran as, from its own durable state.
    pub node: NodeActor,
    /// The epoch the node last ran in. An epochless offer counts as the
    /// initial epoch (D122).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// The enrolment key the cluster recorded for the node.
    pub enrolment_public_key: String,
    /// A fresh mesh key for the new incarnation. It must differ from every
    /// recorded and revoked key.
    pub mesh_public_key: String,
}

/// The returning incarnation's report of what it still holds after its
/// cleanup. The store must authenticate the sender as exactly `node` with
/// these keys before applying it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RejoinCleanup {
    pub node: NodeActor,
    pub mesh_public_key: String,
    pub enrolment_public_key: String,
    /// The node's capacity ledger revision the report was made against.
    pub ledger_revision: Version,
    /// The latest mesh revocation the node has applied.
    pub revocations_through: u64,
    /// Executions still running.
    pub executions: BTreeSet<Uuid>,
    /// Leftovers of ephemeral environments not yet swept.
    pub ephemeral: BTreeSet<Uuid>,
    /// Volumes still attached.
    pub attached: BTreeSet<Uuid>,
    /// Volume copies kept unattached as stale copies.
    pub stale_copies: BTreeSet<Uuid>,
}

/// The certificate a CA of the current epoch issued for the returning
/// incarnation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RejoinCertificate {
    pub fingerprint: String,
    pub issuer: ControlCaIssuer,
}

/// `Join`: take a node of an older epoch back as its next incarnation, in
/// quarantine. `revocation` is the position of the committing log entry;
/// it keys the revocation of the earlier incarnation's mesh key when none
/// is recorded. Applying the same request again returns the same
/// incarnation and writes nothing. A refusal writes nothing.
pub fn rejoin_node(
    tx: &mut impl Transaction,
    request: &RejoinRequest,
    revocation: u64,
) -> StorageResult<Result<NodeActor, ErrorCode>> {
    let mut join = || -> Decision<NodeActor> {
        let at = maintenance::clock(tx)?.at;
        let host_networks = !committed_host_networks(tx, request.node.node_id)?.is_empty();
        let (mut plan, previous, copies) =
            match mutation::cluster_rejoin::rejoin(tx, request, revocation, host_networks, at)? {
                mutation::cluster_rejoin::Rejoined::Retry(node) => return Ok(node),
                mutation::cluster_rejoin::Rejoined::Fresh {
                    plan,
                    previous,
                    copies,
                } => (*plan, previous, copies),
            };
        let live = storage::live_node_copies(tx, previous, &copies)?;
        storage::mark_node_copies_stale(&mut plan, tx, previous, &live)?;
        permanent::prune_node_cleanup(&mut plan, tx, previous)?;
        super::replace_vm::write_plan(tx, plan)?;
        Ok(NodeActor {
            incarnation: previous.incarnation + 1,
            ..previous
        })
    };
    match join() {
        Ok(node) => Ok(Ok(node)),
        Err(Failure::Rejected(reason)) => Ok(Err(reason)),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// `Clean` and `Promote`: confirm the returning incarnation's cleanup
/// against the current revision and activate it with `certificate`, closing
/// the revocations of its earlier incarnations so its fresh mesh key is
/// admitted. Applying the same promotion again writes nothing.
pub fn promote_rejoined_node(
    tx: &mut impl Transaction,
    cleanup: &RejoinCleanup,
    certificate: &RejoinCertificate,
) -> StorageResult<Result<NodeActor, ErrorCode>> {
    let mut promote = || -> Decision<NodeActor> {
        let at = maintenance::clock(tx)?.at;
        if let Some(plan) = mutation::cluster_rejoin::promote(tx, cleanup, certificate, at)? {
            super::replace_vm::write_plan(tx, plan)?;
        }
        Ok(cleanup.node)
    };
    match promote() {
        Ok(node) => Ok(Ok(node)),
        Err(Failure::Rejected(reason)) => Ok(Err(reason)),
        Err(Failure::Store(error)) => Err(error),
    }
}
