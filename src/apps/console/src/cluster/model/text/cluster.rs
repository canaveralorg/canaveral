//! What the Nodes screen says about the control set and join tokens, and what
//! the Placement screen says.

use canaveral_sdk::{
    types::{
        ControlLogPosition, ControlSetConfirmation, ControlSetReport,
        ControlSetReportAwaitingConfirmationItem, ControlSetReportPendingKind,
        ControlSetReportProgressItem, ControlSetReportProgressItemPromotionBlocker, Id, JoinToken,
        JoinTokenState, PlacementDecision, PlacementExplanation,
    },
    ErrorCode,
};

use super::{
    super::{errors, format},
    nodes,
};

// The control set.
pub const CONTROL_SECTION: &str = "Control set";
pub const CONTROL_INTRO: &str = "The control nodes that vote, as the installation last committed them, and the members that have not confirmed it yet.";
pub const LOADING_CONTROL: &str = "Loading the control set…";
pub const PENDING_SECTION: &str = "Waiting change";
pub const NO_PENDING: &str = "No membership change is waiting.";
pub const AWAITING: &str = "Members awaiting confirmation";
pub const NONE_AWAITING: &str = "Every member has confirmed the committed control set.";
pub const PROGRESS: &str = "Replication progress";

/// A position in the control log, such as "Entry 412, term 3".
pub fn position(position: &ControlLogPosition) -> String {
    format!("Entry {}, term {}", position.index, position.term)
}

fn confirmation(confirmation: &ControlSetConfirmation) -> String {
    format!("Entry {}, term {}", confirmation.index, confirmation.term)
}

fn ids(ids: &[Id]) -> String {
    if ids.is_empty() {
        return nodes::NONE.into();
    }
    ids.iter().map(Id::to_string).collect::<Vec<_>>().join(", ")
}

/// The voters of a confirmation: one set, or both sets of a joint
/// configuration.
fn voters(sets: &[Vec<Id>]) -> String {
    match sets {
        [one] => ids(one),
        sets => sets
            .iter()
            .enumerate()
            .map(|(index, set)| format!("set {}: {}", index + 1, ids(set)))
            .collect::<Vec<_>>()
            .join("; "),
    }
}

/// The committed control set, with plain labels.
pub fn committed(report: &ControlSetReport) -> Vec<(&'static str, String)> {
    let current = &report.current;
    vec![
        ("Voters", voters(&current.voter_sets)),
        ("Leader", current.leader.to_string()),
        ("Committed at", confirmation(current)),
        ("Epoch", current.epoch.to_string()),
    ]
}

fn kind(kind: &ControlSetReportPendingKind) -> &str {
    match kind {
        ControlSetReportPendingKind::AddLearner => "Add a learner",
        ControlSetReportPendingKind::RemoveLearner => "Remove a learner",
        ControlSetReportPendingKind::TransitionVoters => "Change the voters",
        ControlSetReportPendingKind::UpdateEndpoints => "Update endpoints",
        ControlSetReportPendingKind::RetireLeafPin => "Retire a key pin",
        other => other.as_str(),
    }
}

/// The waiting change, with plain labels, if there is one.
pub fn pending(report: &ControlSetReport) -> Option<Vec<(&'static str, String)>> {
    let pending = report.pending.as_ref()?;
    let mut fields = vec![
        ("Change", kind(&pending.kind).into()),
        ("Nodes", ids(&pending.nodes)),
        ("Prepared at", position(&pending.intent_position)),
        ("Prepared against", position(&pending.expected_revision)),
        (
            "Joint configuration",
            pending
                .joint_revision
                .as_ref()
                .map_or_else(|| "Not reached".into(), position),
        ),
        (
            "Checkpoint to archive",
            pending
                .checkpoint_required
                .as_ref()
                .map_or_else(|| nodes::NONE.into(), position),
        ),
        ("Operation ID", pending.operation_id.to_string()),
    ];
    if let Some(failure) = &pending.archive_failure {
        fields.push((
            "Archive failed",
            format!("{} at {}", failure.reason, position(&failure.position)),
        ));
    }
    Some(fields)
}

/// A member awaiting confirmation: its node, and what it last confirmed.
pub fn awaiting(item: &ControlSetReportAwaitingConfirmationItem) -> (String, String) {
    (
        item.node_id.to_string(),
        item.last_confirmed.as_ref().map_or_else(
            || "Has not confirmed a control set".into(),
            |last| format!("Last confirmed {}", confirmation(last).to_lowercase()),
        ),
    )
}

fn blocker(blocker: &ControlSetReportProgressItemPromotionBlocker) -> &str {
    match blocker {
        ControlSetReportProgressItemPromotionBlocker::ConfigurationChanging => {
            "the configuration is changing"
        }
        ControlSetReportProgressItemPromotionBlocker::UnknownProgress => "its progress is unknown",
        ControlSetReportProgressItemPromotionBlocker::EnrolmentNotApplied => {
            "it has not applied its enrolment"
        }
        ControlSetReportProgressItemPromotionBlocker::BehindLeader => "it is behind the leader",
        other => other.as_str(),
    }
}

/// How far a member has replicated the control log.
pub fn progress(item: &ControlSetReportProgressItem) -> (String, String) {
    let mut parts = vec![
        match &item.applied {
            Some(applied) => format!("Applied {}", position(applied).to_lowercase()),
            None => "Applied nothing known".into(),
        },
        match &item.matched {
            Some(matched) => format!("matched {}", position(matched).to_lowercase()),
            None => "matched nothing known".into(),
        },
        match item.last_contact_age_millis {
            Some(age) => format!("last heard {} ago", format::duration(age / 1000)),
            None => "not heard from".into(),
        },
    ];
    if let Some(reason) = &item.promotion_blocker {
        parts.push(format!("cannot be promoted: {}", blocker(reason)));
    }
    (item.node_id.to_string(), parts.join(", "))
}

pub const PREPARE: &str = "Prepare a change";
pub const PREPARE_TITLE: &str = "Prepare a control membership change";
pub const PREPARE_INTRO: &str = "This records the change as the one waiting, against the committed control set shown. Nothing changes until it is applied.";
pub const CHANGE_JSON: &str = "Change, as JSON";
pub const PREPARE_SUBMIT: &str = "Prepare";
pub const APPLY: &str = "Apply";
pub const APPLY_TITLE: &str = "Apply the waiting change";
pub const APPLY_INTRO: &str = "This changes the control membership as prepared. A change of voters passes through a joint configuration of the old and new voters; applying again finishes it.";
pub const ARCHIVE: &str = "Archive checkpoint";
pub const ARCHIVE_TITLE: &str = "Archive the control checkpoint";
pub const ARCHIVE_INTRO: &str = "This archives the signed checkpoint at the position shown, which the waiting change needs before it can be applied.";
pub const ARCHIVE_SUBMIT: &str = "Archive";
pub const WITHDRAW: &str = "Withdraw";
pub const WITHDRAW_TITLE: &str = "Withdraw the waiting change";
pub const WITHDRAW_INTRO: &str = "This drops the waiting change before it reaches a joint configuration. The control membership stays as it is.";

// Join tokens.
pub const JOIN_SECTION: &str = "Join tokens";
pub const LOADING_TOKENS: &str = "Loading join tokens…";
pub const TOKENS_EMPTY: &str = "No join token has been made yet.";
pub const TOKENS: &str = "Join tokens";
pub const NEW_TOKEN: &str = "New join token";
pub const NEW_TOKEN_TITLE: &str = "Make a join token";
pub const NEW_TOKEN_INTRO: &str = "A node joins once with the join string this makes. The Console shows the string once, and the installation keeps only a digest of the token.";
pub const TOKEN_NAME: &str = "Name (optional)";
pub const TOKEN_ROLES: &str = "Roles (optional): control and host roles, separated by commas";
pub const TOKEN_LIFETIME: &str = "Lifetime in seconds (optional)";
pub const CREATE_TOKEN: &str = "Make token";
pub const JOIN_STRING_TITLE: &str = "Join string";
pub const REVOKE: &str = "Revoke";
pub const REVOKE_TITLE: &str = "Revoke the join token";
pub const REVOKE_INTRO: &str = "No node can join with this token's join string any more.";
pub const UNNAMED: &str = "Unnamed token";

/// Where a join string sends a node.
pub fn join_addresses(endpoints: &[String]) -> String {
    if endpoints.is_empty() {
        "No control node advertises an enrolment address, so no node can join yet.".into()
    } else {
        format!("A join string sends a node to {}.", endpoints.join(", "))
    }
}

pub fn token_state(state: &JoinTokenState) -> &str {
    match state {
        JoinTokenState::Available => "Available",
        JoinTokenState::Used => "Used",
        JoinTokenState::Expired => "Expired",
        JoinTokenState::Revoked => "Revoked",
        other => other.as_str(),
    }
}

/// The name of a token, or that it has none.
pub fn token_name(token: &JoinToken) -> String {
    token.name.clone().unwrap_or_else(|| UNNAMED.into())
}

/// What a row of the tokens says below the token's name.
pub fn token_detail(token: &JoinToken) -> String {
    let roles = token
        .roles
        .as_ref()
        .map_or_else(|| "the default roles".into(), nodes::roles);
    let mut detail = format!(
        "{} · {} · expires {}",
        token_state(&token.state),
        roles,
        format::date(token.expires_at)
    );
    if let Some(node) = token.used_by {
        detail.push_str(&format!(" · used by node {node}"));
    }
    detail
}

/// What a screen reader reads for a row of the tokens.
pub fn token_row_name(token: &JoinToken) -> String {
    format!("{}, {}", token_name(token), token_detail(token))
}

/// The name of the button that revokes a token, for a screen reader.
pub fn revoke(token: &JoinToken) -> String {
    format!("Revoke join token {}", token_name(token))
}

// Placement.
pub const EXPLAIN_PLACEMENT: &str = "Explain placement";
pub const ARCHITECTURE: &str = "Architecture, such as x86_64 or aarch64";
pub const ROLE: &str = "Host role, such as vm or container";
pub const BUCKET: &str = "Bucket: permanent or ephemeral";
pub const CPU: &str = "CPU millicores, such as 2000";
pub const MEMORY: &str = "Memory, such as 8 GiB";
pub const DISK: &str = "Disk, such as 100 GiB";
pub const GPU_MEMORY: &str = "GPU memory, such as 0";
pub const ORGANISATION: &str = "Organisation ID (optional)";
pub const FAILOVER: &str = "Simulate a failover: yes or no";
pub const REQUIRED_NODE: &str = "Required node ID (optional)";
pub const EXPLAIN: &str = "Explain";
pub const LOADING_PLACEMENT: &str = "Asking the installation…";
pub const DECISIONS: &str = "Each node's decision";
pub const NO_NODES: &str = "The installation has no node to consider.";

/// What the Placement screen says first.
pub fn placement_intro() -> Vec<String> {
    vec![
        "Ask where the installation would place a request, and why each node would or would not take it.".into(),
        "This only explains. It reserves nothing, and a later request may be placed elsewhere.".into(),
    ]
}

/// One node's decision, or the decision for the request as a whole.
pub fn decision(decision: &PlacementDecision) -> String {
    match decision {
        PlacementDecision::Place(place) => {
            let mut text = format!("Would take it: {}", nodes::amounts(&place.resources));
            let borrowed = &place.borrowed;
            if borrowed.cpu_millicores
                + borrowed.memory_bytes
                + borrowed.disk_bytes
                + borrowed.gpu_memory_bytes
                > 0
            {
                text.push_str(&format!(
                    ", borrowing {} from the permanent budget",
                    nodes::amounts(borrowed)
                ));
            }
            text + "."
        }
        PlacementDecision::Blocked(blocked) => {
            let reason = errors::code(&ErrorCode::from(blocked.reason.as_str()));
            let mut text = format!("Would not take it. {}", reason.what);
            if let Some(preemption) = &blocked.preemption {
                text.push_str(&format!(
                    " Stopping short-lived machines would free {}.",
                    nodes::amounts(preemption)
                ));
            }
            text
        }
    }
}

/// The node the installation would choose, if any.
pub fn selected(explanation: &PlacementExplanation) -> String {
    match &explanation.decision {
        PlacementDecision::Place(place) => format!(
            "The installation would place it on node {}.",
            place.node.node_id
        ),
        PlacementDecision::Blocked(blocked) => format!(
            "No node would take it. {}",
            errors::code(&ErrorCode::from(blocked.reason.as_str())).what
        ),
    }
}
