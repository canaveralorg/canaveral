//! Lease logic for Android emulators and iOS simulators.
//!
//! This crate decides; `canaveral-mobile-native` enforces. The library provisions a
//! device, hands it to the native lease supervisor, publishes the lease's deadline,
//! proves readiness, and removes the device after a proven stop. The supervisor is a
//! separate small process that outlives this one and stops the device at its deadline.
//! They share only JSON files in the device's private storage and one request line.
//!
//! The drivers keep no authority in memory. Every decision is taken again from the
//! records in storage, the kernel-held supervisor lock and the tools' own answers, so a
//! restarted host continues exactly where the previous one stopped.
//!
//! All calls block. Nothing here reads the process environment: paths, the tools' base
//! environment and the host itself are injected by the caller.
//!
//! See `src/core/compute/backends/mobile/guide.md` for the rules, what was carried over from release
//! 0.9, and which of it has run on real devices.
#![cfg(unix)]

mod android;
mod assignment;
mod error;
mod host;
mod ios;
mod lease;
mod native;
mod removal;
mod store;

pub use android::{
    foreign_mapping, AndroidConfig, AndroidDriver, GUEST_HOST_ALIAS, LEASE_ISOLATION_ARGUMENTS,
};
pub use assignment::{
    AndroidDevice, Arch, Assignment, Desired, Device, Ended, IosDevice, IsolationClass, Offer,
    Phase, Report, Resources,
};
pub use error::{Class, Code, MobileError, Result};
pub use host::{
    Canary, ClockSample, Command, CommandOutput, CommandRunner, Host, LaunchFailure, Platform,
    RunFailure, SimulatorTree, Supervised, SupervisorState, SupervisorStatus, TreeProbe, TreeState,
    SUPERVISOR_REFUSED,
};
pub use ios::{IosConfig, IosDriver, IosImage, SimulatorTarget};
pub use lease::{Grant, GrantSource};
pub use native::{NativeHost, ProcessRunner};
