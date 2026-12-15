use canaveral_domain_cluster::PermanentWork;
use canaveral_domain_foundation::Version;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A control node's suspend-counting boot clock. Only comparable within one boot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementTime {
    pub boot: Uuid,
    pub elapsed_nanos: u64,
}

impl PlacementTime {
    pub fn elapsed_since(self, before: Self) -> Option<u64> {
        (self.boot == before.boot && !self.boot.is_nil())
            .then(|| self.elapsed_nanos.checked_sub(before.elapsed_nanos))
            .flatten()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteRefusal {
    NoExecutor,
    ExecutorRefused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteResult {
    Accepted,
    Started,
    Probe {
        sample: crate::ServiceProbeReport,
    },
    Exited {
        container: u16,
        exit_status: u32,
    },
    Refused {
        reason: RemoteRefusal,
    },
    /// Stop, destroy and detach of this exact execution were each proven
    /// after it may have started, without a natural exit.
    Absent,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteProgress {
    pub work: PermanentWork,
    pub sequence: Version,
    pub result: RemoteResult,
}
