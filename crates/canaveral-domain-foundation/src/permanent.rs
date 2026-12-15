use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentKind {
    Vm,
    Service,
    Route,
}

impl PermanentKind {
    pub const fn path(self) -> &'static str {
        match self {
            Self::Vm => "vms",
            Self::Service => "services",
            Self::Route => "routes",
        }
    }
}
