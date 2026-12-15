#![deny(unsafe_op_in_unsafe_fn)]

//! A capability adapter for an already isolated guest. The private transport is provided by its supervisor.

// The opt-out from the mount check exists for tests only.
#[cfg(all(feature = "unverified-workspace", not(debug_assertions)))]
compile_error!(
    "the unverified-workspace feature is for test builds only and needs debug assertions"
);

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod files;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod lifetime;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod processes;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use processes::{
    establish_child_reaping, sigchld_leaves_children_waitable, Resource, UnresolvedCleanup,
    MAX_UNRESOLVED,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use unix::Agent;
#[cfg(any(test, not(any(target_os = "linux", target_os = "macos"))))]
mod unsupported;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub use unsupported::Agent;

#[cfg(any(target_os = "linux", all(test, unix)))]
mod boot;
#[cfg(unix)]
mod broker;
pub mod executable;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod listener;
mod network;
mod server;
#[cfg(unix)]
pub mod stdio;
mod transport;
#[cfg(unix)]
pub use broker::{broker_from_fd, serve_broker};
#[cfg(target_os = "linux")]
pub use listener::{serve_listener, Listener};
pub use server::{
    serve, serve_with_tick, DeferredReply, ServedTarget, Shared, Transport, MAX_WRITE_BYTES, TICK,
};

/// Why an agent refused to start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartError {
    /// The process does not run as the configured unprivileged user and
    /// group.
    Identity,
    /// A nil target, a zero generation, or limits outside the defaults.
    Arguments,
    /// The workspace root could not be opened or examined.
    Workspace(canaveral_capability::Error),
    /// The workspace root is not the root of its own mount. File
    /// confinement rests on that precondition, so the agent serves nothing.
    WorkspaceNotMountRoot,
    /// The kernel gave no positive answer whether the workspace root is the
    /// root of its own mount (an old kernel, a filtered call, an
    /// unsupported attribute or an error). The agent infers nothing and
    /// serves nothing.
    WorkspaceMountUnverified,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Identity => {
                f.write_str("the agent must run as the configured unprivileged user and group")
            }
            Self::Arguments => f.write_str("invalid target, generation or limits"),
            Self::Workspace(error) => write!(f, "cannot open the workspace root: {error:?}"),
            Self::WorkspaceNotMountRoot => {
                f.write_str("the workspace root is not the root of its own mount")
            }
            Self::WorkspaceMountUnverified => {
                f.write_str("the workspace root could not be verified as the root of its own mount")
            }
        }
    }
}

impl std::error::Error for StartError {}

pub const OPERATIONS: &[canaveral_capability::Operation] = &{
    use canaveral_capability::Operation::*;
    [
        FilesList,
        FilesStat,
        FilesRead,
        FilesWrite,
        FilesUpload,
        FilesDownload,
        FilesDelete,
        FilesMkdir,
        CommandsRun,
        CommandsInspect,
        CommandsCancel,
        TerminalOpen,
        TerminalAttach,
        TerminalResize,
        TerminalWrite,
        TerminalReconnect,
        TerminalClose,
    ]
};

/// A platform the agent is built for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    pub const ALL: [Self; 3] = [Self::Linux, Self::MacOs, Self::Windows];

    /// The platform this build runs on. Other targets build the refusing
    /// fallback, as Windows does.
    pub const CURRENT: Self = if cfg!(target_os = "linux") {
        Self::Linux
    } else if cfg!(target_os = "macos") {
        Self::MacOs
    } else {
        Self::Windows
    };
}

/// The operations the agent advertises on a platform: what it really
/// supports there, as distinct from what the contract defines. Each
/// platform's advertisement is built from this list.
pub fn supported_operations(platform: Platform) -> &'static [canaveral_capability::Operation] {
    const UNIX: &[canaveral_capability::Operation] = &{
        use canaveral_capability::Operation::*;
        let mut operations = [NetworkTunnel; OPERATIONS.len() + 2];
        let mut index = 0;
        while index < OPERATIONS.len() {
            operations[index] = OPERATIONS[index];
            index += 1;
        }
        operations[index + 1] = NetworkForward;
        operations
    };
    match platform {
        Platform::Linux | Platform::MacOs => UNIX,
        Platform::Windows => &[],
    }
}

/// Guest executables should call this before serving private descriptors.
#[cfg(target_os = "linux")]
pub fn protect_process() -> std::io::Result<()> {
    // SAFETY: PR_SET_DUMPABLE consumes an integer and three unused arguments.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use canaveral_capability::{Operation, Target};
    use std::collections::BTreeSet;

    #[test]
    fn every_platform_advertises_a_subset_of_the_contract() {
        for platform in Platform::ALL {
            let operations = supported_operations(platform);
            let unique: BTreeSet<_> = operations.iter().map(|op| op.wire_name()).collect();
            assert_eq!(unique.len(), operations.len(), "{platform:?}");
            for operation in operations {
                assert!(
                    Operation::ALL.contains(operation),
                    "{platform:?} {operation:?}"
                );
            }
        }
        assert!(supported_operations(Platform::Windows).is_empty());
        assert_eq!(
            supported_operations(Platform::Linux),
            supported_operations(Platform::MacOs)
        );
    }

    #[test]
    fn the_fallback_advertises_the_windows_list() {
        let agent = unsupported::Agent::new(
            std::path::Path::new("unused"),
            0,
            0,
            uuid::Uuid::from_u128(1),
            1,
        )
        .unwrap();
        assert_eq!(
            agent.advertisement().operations,
            supported_operations(Platform::Windows)
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_agent_advertises_its_platform_list() {
        let (uid, gid) = (
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw(),
        );
        let agent = Agent::new(
            std::path::Path::new("/dev"),
            uid,
            gid,
            uuid::Uuid::from_u128(1),
            1,
        )
        .unwrap();
        assert_eq!(
            agent.advertisement().operations,
            supported_operations(Platform::CURRENT)
        );
    }
}
