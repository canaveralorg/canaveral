//! Proof 10 on the disposable lab: `c1`, the one real sole voter, stops and
//! restarts while a real, already deployed protected VM on `h1` keeps running
//! on an installed maintenance extension (D118, D106). Run the normal
//! composition, as the [ingress trial](super::ingress_trial) does, and drive
//! the planned shutdown path of the store beside it. Only this ignored test
//! observes the operator's request file. The installed daemon reads none.
//!
//! After the VM is ready the operator writes the request file. This entry
//! then listens on one private mutual-TLS port for the enrolled `h1`
//! companion (see [`crate::node_enrolment::lab_proof10`]), commits the offer,
//! counts the acknowledgement and the installed confirmation, refuses no
//! timing and an excessive outage, clears the bounded outage under the
//! TEST-ONLY timing and writes the clearance marker. It then keeps serving
//! until the operator's SIGTERM stops the voter, writes the stop marker with
//! the stop overhead on the boot clock, and fails if that overhead exceeded
//! the stop tail the gate was given. The operator relaunches the real
//! deployed service on the same state afterwards.

use super::{compose, run, Composition, Launch, ResolvedServe, Settings, Signals};
use crate::{
    local_cli::Output,
    node_enrolment::lab_proof10::{self as lab, CLEARED_FILE, RELAY_PORT, STOPPED_FILE, STOP_TAIL},
    private_file,
};
use canaveral_supervisor::BootClock;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BASE: &str = "/var/lib/canaveral-names";

/// The lab settings of the deployed `c1`, and the private address of the
/// controller's relay port next to its enrolment address.
fn lab_settings(base: &Path) -> (Settings, SocketAddr) {
    lab::lab_guest(lab::C1_HOST, lab::C1_VALUE);
    assert!(rustix::process::geteuid().is_root());
    for path in [base.to_owned(), base.join("state"), base.join("runtime")] {
        let meta = fs::symlink_metadata(path).unwrap();
        assert!(meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o7777 == 0o700);
    }
    assert!(base.join("state/identity.json").is_file());
    for name in [CLEARED_FILE, STOPPED_FILE] {
        assert!(!base.join(name).try_exists().unwrap());
    }
    let ip: std::net::Ipv4Addr =
        private_file::read_owned_credential(&base.join("enrolment-address"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
    assert!(matches!(ip.octets(), [192, 168, 104, 1..=254]));
    let settings = Settings {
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
    };
    (settings, (ip, RELAY_PORT).into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable single-voter lab, the enrolled h1 with a running protected VM and its companion"]
async fn c1_sole_voter_clears_a_planned_outage_for_a_running_h1_vm() {
    let started = Instant::now();
    let base = Path::new(BASE);
    let (flags, relay) = lab_settings(base);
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
    let state = base.join("state");
    let mut serve = Box::pin(run(composition, launch));
    // The controller holds the store only while it runs. Serving goes on
    // after the clearance, so the operator's SIGTERM stops the same voter.
    let cleared = tokio::select! {
        _ = &mut serve => panic!("control exited before the planned outage was cleared"),
        result = tokio::time::timeout(
            lab::TRIGGER_WAIT + Duration::from_secs(900),
            lab::controller(store, base, &state, relay),
        ) => result.expect("the rehearsal timed out"),
    };
    serve.await.unwrap();

    // The voter is stopped. The stop overhead runs from the clearance.
    let clock = BootClock::open().expect("open the Linux boot clock");
    let (origin, stopped) = clock.sample().expect("sample the boot clock");
    assert_eq!(origin, cleared.origin, "the boot clock changed");
    let overhead = stopped.0 - cleared.elapsed_nanos;
    let utc = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let marker = serde_json::json!({
        "schema": "proof10-stopped/1",
        "test_only": true,
        "boot_origin": origin,
        "stopped_boot_ns": stopped.0,
        "utc_ms": utc,
        "stop_overhead_ns": overhead,
        "stop_tail_ns": STOP_TAIL,
        "within_stop_tail": overhead <= STOP_TAIL,
    });
    private_file::write_durable(
        &base.join(STOPPED_FILE),
        marker.to_string().as_bytes(),
        false,
    )
    .unwrap();
    assert!(
        overhead <= STOP_TAIL,
        "the stop took {overhead} ns, past the {STOP_TAIL} ns stop tail the gate was given"
    );
}
