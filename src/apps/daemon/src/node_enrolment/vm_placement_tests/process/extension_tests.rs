//! An installed maintenance extension outlives the ordinary lease with
//! Control unreachable (phase 1 item 10), on the
//! [pre-acknowledgement](super::pre_ack) harness's three processes.
//!
//! Control enrols one host and commits, in its replicated store, an offer
//! naming only that host's maintenance request for a 120-second test
//! duration. The supervisor renews once, durably prepares the offer's
//! deadline and returns its acknowledgement. Control counts it, the store
//! commits the activation, and Control relays it with a fresh solicitation
//! ID. The supervisor installs it and returns the confirmation it reads
//! back from its durable record and confirmed arm. Control checks the
//! confirmation against the committed offer and activation, then kills the
//! relay with `SIGKILL`.
//!
//! Unavailable control means exactly this: the relay, the supervisor's only
//! channel to Control, is gone, so no renewal, offer, activation or
//! solicitation can reach the supervisor, and Control sends nothing more.
//! Control's store keeps running only to hold the reservation and to take
//! the stop report after the supervisor exits. With every supervisor tick
//! withheld, the same generation must still report `Running` through the
//! token-scoped handle after the renewed deadline's completion bound, and
//! the driver's own watchdog must halt it at the installed deadline, never
//! before it and by its completion bound. The supervisor then confirms the
//! expiry and an empty scope, and cleans up only its own private fixture
//! directory after the driver lists no instance.
//!
//! The extension is short so that a native run can wait it out: the
//! watchdog's stop at the new cutoff is the end of the run, not a normal
//! stop requested under the extension. Every stand-in of the harness applies
//! (see [`super::pre_ack`]): the clock bound is a test value, the supervisor
//! calls its binding's maintenance operations directly and rebuilds the
//! verified offer and activation from the relayed fields itself, without the
//! session worker, its socket, its gate or the host coordinator, and the
//! relay only copies bytes. The solicitation ID is a fresh UUID, not one the
//! store's planned shutdown gate issued, and nothing counts the confirmation
//! at that gate. This shows no planned shutdown, no qualified maintenance
//! timing and no permission to operate with maintenance open; a shipping
//! build keeps the maintenance gate closed.

use super::pre_ack::{exercise, Scenario};
use super::Portable;

#[test]
fn separate_supervisor_outlives_the_ordinary_deadline_on_an_installed_extension_without_control() {
    exercise::<Portable>(
        module_path!(),
        "separate_supervisor_outlives_the_ordinary_deadline_on_an_installed_extension_without_control",
        false,
        Scenario::Activated,
    );
}

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Linux KVM host and pinned stateless guest"]
fn real_kvm_outlives_the_ordinary_deadline_on_an_installed_extension_without_control() {
    exercise::<super::kvm::Kvm>(
        module_path!(),
        "real_kvm_outlives_the_ordinary_deadline_on_an_installed_extension_without_control",
        true,
        Scenario::Activated,
    );
}

/// Inputs and pins: see the Apple entry in `process_tests.rs`.
#[cfg(all(target_os = "macos", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an operator-approved Apple silicon Mac, a pre-signed helper and pinned guest media"]
fn real_apple_outlives_the_ordinary_deadline_on_an_installed_extension_without_control() {
    exercise::<super::apple::Apple>(
        module_path!(),
        "real_apple_outlives_the_ordinary_deadline_on_an_installed_extension_without_control",
        true,
        Scenario::Activated,
    );
}
