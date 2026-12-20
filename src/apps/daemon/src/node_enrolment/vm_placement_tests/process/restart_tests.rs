//! An installed maintenance extension across a restart of Control (phase 1
//! item 10), on the [pre-acknowledgement](super::pre_ack) harness's three
//! processes.
//!
//! The first half is the [extension](super::extension) test's: one enrolled
//! host, a committed offer and activation, the supervisor's installed
//! confirmation. Then Control's lone voter and renewal listener stop, a test
//! fault with no shutdown clearance and no change to any gate, and stay down
//! past the ordinary completion bound. The relay survives. The supervisor,
//! with every tick withheld, finds the same generation `Running` and armed on
//! the extension, and says so. Control reopens the same database with the
//! original identity and keys, wins a new term, and serves a new renewal
//! listener. The supervisor sends a fresh request for the exact execution
//! and gets a genuine ordinary renewal, signed in the new term and verified
//! against the checkpoint's roster. The renewed deadline lies beyond the
//! maintenance one, the durable record and the confirmed arm carry it, and the
//! run is still `Running` past the maintenance deadline's completion bound.
//! The renewed deadline then runs out, the supervisor confirms the halt and
//! an empty scope, and Control takes the report. The execution keeps its one
//! admission, and no second claim crosses.
//!
//! Every stand-in of [`super::pre_ack`] applies: the clock bound is a test
//! value, the supervisor calls its binding's maintenance operations directly
//! without the session worker or its gate, and the relay copies bytes. The
//! solicitation ID is a fresh UUID. This shows no planned shutdown, no
//! qualified maintenance timing and no permission to operate with
//! maintenance open; a shipping build keeps the maintenance gate closed.

use super::pre_ack::{exercise, Scenario};
use super::Portable;

#[test]
fn separate_supervisor_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline() {
    exercise::<Portable>(
        module_path!(),
        "separate_supervisor_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline",
        false,
        Scenario::Restarted,
    );
}

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Linux KVM host and pinned stateless guest"]
fn real_kvm_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline() {
    exercise::<super::kvm::Kvm>(
        module_path!(),
        "real_kvm_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline",
        true,
        Scenario::Restarted,
    );
}
