use super::{PeerIdentity, Request, Response};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use tokio::fs;

pub(super) enum FrameKind {
    Request(&'static str),
    Response(&'static str),
    Keepalive,
}

impl FrameKind {
    pub(super) fn request(request: &Request) -> Self {
        Self::Request(match request {
            Request::Vote { .. } => "Vote",
            Request::Append(..) => "Append",
            Request::Barrier => "Barrier",
            Request::Progress => "Progress",
            Request::ActiveLeafPin => "ActiveLeafPin",
            Request::Propose(_) => "Propose",
            Request::MeshReadBack { .. } => "MeshReadBack",
            Request::Voters => "Voters",
            Request::SealMembership { .. } => "SealMembership",
            Request::RenewalRound { .. } => "RenewalRound",
            Request::SnapshotBegin { .. } => "SnapshotBegin",
            Request::SnapshotChunk { .. } => "SnapshotChunk",
            Request::SnapshotFinish => "SnapshotFinish",
        })
    }

    pub(super) fn response(response: &Response) -> Self {
        Self::Response(match response {
            Response::Vote(_) => "Vote",
            Response::Append(..) => "Append",
            Response::Boundary(_) => "Boundary",
            Response::Progress(_) => "Progress",
            Response::ActiveLeafPin(_) => "ActiveLeafPin",
            Response::Outcome(_) => "Outcome",
            Response::Voters { .. } => "Voters",
            Response::MembershipSeal(_) => "MembershipSeal",
            Response::RenewalRound => "RenewalRound",
            Response::Snapshot(_) => "Snapshot",
            Response::Unit => "Unit",
            Response::Refused => "Refused",
            Response::Deferred => "Deferred",
            Response::MissingHistory => "MissingHistory",
            Response::Failed => "Failed",
        })
    }

    pub(super) fn suppressed(&self) -> bool {
        matches!(self, Self::Request(_))
    }

    pub(super) fn class(&self) -> &'static str {
        match self {
            Self::Request(_) => "request",
            Self::Response(_) => "response",
            Self::Keepalive => "keepalive",
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Request(name) | Self::Response(name) => name,
            Self::Keepalive => "Keepalive",
        }
    }
}

pub(super) fn enabled() -> bool {
    std::env::var_os("CANAVERAL_LAB_RAFT_CUTS").as_deref() == Some(OsStr::new("1"))
        && Path::new("/etc/canaveral-lab-guest").is_file()
}

pub(super) async fn active_peer_cut(peer: PeerIdentity) -> Option<OsString> {
    if !enabled() {
        return None;
    }
    let path = peer_directory(Path::new("/run/canaveral-lab-raft-cuts"), peer);
    let cuts = fs::read_dir(path).await.ok()?;
    let uptime = fs::read_to_string("/proc/uptime").await.ok()?;
    let now = seconds(uptime.split_whitespace().next()?)?;
    active_cut(cuts, now).await
}

fn seconds(value: &str) -> Option<f64> {
    value.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn peer_directory(root: &Path, peer: PeerIdentity) -> std::path::PathBuf {
    root.join(peer.installation_id.to_string())
        .join(peer.node_id.to_string())
}

async fn active_cut(mut cuts: fs::ReadDir, now: f64) -> Option<OsString> {
    while let Ok(Some(cut)) = cuts.next_entry().await {
        let name = cut.file_name();
        if !name.to_str().is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) {
            continue;
        }
        if let Ok(expiry) = fs::read_to_string(cut.path()).await {
            if seconds(expiry.trim()).is_some_and(|until| until > now) {
                return Some(name);
            }
        }
    }
    None
}

#[cfg(test)]
#[tokio::test]
async fn request_cut_covers_every_request_and_preserves_reply_and_keepalive_frames() {
    use super::OutboundFrame;
    use canaveral_domain::{Actor, Applied, Command, CommandV2, Mutation, NodeActor};
    use openraft::raft::{AppendEntriesRequest, VoteRequest};
    use uuid::Uuid;

    let a = PeerIdentity {
        installation_id: Uuid::from_u128(1),
        node_id: Uuid::from_u128(2),
        epoch: 1,
        incarnation: 1,
    };
    let b = PeerIdentity {
        node_id: Uuid::from_u128(3),
        ..a
    };
    let cut = "a".repeat(32);
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let peer = peer_directory(root, b);
    fs::create_dir_all(&peer).await.unwrap();
    fs::write(peer.join(&cut), "40.50\n").await.unwrap();
    fs::write(peer.join(format!(".{cut}")), "1000\n")
        .await
        .unwrap();
    let active = active_cut(fs::read_dir(&peer).await.unwrap(), 40.49).await;
    assert_eq!(active, Some(cut.into()));
    assert!(active_cut(fs::read_dir(&peer).await.unwrap(), 40.50)
        .await
        .is_none());
    let reverse = peer_directory(root, a);
    fs::create_dir_all(&reverse).await.unwrap();
    assert!(active_cut(fs::read_dir(reverse).await.unwrap(), 40.49)
        .await
        .is_none());

    let vote = crate::raft::Vote::new_committed(1, a.node_id);
    let requests = [
        (
            "Vote",
            Request::Vote {
                request: VoteRequest {
                    vote: crate::raft::Vote::new(1, a.node_id),
                    last_log_id: None,
                    leadership_transfer_from: None,
                },
                pre_vote: false,
            },
        ),
        (
            "Append",
            Request::Append(
                AppendEntriesRequest {
                    vote,
                    prev_log_id: None,
                    entries: vec![],
                    leader_commit: None,
                },
                false,
            ),
        ),
        ("Barrier", Request::Barrier),
        ("Progress", Request::Progress),
        ("ActiveLeafPin", Request::ActiveLeafPin),
        (
            "Propose",
            Request::Propose(Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 0,
                operation: None,
                if_match: None,
                mutation: Mutation::AdvanceClock {
                    expected_at: 0,
                    elapsed_seconds: 1,
                },
            })),
        ),
        (
            "MeshReadBack",
            Request::MeshReadBack {
                survivor: NodeActor {
                    node_id: a.node_id,
                    incarnation: a.incarnation,
                },
                through: 1,
            },
        ),
        ("Voters", Request::Voters),
        (
            "SnapshotBegin",
            Request::SnapshotBegin {
                vote,
                meta: crate::snapshot::Meta {
                    last_log_id: None,
                    last_membership: Default::default(),
                },
                size: 1,
                admit_learner: false,
            },
        ),
        (
            "SnapshotChunk",
            Request::SnapshotChunk {
                offset: 0,
                bytes: vec![1],
            },
        ),
        ("SnapshotFinish", Request::SnapshotFinish),
    ];
    for (name, request) in requests {
        let frame = OutboundFrame::request(1, a, b, request).unwrap();
        assert_eq!(frame.kind.name(), name);
        assert!(frame.kind.suppressed(), "{name}");
    }
    let reply = OutboundFrame::response(1, a, b, Response::Progress(None)).unwrap();
    let read_back_reply =
        OutboundFrame::response(2, a, b, Response::Outcome(Applied::Empty.into())).unwrap();
    let keepalive = OutboundFrame::keepalive(a, b);
    assert_eq!(reply.kind.class(), "response");
    assert_eq!(reply.kind.name(), "Progress");
    assert_eq!(keepalive.kind.class(), "keepalive");
    assert!(!reply.kind.suppressed());
    assert_eq!(read_back_reply.kind.name(), "Outcome");
    assert!(!read_back_reply.kind.suppressed());
    assert!(!keepalive.kind.suppressed());
}
