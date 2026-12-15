use super::*;

#[path = "../support/session_probe.rs"]
mod probe;

#[tokio::test]
async fn session_probe_completes_a_files_stat_round_trip() {
    let root = workspace();
    let (uid, gid) = identity();
    let args = [
        root.path().as_os_str().to_owned(),
        uid.to_string().into(),
        gid.to_string().into(),
        Uuid::new_v4().to_string().into(),
    ];
    probe::probe(OsPath::new(UNVERIFIED_AGENT), &args)
        .await
        .unwrap();
    // A target that is not a UUID is refused before anything starts.
    let refused = probe::probe(OsPath::new(UNVERIFIED_AGENT), &args[..3]).await;
    assert!(refused.is_err());
}
