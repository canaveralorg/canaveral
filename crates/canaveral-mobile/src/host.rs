//! What the drivers need from a host. Tests inject a fake; `native` holds the real one.
use crate::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// `lease-supervise` exit status that proves it spawned nothing. No other status does.
pub const SUPERVISOR_REFUSED: i32 = 75;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// The executable followed by its arguments. No shell interprets them.
    pub argv: Vec<String>,
    /// The complete environment.
    pub env: BTreeMap<String, String>,
    pub input: Vec<u8>,
    pub timeout: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    /// The exit status, or `None` when a signal ended the command.
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunFailure {
    /// The command was definitely not started.
    NotStarted,
    /// It started and then timed out, overflowed its output bound or was lost.
    OutcomeUnknown,
}

/// Runs one bounded host command: `adb`, `avdmanager`, `xcrun simctl` or `idb`.
pub trait CommandRunner: Send + Sync {
    fn run(&self, command: &Command) -> std::result::Result<CommandOutput, RunFailure>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
    Other,
}

/// One sample of the suspend-aware clock the supervisor enforces deadlines on.
#[derive(Clone, Debug, PartialEq)]
pub struct ClockSample {
    pub boot_session_id: String,
    pub continuous: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorState {
    /// A live supervisor holds the storage's kernel lock.
    Held,
    Free,
    /// No supervisor ever opened its lock here.
    Absent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SupervisorStatus {
    pub clock: ClockSample,
    pub state: SupervisorState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Supervised {
    pub pid: i32,
    pub supervisor_pid: i32,
}

/// A launch that was not confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchFailure {
    /// Set only for an ordinary exit that was observed, never for a signal.
    pub exit: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeState {
    Absent,
    Present,
    /// The supervisor's record lost members, so absence can no longer be shown.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimulatorTree {
    pub tree: TreeState,
    /// Whether the device's `launchd_sim` was ever seen. An absent tree that was never
    /// observed is no evidence that a booted simulator stopped.
    pub observed: bool,
    /// Recovery evidence is checkpointed and still needs its finishing step.
    pub recovering: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeProbe {
    /// Read only.
    Observe,
    /// After a lost supervisor: checkpoint what is still running.
    Recover,
    /// After the settling proof: clear the recovery marker.
    Finish,
}

/// A loopback listener that counts the connections it receives.
pub trait Canary {
    fn port(&self) -> u16;
    fn connections(&self) -> usize;
}

/// Process, clock and port observations, and the one supervised launch. Every method
/// except `supervise` is read only, apart from the simulator recovery checkpoints.
pub trait Host: Send + Sync {
    fn platform(&self) -> Platform;
    /// Starts `lease-supervise` detached and returns once its launch record exists.
    fn supervise(
        &self,
        storage: &Path,
        request: &Value,
    ) -> std::result::Result<Supervised, LaunchFailure>;
    fn clock(&self) -> Result<ClockSample>;
    fn supervisor(&self, storage: &Path) -> Result<SupervisorStatus>;
    fn simulator_tree(
        &self,
        storage: &Path,
        device_set: &Path,
        udid: &str,
        probe: TreeProbe,
    ) -> Result<SimulatorTree>;
    /// Every visible process command line, at full width.
    fn command_lines(&self) -> Result<Vec<String>>;
    /// True only when the PID is positively absent.
    fn process_absent(&self, pid: i32) -> bool;
    /// True only when the process group is positively absent.
    fn group_absent(&self, pgid: i32) -> bool;
    /// Whether `console` and `console + 1` are both free on the loopback interface.
    fn port_pair_available(&self, console: u16) -> bool;
    fn canary(&self) -> Result<Box<dyn Canary>>;
}
