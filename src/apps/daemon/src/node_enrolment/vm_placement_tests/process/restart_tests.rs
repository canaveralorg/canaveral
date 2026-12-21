//! An installed maintenance extension across a restart of Control (phase 1
//! item 10), on the [pre-acknowledgement](super::pre_ack) harness's three
//! processes.
//!
//! Every frame between the supervisor and Control crosses a mutually
//! authenticated TLS channel with the test-enrolled host and the exact voter
//! (see [`super::pre_ack`] for how). The first half is the
//! [extension](super::extension) test's: one enrolled host, a committed offer
//! and activation, the supervisor's installed confirmation. The offer's
//! acknowledgement and the confirmation, in reply to a solicitation the
//! store's own planned shutdown gate issued, are bound to the channel's
//! certificate identity, and a second enrolled host that relays them is
//! refused. With the confirmation counted, Control reads fresh applied state
//! and requires exact coverage of the one live execution. The gate refuses to
//! decide without timing, refuses an excessive outage, and under an explicit
//! TEST-ONLY conservative bound clears a bounded one. Only then do Control's
//! lone voter and renewal listener stop, and stay down past the ordinary
//! completion bound. The relay survives. The supervisor, with every tick
//! withheld, finds the same generation `Running` and armed on the extension,
//! and says so. Control reopens the same database with the original identity
//! and keys, wins a new term, and serves a new renewal listener. The real boot
//! clock time from the clearance to the stopped voter, and from there to the
//! serving listener, must fit the stop tail and outage the gate was given. The
//! clearance does not carry into the new term. The supervisor sends a fresh
//! request for the exact execution and gets a genuine ordinary renewal, signed
//! in the new term and verified against the checkpoint's roster. The renewed
//! deadline lies beyond the maintenance one, the durable record and the
//! confirmed arm carry it, and the run is still `Running` past the
//! maintenance deadline's completion bound. The renewed deadline then runs out,
//! the supervisor confirms the halt and an empty scope, and Control takes the
//! report. The execution keeps its one admission, and no second claim crosses.
//!
//! Every stand-in of [`super::pre_ack`] applies: the clock bound and the
//! gate's timing are test values, the supervisor calls its binding's
//! maintenance operations directly without the session worker or its gate,
//! and the relay copies frames onto the authenticated channel without
//! rebuilding the offer as the host daemon's client would. The channel's
//! acceptor is a test one that outlives the voter's restart, so only the
//! renewal after it dials the restarted voter's own listener. The portable run
//! reports real time on one Mac for the overhead and outage, not the lease
//! wait, which it simulates. This shows no qualified shutdown timing and
//! no permission to operate with maintenance open; a shipping build keeps the
//! maintenance gate closed.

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

/// Inputs and pins: see the Apple entry in `process_tests.rs`.
#[cfg(all(target_os = "macos", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Apple silicon Mac, a pre-signed helper and pinned guest media"]
fn real_apple_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline() {
    exercise::<super::apple::Apple>(
        module_path!(),
        "real_apple_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline",
        true,
        Scenario::Restarted,
    );
}
