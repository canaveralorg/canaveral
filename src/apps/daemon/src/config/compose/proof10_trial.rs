//! Proof 10 on the disposable lab: `c1`, the one real sole voter, stops and
//! restarts while a real, already deployed protected VM on `h1` keeps running
//! on an installed maintenance extension (D118, D106). Run the normal
//! composition, as the [ingress trial](super::ingress_trial) does, and drive
//! the planned shutdown path of the store beside it. Only this ignored test
//! observes the operator's request file. The installed daemon reads none.
//!
//! After the VM is ready the operator writes the request file. This entry
//! then listens on one private mutual-TLS port for the enrolled `h1`
//! companion, commits the offer,
//! counts the acknowledgement and the installed confirmation, refuses no
//! timing and an excessive outage, clears the bounded outage under the
//! TEST-ONLY timing and writes the clearance marker. It then keeps serving
//! until the operator's SIGTERM stops the voter, writes the stop marker with
//! the stop overhead on the boot clock, and fails if that overhead exceeded
//! the stop tail the gate was given. The operator relaunches the real
//! deployed service on the same state afterwards.
//!
//! With `CVL_TEST_PHASE1_PROOF10_CASE=pre-ack-negative-control` set on both
//! guests, this same entry runs the opt-in pre-acknowledgement negative
//! control instead (see `node_enrolment::lab_proof10`): it writes the
//! `proof10-preack.json` marker and parks, serving, until the operator sends
//! SIGKILL. A graceful exit fails this case. It writes no clearance or stop
//! marker and decides nothing. A pre-existing marker fails either case.

use super::{compose, run, Composition, Launch, ResolvedServe, Settings, Signals};
use crate::{
    local_cli::Output,
    node_enrolment::{
        daemon_user_guard, lab_guest, planned_trial_controller, C1_HOST, C1_VALUE, CLEARED_FILE,
        RELAY_PORT, STOPPED_FILE, STOP_TAIL, TRIGGER_WAIT,
    },
    private_file,
};
use canaveral_supervisor::BootClock;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Use the same settings, identity and installation paths as the system
/// service. The relay binds only on the sole voter's lab enrolment address.
fn lab_settings() -> (ResolvedServe, SocketAddr) {
    lab_guest(C1_HOST, C1_VALUE);
    daemon_user_guard();
    let paths = super::super::paths(true).unwrap();
    let meta = fs::symlink_metadata(&paths.config).unwrap();
    assert!(meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0);
    let config = super::super::read_settings(None, &paths.config).unwrap();
    let address = config
        .enrolment_bind
        .expect("missing lab enrolment endpoint");
    assert!(
        matches!(address.ip(), std::net::IpAddr::V4(ip) if matches!(ip.octets(), [192, 168, 104, 1..=254]))
    );
    assert_eq!(address.port(), 7444);
    let resolved = ResolvedServe::resolve(Settings::default(), config, paths).unwrap();
    assert!(resolved.control && !resolved.host && resolved.ordinary_renewal.enabled());
    assert_eq!(resolved.state, Path::new("/var/lib/canaveral-core"));
    assert_eq!(resolved.runtime, Path::new("/run/canaveral-core"));
    let owner = rustix::process::geteuid().as_raw();
    for dir in [&resolved.state, &resolved.state.join("proof10")] {
        let meta = fs::symlink_metadata(dir).unwrap();
        assert!(meta.is_dir() && meta.uid() == owner && meta.mode() & 0o7777 == 0o700);
    }
    assert!(resolved.state.join("identity.json").is_file());
    for name in [CLEARED_FILE, STOPPED_FILE] {
        assert!(
            matches!(fs::symlink_metadata(resolved.state.join("proof10").join(name)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        );
    }
    (resolved, SocketAddr::new(address.ip(), RELAY_PORT))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable single-voter lab, the enrolled h1 with a running protected VM and its companion"]
async fn c1_sole_voter_clears_a_planned_outage_for_a_running_h1_vm() {
    let started = Instant::now();
    let (resolved, relay) = lab_settings();
    let state = resolved.state.clone();
    let trial = state.join("proof10");
    let base = trial.as_path();
    let composition = compose(resolved, Signals::listen().unwrap()).await.unwrap();
    let Composition::Control(control) = &composition else {
        panic!("expected lab control");
    };
    assert!(control.replication.is_some() && !control.host);
    let store = Arc::downgrade(&control.store);
    let launch = Launch {
        started,
        output: Output::Json,
        system: true,
    };
    let mut serve = Box::pin(run(composition, launch));
    // The controller holds the store only while it runs. Serving goes on
    // after the clearance, so the operator's SIGTERM stops the same voter.
    let cleared = tokio::select! {
        _ = &mut serve => panic!("control exited before the planned outage was cleared"),
        result = tokio::time::timeout(
            TRIGGER_WAIT + Duration::from_secs(900),
            planned_trial_controller(store, base, &state, relay),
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
