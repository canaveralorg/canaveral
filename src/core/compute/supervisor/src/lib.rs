//! Deterministic host-side self-stop for protected VMs.

mod clock;
mod driver;
mod inventory;
pub mod promise;
mod record;
pub mod renewal;
mod state;
mod timing;

pub use clock::BootClock;
pub use driver::{
    Dispatch, DriverBinding, DriverWaitClock, RenewalAccess, RenewalClient, StorageStopAttempt,
};
pub use inventory::{Arm, Dispatched, Inventory};
pub use record::{
    Containment, FileStore, FirstPlacement, InstalledMaintenance, MaintenanceConfirmation,
    MaintenanceInstallation, MaintenanceRefusal, MaintenanceRequest, PreparedMaintenance, Record,
    RecordError, SolicitationId, Store, VerifiedMaintenanceActivation, VerifiedMaintenanceOffer,
    EXPIRY_BATCH,
};
pub use state::{
    Admission, AppliedPlacement, ClockOrigin, Command, Completion, Condition, Config, Decision,
    EmergencyStopResult, Event, Grant, Machine, Outcome, Placement, PlacementAuthority,
    ProtectedLeaseExpired, Report, Request, Target, UnsupportedAuthority,
};
pub use timing::{Deadline, Instant, InvalidTiming, MaintenanceClockBound, Timing, TimingLimits};
