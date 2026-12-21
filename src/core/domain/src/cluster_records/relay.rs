//! Which forwarded commands a replication member may relay, decided by
//! Cluster.
//!
//! Every replica, learners included, holds the whole cluster state with its
//! credential verifiers, so a credential inside a command proves only that
//! the sender holds a replica, not that a client presented it. Authority to
//! change state for anyone other than the sender itself therefore belongs to
//! voters: a voter of every voter set forwards credential commands, signs in
//! an account whose password it verified, and relays the inventory report of
//! a node outside the replication membership that it authenticated over
//! mutual TLS. A learner forwards only what its own authenticated node and
//! incarnation do.
//!
//! Every mutation has an explicit rule here and anything else is refused, so
//! a new mutation is refused from peers until it gets one. The store checks
//! the rule against its committed membership; see [`relay_authority`].

use crate::{Actor, CommandV2, Mutation, NodeActor};
use uuid::Uuid;

/// What the forwarding member must be for a command to apply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayAuthority {
    /// The command carries a credential, which the domain checks. Every
    /// replica holds the verifiers, so only a voter may forward it.
    Credential,
    /// The command acts as the member's own node and incarnation.
    OwnNode,
    /// The command acts with control-node authority, which only a voter of
    /// every voter set holds.
    Voter,
    /// A voter relays the report of `node`, which must not be a member.
    Report { node: Uuid },
}

impl RelayAuthority {
    /// Whether only a voter of every voter set may relay the command.
    pub fn needs_voter(self) -> bool {
        match self {
            Self::OwnNode => false,
            Self::Credential | Self::Voter | Self::Report { .. } => true,
        }
    }
}

/// The rule for the member `sender` of installation `installation_id`
/// forwarding `command`, or `None` when no member may.
pub fn relay_authority(
    command: &CommandV2,
    sender: NodeActor,
    installation_id: Uuid,
) -> Option<RelayAuthority> {
    // A relative lifetime changes when the inner mutation expires, measured
    // from committed time at apply, not who may send it. One level only: the
    // domain refuses a nested wrapper.
    if let Mutation::RelativeTime { mutation, .. } = &command.mutation {
        if matches!(**mutation, Mutation::RelativeTime { .. }) {
            return None;
        }
        let inner = CommandV2 {
            mutation: (**mutation).clone(),
            ..command.clone()
        };
        return relay_authority(&inner, sender, installation_id);
    }
    match command.actor {
        Actor::Anonymous
        | Actor::Session(_)
        | Actor::ProjectKey(_)
        | Actor::Setup(_)
        | Actor::Join(_) => {
            credential_authorized(&command.mutation).then_some(RelayAuthority::Credential)
        }
        Actor::Node(actor) if actor == sender => node_bound(actor, command),
        // Another incarnation of the sender's node is not the sender.
        Actor::Node(actor) if actor.node_id == sender.node_id => None,
        Actor::Node(actor) => reports_itself(actor, command).then_some(RelayAuthority::Report {
            node: actor.node_id,
        }),
        Actor::Internal => internal_bound(sender, installation_id, &command.mutation),
    }
}

/// Whether a control voter may relay `command` for the authenticated host
/// `actor`: the host's own inventory report, its checkpoint confirmation or
/// host observation, or its mesh identity rotation from the enrolment
/// connection. The store binds the sender to a committed voter before it
/// consults this rule.
pub fn control_relay_allows(actor: NodeActor, command: &CommandV2) -> bool {
    if command.actor != Actor::Node(actor) {
        return false;
    }
    match &command.mutation {
        Mutation::ReportInventory {
            node_id,
            incarnation,
            ..
        } => *node_id == actor.node_id && *incarnation == actor.incarnation,
        Mutation::ObserveHost { node, .. } | Mutation::ConfirmControlSet { node, .. } => {
            *node == actor
        }
        Mutation::RotateNodeIdentity { node, identity } => {
            *node == actor && command.if_match.is_some() && identity.mesh_endpoint().is_some()
        }
        _ => false,
    }
}

/// A command acting as the sender's own node.
fn node_bound(actor: NodeActor, command: &CommandV2) -> Option<RelayAuthority> {
    match &command.mutation {
        Mutation::ReportInventory { .. } => {
            reports_itself(actor, command).then_some(RelayAuthority::OwnNode)
        }
        Mutation::ObserveHostnameNode { node, .. }
        | Mutation::IssueIngressProjection { node, .. }
        | Mutation::ConfirmIngressWithdrawal { node, .. }
        | Mutation::ObserveHost { node, .. }
        | Mutation::ConfirmControlSet { node, .. } => {
            (*node == actor).then_some(RelayAuthority::OwnNode)
        }
        Mutation::RotateNodeIdentity { node, .. } => {
            (*node == actor).then_some(RelayAuthority::OwnNode)
        }
        // Publishing a CA adds a trust anchor for every node.
        Mutation::PublishControlCa { node, .. } => {
            (*node == actor).then_some(RelayAuthority::Voter)
        }
        // The actor is the control node that terminated the target node's
        // TLS; the domain checks its control role, the target node and, for
        // activation, that the certificate issuer is the actor's CA.
        Mutation::ActivateNode { .. } | Mutation::ReplaceNodeEnrolmentKey { .. } => {
            Some(RelayAuthority::Voter)
        }
        // The actor is the control node acting as the scheduler. The target
        // may be any node; the domain checks the actor's active control role.
        Mutation::Assign { .. } | Mutation::Unassign { .. } | Mutation::SetPlacementHold { .. } => {
            Some(RelayAuthority::Voter)
        }
        // The actor is the control node acting as the ephemeral scheduler.
        // The lease may be on any node; the domain checks the actor's active
        // control role.
        Mutation::AdmitEphemeral { .. }
        | Mutation::ExpireEphemeral { .. }
        | Mutation::NoticeEphemeralPreemption { .. }
        | Mutation::CancelEphemeralPreemption { .. }
        | Mutation::FinishEphemeralPreemption { .. } => Some(RelayAuthority::Voter),
        Mutation::AssignPermanent { .. }
        | Mutation::SetPermanentProtection { .. }
        | Mutation::PermitPermanentReport { .. }
        | Mutation::FencePermanentExecution { .. }
        | Mutation::FinishServiceScaleDown { .. }
        | Mutation::ConfirmPermanentRemoval { .. } => Some(RelayAuthority::Voter),
        // The actor is the host of the lease; the domain binds the command
        // to the lease assigned to that node and incarnation.
        Mutation::ReadyEphemeral { .. }
        | Mutation::FailEphemeral { .. }
        | Mutation::DestroyEphemeral { .. }
        | Mutation::ReportPermanent { .. } => Some(RelayAuthority::OwnNode),
        Mutation::AllocateVolume { .. } => Some(RelayAuthority::Voter),
        Mutation::BeginVolumeOperation { .. }
        | Mutation::ReportVolume { .. }
        | Mutation::RefreshPermanentVolumes { .. } => Some(RelayAuthority::OwnNode),
        Mutation::GrantVolumeAttachments { work } => {
            (work.node() == actor).then_some(RelayAuthority::OwnNode)
        }
        Mutation::UpdatePermanentRun { work, .. }
        | Mutation::ReportServiceProbe { work, .. }
        | Mutation::RefreshServiceReadiness { work } => {
            (work.node() == actor).then_some(RelayAuthority::OwnNode)
        }
        _ => None,
    }
}

/// A report or confirmation that names its own actor, as the domain requires.
fn reports_itself(actor: NodeActor, command: &CommandV2) -> bool {
    match command.mutation {
        Mutation::RotateNodeIdentity { node, ref identity } => {
            node == actor && command.if_match.is_some() && identity.mesh_endpoint().is_some()
        }
        Mutation::ReportInventory {
            node_id,
            incarnation,
            ..
        } => {
            NodeActor {
                node_id,
                incarnation,
            } == actor
        }
        Mutation::IssueIngressProjection { node, .. }
        | Mutation::ConfirmIngressWithdrawal { node, .. }
        | Mutation::ObserveHost { node, .. }
        | Mutation::ConfirmControlSet { node, .. } => node == actor,
        _ => false,
    }
}

/// Internal authority is trusted by the domain without a credential, so a
/// sender may use it only where the effect stays on its own node, or to sign
/// in an account whose password a control voter verified itself.
fn internal_bound(
    sender: NodeActor,
    installation: Uuid,
    mutation: &Mutation,
) -> Option<RelayAuthority> {
    match mutation {
        Mutation::Initialise {
            control_only: false,
            lab_loss_timing: false,
            protected_host_failover: false,
            installation_id,
            node_id,
            ..
        } => (*installation_id == installation && *node_id == sender.node_id)
            .then_some(RelayAuthority::OwnNode),
        Mutation::SignIn { .. } => Some(RelayAuthority::Voter),
        _ => None,
    }
}

/// Mutations the domain authorizes from the actor's own credential. The
/// match lists every mutation so a new one needs a decision here.
fn credential_authorized(mutation: &Mutation) -> bool {
    match mutation {
        // Node or internal authority only.
        Mutation::Initialise { .. }
        | Mutation::RefreshHostnameProof { .. }
        | Mutation::AuthorizeHostnameServing { .. }
        | Mutation::CheckHostnameWrappingKey { .. }
        | Mutation::UpdateHostnameAcmeAccount { .. }
        | Mutation::BeginHostnameOrder { .. }
        | Mutation::UpdateHostnameOrder { .. }
        | Mutation::FinishHostnameOrder { .. }
        | Mutation::ObserveHostnameNode { .. }
        | Mutation::RefreshOperatorSetup { .. }
        | Mutation::IssueIngressProjection { .. } | Mutation::ConfirmIngressWithdrawal { .. } | Mutation::ObserveHost { .. }
        | Mutation::ConfirmControlSet { .. }
        | Mutation::AdmitProtectedExecution { .. }
        | Mutation::RenewProtectedExecution { .. }
        | Mutation::ObserveProtectedHostSilence { .. }
        | Mutation::SetLossTimingProfile { .. }
        | Mutation::DeclareProtectedHostLost { .. }
        | Mutation::RetireProtectedExecution { .. }
        | Mutation::ReportInventory { .. }
        | Mutation::ActivateNode { .. }
        | Mutation::PublishControlCa { .. }
        | Mutation::ReplaceNodeEnrolmentKey { .. }
        | Mutation::Assign { .. }
        | Mutation::SetPlacementHold { .. }
        | Mutation::Unassign { .. }
        | Mutation::SignIn { .. }
        // Clock ticks and remote placement require leader authority.
        | Mutation::AdvanceClock { .. }
        | Mutation::RemotePlacement { .. }
        | Mutation::AdmitEphemeral { .. }
        | Mutation::ReadyEphemeral { .. }
        | Mutation::ExpireEphemeral { .. }
        | Mutation::NoticeEphemeralPreemption { .. }
        | Mutation::CancelEphemeralPreemption { .. }
        | Mutation::FinishEphemeralPreemption { .. }
        | Mutation::FailEphemeral { .. }
        | Mutation::DestroyEphemeral { .. }
        | Mutation::AssignPermanent { .. }
        | Mutation::WithdrawUnadmittedVm { .. }
        | Mutation::SetPermanentProtection { .. }
        | Mutation::UpdatePermanentRun { .. }
        | Mutation::ReportServiceProbe { .. }
        | Mutation::RefreshServiceReadiness { .. }
        | Mutation::PermitPermanentReport { .. }
        | Mutation::FencePermanentExecution { .. }
        | Mutation::FinishServiceScaleDown { .. }
        | Mutation::ConfirmPermanentRemoval { .. }
        | Mutation::ReportPermanent { .. }
        | Mutation::AllocateVolume { .. }
        | Mutation::BeginVolumeOperation { .. }
        | Mutation::ReportVolume { .. }
        | Mutation::RefreshPermanentVolumes { .. }
        | Mutation::GrantVolumeAttachments { .. } => false,
        // `relay_authority` unwraps a relative lifetime before this match.
        Mutation::RelativeTime { .. } => false,
        Mutation::EnrolNode { .. }
        | Mutation::ConfigureNode { .. }
        | Mutation::SetNodeDefaults { .. }
        | Mutation::CreateJoinToken { .. }
        | Mutation::RevokeJoinToken { .. }
        | Mutation::RemoveNode { .. }
        | Mutation::RotateNodeIdentity { .. }
        | Mutation::SetNodeDraining { .. }
        | Mutation::EditInstallation { .. }
        | Mutation::RegisterRecoveryKey { .. }
        | Mutation::RotateRecoveryKey { .. }
        | Mutation::EditNode { .. }
        | Mutation::CreateOrganisation { .. }
        | Mutation::EditOrganisation { .. }
        | Mutation::CreateOrganisationMember { .. }
        | Mutation::EditOrganisationMember { .. }
        | Mutation::IssueSetup { .. }
        | Mutation::IssueFirstOwnerSetup { .. }
        | Mutation::CreateProject { .. }
        | Mutation::EditProject { .. }
        | Mutation::CreateProjectMember { .. }
        | Mutation::EditProjectMember { .. }
        | Mutation::CreateProjectKey { .. }
        | Mutation::Delete { .. }
        | Mutation::EditMe { .. }
        | Mutation::RedeemSetup { .. }
        | Mutation::AcceptSetup { .. }
        | Mutation::SignOut
        | Mutation::SetEphemeralCeiling { .. }
        | Mutation::SetEphemeralPolicy { .. }
        | Mutation::SubmitEphemeral { .. }
        | Mutation::CancelEphemeral { .. }
        | Mutation::RenewEphemeral { .. }
        | Mutation::ReleaseEphemeral { .. }
        | Mutation::IssueLeaseKey { .. }
        | Mutation::CreatePermanent { .. }
        | Mutation::CreateClusterVm { .. }
        | Mutation::EditPermanent { .. }
        | Mutation::DeletePermanent { .. }
        | Mutation::ManagePermanent { .. }
        | Mutation::CreateDatabase { .. }
        | Mutation::BindDatabase { .. }
        | Mutation::CreateVolume { .. }
        | Mutation::GrowVolume { .. }
        | Mutation::DeleteVolume { .. }
        | Mutation::ClearVolumeHold { .. }
        | Mutation::SetHostnameLimits { .. }
        | Mutation::SetSharedWebListeners { .. }
        | Mutation::ClaimHostname { .. }
        | Mutation::VerifyHostname { .. }
        | Mutation::WithdrawHostname { .. }
        | Mutation::SetIngressLimits { .. } | Mutation::SetIngressAddresses { .. } | Mutation::SetIngressDelegation { .. } | Mutation::SetIngressPermission { .. } | Mutation::PublishIngress { .. } | Mutation::WithdrawIngress { .. } | Mutation::DiscardVolumeCopy { .. } => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ControlSetConfirmation, HostPlatform, NodeInventory};

    const INSTALLATION: Uuid = Uuid::from_u128(1);

    fn node(id: u128, incarnation: u64) -> NodeActor {
        NodeActor {
            node_id: Uuid::from_u128(id),
            incarnation,
        }
    }

    fn command(actor: Actor, mutation: Mutation) -> CommandV2 {
        CommandV2 {
            actor,
            at: 1,
            mutation,
            operation: None,
            if_match: None,
        }
    }

    fn report(actor: NodeActor) -> Mutation {
        Mutation::ReportInventory {
            node_id: actor.node_id,
            incarnation: actor.incarnation,
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 1,
                memory_bytes: 4096,
                gpu_memory_bytes: None,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
                reported_at: 1,
            },
        }
    }

    fn confirm(actor: NodeActor) -> Mutation {
        Mutation::ConfirmControlSet {
            node: actor,
            confirmation: ControlSetConfirmation {
                epoch: 1,
                term: 1,
                index: 1,
                leader: actor.node_id,
                voter_sets: vec![[actor.node_id].into_iter().collect()],
            },
        }
    }

    #[test]
    fn cluster_relay_binds_node_commands_to_the_sender() {
        let sender = node(1, 1);
        let other = node(2, 1);
        let relay =
            |actor, mutation| relay_authority(&command(actor, mutation), sender, INSTALLATION);
        assert_eq!(
            relay(Actor::Node(sender), report(sender)),
            Some(RelayAuthority::OwnNode)
        );
        // Another incarnation of the sender's node is not the sender.
        let older = node(1, 2);
        assert_eq!(relay(Actor::Node(older), report(older)), None);
        // A voter relays another node's own report.
        assert_eq!(
            relay(Actor::Node(other), report(other)),
            Some(RelayAuthority::Report {
                node: other.node_id
            })
        );
        assert_eq!(relay(Actor::Node(other), report(sender)), None);
        assert_eq!(relay(Actor::Anonymous, report(sender)), None);
    }

    #[test]
    fn cluster_relay_unwraps_one_relative_lifetime() {
        let sender = node(1, 1);
        let wrap = |mutation| Mutation::RelativeTime {
            seconds: Some(1),
            mutation: Box::new(mutation),
        };
        let relay = |mutation| {
            relay_authority(
                &command(Actor::Node(sender), mutation),
                sender,
                INSTALLATION,
            )
        };
        assert_eq!(relay(wrap(confirm(sender))), Some(RelayAuthority::OwnNode));
        assert_eq!(relay(wrap(wrap(confirm(sender)))), None);
    }

    #[test]
    fn cluster_relay_needs_a_voter_for_everything_but_own_node() {
        assert!(!RelayAuthority::OwnNode.needs_voter());
        assert!(RelayAuthority::Credential.needs_voter());
        assert!(RelayAuthority::Voter.needs_voter());
        assert!(RelayAuthority::Report {
            node: Uuid::from_u128(2)
        }
        .needs_voter());
    }

    #[test]
    fn cluster_relay_control_gate_takes_only_the_hosts_own_reports() {
        let actor = node(3, 2);
        let allows = |body, mutation| control_relay_allows(actor, &command(body, mutation));
        assert!(allows(Actor::Node(actor), report(actor)));
        assert!(allows(Actor::Node(actor), confirm(actor)));
        assert!(!allows(Actor::Node(actor), report(node(3, 1))));
        assert!(!allows(Actor::Node(actor), confirm(node(4, 2))));
        assert!(!allows(Actor::Internal, report(actor)));
        assert!(!allows(
            Actor::Node(actor),
            Mutation::RemoveNode {
                node: actor,
                force: false
            }
        ));
    }
}
