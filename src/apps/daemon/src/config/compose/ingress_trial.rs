//! Proof 9 on the disposable three-guest lab. Run c1 with the normal
//! composition and make one leader-local administrative revocation using
//! its own store. Only this ignored test observes the request file.

use super::{compose, run, Composition, Launch, ResolvedServe, Settings, Signals};
use crate::{local_cli::Output, private_file};
use canaveral_domain::{Applied, NodeActor, NodeState};
use canaveral_store::{replication::ControlSnapshot, SqliteStore};
use canaveral_supervisor::BootClock;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

const BASE: &str = "/var/lib/canaveral-names";

fn lab_settings(base: &Path) -> Settings {
    assert!(matches!(
        std::env::var("CVL_TEST_INGRESS_REVOCATION").as_deref(),
        Ok("disposable-c1-only")
    ));
    assert!(rustix::process::geteuid().is_root());
    assert_eq!(
        fs::read_to_string("/proc/sys/kernel/hostname")
            .unwrap()
            .trim(),
        "lima-cvl-lab-c1"
    );
    let marker = fs::symlink_metadata("/etc/canaveral-lab-guest").unwrap();
    assert!(marker.is_file() && marker.uid() == 0 && marker.mode() & 0o7777 == 0o600);
    assert_eq!(marker.len(), 0);
    for path in [base.to_owned(), base.join("state"), base.join("runtime")] {
        let meta = fs::symlink_metadata(path).unwrap();
        assert!(meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o7777 == 0o700);
    }
    assert!(base.join("state/identity.json").is_file());
    for name in ["revoke.once", "committed.json", "acknowledged.json"] {
        assert!(!base.join(name).try_exists().unwrap());
    }
    let ip: std::net::Ipv4Addr =
        private_file::read_owned_credential(&base.join("enrolment-address"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
    assert!(matches!(ip.octets(), [192, 168, 104, 1..=254]));
    Settings {
        control: Some(true),
        host: Some(false),
        node_name: Some("cvl-lab-c1".into()),
        state_dir: Some(base.join("state")),
        runtime_dir: Some(base.join("runtime")),
        bind: Some("127.0.0.1:18080".parse().unwrap()),
        replication_bind: Some("127.0.0.1:18444".parse().unwrap()),
        enrolment_bind: Some((ip, 18443).into()),
        mesh_advertise: Some("198.18.124.1:51820".parse().unwrap()),
        ordinary_renewal: Some(true),
        registry_imports: Some(base.join("imports.json")),
        ..Settings::default()
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Trial {
    installation: Uuid,
    ingress: NodeActor,
    backend: NodeActor,
}

fn enrolled(snapshot: &ControlSnapshot, actor: NodeActor, expected_name: &str) -> String {
    let row = snapshot
        .nodes
        .iter()
        .find(|row| row.id == actor.node_id)
        .unwrap();
    assert!(row.name == expected_name && row.cluster.incarnation == actor.incarnation);
    assert!(row.cluster.state == NodeState::Active && !row.cluster.roles.control);
    assert!(snapshot
        .voters
        .iter()
        .all(|set| !set.contains(&actor.node_id)));
    let key = &row.cluster.identity.mesh_public_key;
    assert!(!key.is_empty() && snapshot.mesh_fences.allows(actor, key));
    key.clone()
}

fn record(clock: &BootClock, file: &str, index: u64) {
    let (_, at) = clock.sample_non_decreasing().unwrap();
    let utc = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let line = serde_json::json!({"through": index, "boot_ns": at.0, "utc_ms": utc});
    private_file::write_durable(
        &Path::new(BASE).join(file),
        line.to_string().as_bytes(),
        false,
    )
    .unwrap();
}

async fn revoke(store: Weak<SqliteStore>) {
    let clock = BootClock::open().unwrap();
    let request = Path::new(BASE).join("revoke.once");
    let pause = Duration::from_millis(50);
    while !request.try_exists().unwrap() {
        tokio::time::sleep(pause).await;
    }
    let trial: Trial =
        serde_json::from_str(&private_file::read_owned_credential(&request).unwrap())
            .expect("one lab revocation request");
    let store = store.upgrade().unwrap();
    let before = store.read_control_snapshot().await.unwrap().unwrap();
    assert!(before.installation_id == trial.installation && before.epoch == 1);
    assert!(store.is_sole_voter().await.unwrap() && before.nodes.len() == 3);
    assert!(before.mesh_fences.revocations.is_empty());
    let ingress_key = enrolled(&before, trial.ingress, "cvl-lab-h1");
    let backend_key = enrolled(&before, trial.backend, "cvl-lab-h2");
    assert!(ingress_key != backend_key);
    assert_eq!(
        store.revoke_mesh(trial.backend).await.unwrap(),
        Applied::Empty.into()
    );
    let after = store.read_control_snapshot().await.unwrap().unwrap();
    let fences = after.mesh_fences;
    assert_eq!(fences.revocations.len(), 1);
    let (revision, fence) = fences.revocations.first_key_value().unwrap();
    assert!(fence.target == trial.backend && fence.public_key == backend_key);
    assert!(fences.needs_ack(trial.ingress, revision.index));
    assert!(!fences.allows(trial.backend, &backend_key));
    record(&clock, "committed.json", revision.index);

    loop {
        let applied = store.applied_control_snapshot().await.unwrap().unwrap();
        let fences = applied.mesh_fences;
        assert!(fences.allows(trial.ingress, &ingress_key));
        assert!(!fences.allows(trial.backend, &backend_key));
        if fences.acknowledged(trial.ingress, revision.index) {
            record(&clock, "acknowledged.json", revision.index);
            return;
        }
        tokio::time::sleep(pause).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable single-voter ingress trial and both enrolled hosts"]
async fn serve_one_voter_and_commit_one_backend_revocation() {
    let started = Instant::now();
    let flags = lab_settings(Path::new(BASE));
    let resolved = ResolvedServe::resolve(
        flags,
        Settings::default(),
        super::super::paths(false).unwrap(),
    )
    .unwrap();
    let composition = compose(resolved, Signals::listen().unwrap()).await.unwrap();
    let Composition::Control(control) = &composition else {
        panic!("expected lab control");
    };
    assert!(control.replication.is_some() && !control.host);
    let store = Arc::downgrade(&control.store);
    let launch = Launch {
        started,
        output: Output::Json,
        system: false,
    };
    let mut serve = Box::pin(run(composition, launch));
    // Keep serving after the read-back so the first post-cut traffic is
    // observed against the same voter. The unit stops us at trial end.
    tokio::select! {
        _ = &mut serve => panic!("control exited before ingress read-back"),
        result = tokio::time::timeout(Duration::from_secs(1800), revoke(store)) => result.unwrap(),
    }
    serve.await.unwrap();
}
