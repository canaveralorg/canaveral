use super::{PeerIdentity, Request};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use tokio::fs;

pub(super) fn enabled() -> bool {
    std::env::var_os("CANAVERAL_LAB_RAFT_CUTS").as_deref() == Some(OsStr::new("1"))
        && Path::new("/etc/canaveral-lab-guest").is_file()
}

pub(super) async fn drop_append(peer: PeerIdentity, request: &Request) -> bool {
    if !enabled() {
        return false;
    }
    let Ok(uptime) = fs::read_to_string("/proc/uptime").await else {
        return false;
    };
    let Some(now) = uptime.split_whitespace().next().and_then(seconds) else {
        return false;
    };
    let root = Path::new("/run/canaveral-lab-raft-cuts");
    if let Some(cut) = active_cut(root, peer, request, now).await {
        tracing::info!(
            cut = %cut.to_string_lossy(),
            peer = %peer.node_id,
            "lab dropped outbound Raft AppendEntries"
        );
        return true;
    }
    false
}

fn seconds(value: &str) -> Option<f64> {
    value.parse::<f64>().ok().filter(|value| value.is_finite())
}

async fn active_cut(
    root: &Path,
    peer: PeerIdentity,
    request: &Request,
    now: f64,
) -> Option<OsString> {
    if !matches!(request, Request::Append(..)) {
        return None;
    }
    let path = root
        .join(peer.installation_id.to_string())
        .join(peer.node_id.to_string());
    let mut cuts = fs::read_dir(path).await.ok()?;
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
async fn append_cut_matches_only_the_target_request_before_expiry() {
    use openraft::raft::AppendEntriesRequest;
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
    let peer = root
        .join(a.installation_id.to_string())
        .join(b.node_id.to_string());
    fs::create_dir_all(&peer).await.unwrap();
    fs::write(peer.join(&cut), "40.50\n").await.unwrap();
    fs::write(peer.join(format!(".{cut}")), "1000\n")
        .await
        .unwrap();
    let heartbeat = Request::Append(
        AppendEntriesRequest {
            vote: crate::raft::Vote::new_committed(1, a.node_id),
            prev_log_id: None,
            entries: vec![],
            leader_commit: None,
        },
        false,
    );
    assert_eq!(
        active_cut(root, b, &heartbeat, 40.49).await,
        Some(cut.into())
    );
    assert_eq!(active_cut(root, a, &heartbeat, 40.49).await, None);
    assert_eq!(active_cut(root, b, &Request::Barrier, 40.49).await, None);
    assert_eq!(active_cut(root, b, &heartbeat, 40.50).await, None);
}
