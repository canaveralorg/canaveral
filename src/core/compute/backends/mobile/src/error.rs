//! One error type whose class tells the caller what may have happened.
use std::fmt;

pub type Result<T> = std::result::Result<T, MobileError>;

/// What is known about the effects of a call that returned an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The call changed no device. It is safe to act on the reason and call again.
    Refused,
    /// The work definitely failed.
    Failed,
    /// A command may have taken effect. Observe before acting; never repeat it blindly.
    OutcomeUnknown,
}

/// Stable reason codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    InvalidSpec,
    /// The exact device, or lease execution of it, is not offered by this host.
    NotOffered,
    /// Another call holds this assignment's lock.
    Busy,
    /// The lease is fenced, expired, or no longer enforced by a supervisor.
    LeaseEnded,
    /// A record, device or directory belongs to something else, or contradicts itself.
    Ownership,
    /// The device is not proven stopped. Nothing was removed.
    StopUnconfirmed,
    /// Storage that was created is gone without a removal record.
    StorageMissing,
    /// A removal was started and has to be called again to finish.
    RemovalIncomplete,
    /// Storage changed identity during a removal.
    StorageChanged,
    /// A host record cannot be read or written.
    Storage,
    NoPort,
    /// Host memory pressure or estimated available memory prevents admission.
    NoMemory,
    ToolUnavailable,
    /// The supervisor refused and proved that it started nothing.
    LaunchRefused,
    /// The supervised launch was not confirmed.
    LaunchUnknown,
    /// A tool ran and reported failure, timed out or answered unintelligibly.
    CommandUnknown,
    /// The host could not be observed (clock, process table, supervisor lock).
    ObservationUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MobileError {
    pub code: Code,
    pub message: String,
}

impl MobileError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn class(&self) -> Class {
        match self.code {
            Code::StorageMissing | Code::StorageChanged | Code::LaunchRefused => Class::Failed,
            Code::LaunchUnknown | Code::CommandUnknown | Code::ObservationUnavailable => {
                Class::OutcomeUnknown
            }
            _ => Class::Refused,
        }
    }

    /// Whether the same call can succeed later without anyone changing anything.
    pub fn retryable(&self) -> bool {
        matches!(
            self.code,
            Code::Busy
                | Code::StopUnconfirmed
                | Code::RemovalIncomplete
                | Code::NoPort
                | Code::NoMemory
                | Code::ObservationUnavailable
        )
    }
}

impl fmt::Display for MobileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MobileError {}

pub(crate) fn refuse<T>(code: Code, message: impl Into<String>) -> Result<T> {
    Err(MobileError::new(code, message))
}
