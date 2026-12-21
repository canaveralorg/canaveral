//! The `h1` supervisor entries of the phase 1 proof 10 lab rehearsal (see
//! [`crate::node_enrolment::lab_proof10`]). Both are `#[ignore]`, compile
//! only into the Linux `native-host-fixture` test binary, and refuse to run
//! unless the explicit lab value, the exact guest name and the root-owned lab
//! guest marker agree.
//!
//! The operator runs the first in the `h1` sandbox unit in place of the
//! service binary. It is the installed root service, unchanged: it fences the
//! installed scopes and starts the worker as the supervisor user. The only
//! differences are the worker's command line, which names the second entry in
//! this same test binary, and the time and ready-byte handling for a test
//! harness that prints before the worker does.
//!
//! The second entry is the installed worker, unchanged, except that it opens
//! the session worker's maintenance gate to the TEST-ONLY bound in
//! [`TEST_ONLY_MAINTENANCE_BOUND`]. The installed gate is closed, and nothing
//! outside this entry opens it. The worker recovers the same journal, owns
//! the same private socket and runs the same driver as the installed one.

use super::*;
use crate::node_enrolment::lab_proof10::{
    lab_guest, H1_HOST, H1_VALUE, TEST_ONLY_MAINTENANCE_BOUND,
};

const MODULE: &str = "node_enrolment::supervisor::linux::lab_proof10";
const WORKER: &str = "node_enrolment::supervisor::linux::lab_proof10::h1_supervisor_worker";

fn logger() {
    let _ = tracing::subscriber::set_global_default(crate::supervisor_logger(std::io::stderr));
}

/// The installed root service of the `h1` sandbox unit, which starts the
/// worker entry below as the supervisor user. It never returns normally.
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the disposable h1 lab guest, its sandbox unit and its marker"]
async fn h1_supervisor_service() {
    lab_guest(H1_HOST, H1_VALUE);
    assert!(
        rustix::process::geteuid().is_root(),
        "the service runs as root"
    );
    assert!(module_path!().ends_with(MODULE));
    logger();
    let launch = WorkerLaunch {
        arguments: &[
            "--ignored",
            "--exact",
            WORKER,
            "--nocapture",
            "--test-threads=1",
        ],
        ready_bound: Duration::from_secs(30),
        harness_output: true,
    };
    let error = service_with(&launch)
        .await
        .expect_err("the service returned without an error");
    panic!("VM supervisor lab service: {error}");
}

/// The installed worker as the supervisor user, with its maintenance gate
/// opened to the TEST-ONLY bound. Only the service entry above starts it. It
/// never returns normally.
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the disposable h1 lab guest and the lab service entry that starts it"]
async fn h1_supervisor_worker() {
    lab_guest(H1_HOST, H1_VALUE);
    let supervisor = user(SUPERVISOR).expect("no supervisor user");
    assert!(
        !supervisor.uid.is_root() && supervisor.uid == nix::unistd::geteuid(),
        "the worker runs as the supervisor user only"
    );
    assert!(
        std::env::var_os(SCOPE_BROKER_ENV).is_some(),
        "the worker is started by the lab service"
    );
    logger();
    let error = worker_with(|directory, journal| {
        sessions::live::Worker::spawn_lab(directory, journal, TEST_ONLY_MAINTENANCE_BOUND)
    })
    .await
    .expect_err("the worker returned without an error");
    panic!("VM supervisor lab worker: {error}");
}
