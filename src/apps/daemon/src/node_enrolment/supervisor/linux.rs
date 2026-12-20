use super::{fence, sessions};
use crate::local_cli::Failure;
use canaverald::compute::protected::service::{
    vm_scope, SCOPE_BROKER_ENV, VM_SLICE, VM_SLICE_CGROUP,
};
use nix::{
    sys::socket::{getsockopt, sockopt::PeerPidfd},
    unistd::{chown, Gid, Group, User},
};
use std::io;
use std::os::fd::OwnedFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{self as unix, SocketAddr, UnixDatagram};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    process::Command,
    time::timeout,
};
use uuid::Uuid;
use zbus::zvariant::{Array, Fd, OwnedObjectPath, Value};

const DAEMON: &str = "canaveral-core";
const SUPERVISOR: &str = "canaveral-supervisor";
const SOCKET: &str = "/run/canaveral-supervisor/renewal.sock";
const REQUEST_BOUND: Duration = Duration::from_secs(3);
const FENCE_BOUND: Duration = Duration::from_secs(3);
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

pub(crate) async fn service_command(command: &str) -> Result<(), Failure> {
    let result = match command {
        "--vm-supervisor-service" => service().await,
        "--vm-supervisor-worker" => worker().await,
        "--vm-supervisor-fence" => fence_installed_scopes().await,
        _ => unreachable!("private service command checked at entry"),
    };
    result.map_err(|error| Failure::Startup(format!("VM supervisor: {error}")))
}

fn user(name: &str) -> io::Result<User> {
    User::from_name(name)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "service account unavailable"))
}

pub(super) fn socket_identity() -> io::Result<(&'static str, u32)> {
    let owner = user(SUPERVISOR)?;
    if owner.uid.is_root() || owner.uid.as_raw() == rustix::process::geteuid().as_raw() {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok((SOCKET, owner.uid.as_raw()))
}

async fn service() -> io::Result<()> {
    service_with(&WorkerLaunch::INSTALLED).await
}

/// How the root service starts its worker. The installed service passes
/// [`WorkerLaunch::INSTALLED`] and nothing else; only the ignored lab entry
/// of `lab_proof10` passes another.
struct WorkerLaunch {
    /// The arguments after the executable's own path.
    arguments: &'static [&'static str],
    /// How long the worker may take to say it is ready.
    ready_bound: Duration,
    /// Skip the test harness's own standard output before the ready byte.
    harness_output: bool,
}

impl WorkerLaunch {
    const INSTALLED: Self = Self {
        arguments: &["--vm-supervisor-worker"],
        ready_bound: REQUEST_BOUND,
        harness_output: false,
    };
}

/// The worker's one ready byte. Only a test harness prints before it.
async fn read_ready(
    stdout: &mut tokio::process::ChildStdout,
    ready: &mut [u8; 1],
    harness_output: bool,
) -> io::Result<()> {
    if !harness_output {
        stdout.read_exact(ready).await?;
        return Ok(());
    }
    for _ in 0..4096 {
        stdout.read_exact(ready).await?;
        if *ready == [1] {
            return Ok(());
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

async fn service_with(launch: &WorkerLaunch) -> io::Result<()> {
    fence_installed_scopes().await?;
    let supervisor = user(SUPERVISOR)?;
    let daemon = user(DAEMON)?;
    if supervisor.uid.is_root() || supervisor.uid == daemon.uid || daemon.gid.as_raw() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "supervisor requires a separate UID",
        ));
    }
    // An unpredictable abstract name keeps the privileged socket out of
    // the worker's writable runtime directory. The kernel removes it when
    // the service closes the listener.
    let broker_name = format!("canaveral-vm-scope-{}", Uuid::new_v4());
    let broker = unix::UnixListener::bind_addr(&SocketAddr::from_abstract_name(&broker_name)?)?;
    broker.set_nonblocking(true)?;
    let broker = UnixListener::from_std(broker)?;
    let bus = zbus::Connection::system().await.map_err(io::Error::other)?;

    // systemd sets up the runtime and state directories for User=. The root
    // service broker retains no workload handles or journal access.
    let mut command = Command::new("/usr/bin/setpriv");
    command.args([
        "--reuid",
        &supervisor.uid.to_string(),
        "--regid",
        &supervisor.gid.to_string(),
        "--no-new-privs",
    ]);
    let mut groups = daemon.gid.to_string();
    if let Some(kvm) = Group::from_name("kvm")?.filter(|kvm| kvm.gid != daemon.gid) {
        groups.push(',');
        groups.push_str(&kvm.gid.to_string());
    }
    command.args(["--groups", &groups]);
    let mut child = command
        .arg(std::env::current_exe()?)
        .args(launch.arguments)
        .env(SCOPE_BROKER_ENV, broker_name)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pid = child.id().ok_or(io::ErrorKind::BrokenPipe)?;
    let mut ready = [0];
    let mut stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    timeout(launch.ready_bound, async {
        let (proof, _) = broker.accept().await?;
        scope_request(proof, supervisor.uid.as_raw(), |id, pid| {
            start_scope(&bus, id, pid)
        })
        .await?;
        read_ready(&mut stdout, &mut ready, launch.harness_output).await
    })
    .await??;
    if ready != [1] {
        return Err(io::ErrorKind::InvalidData.into());
    }
    notify_ready(pid)?;

    loop {
        tokio::select! {
            result = child.wait() => {
                return Err(io::Error::other(format!("supervisor worker exited: {}", result?)));
            }
            accepted = broker.accept() => {
                let (stream, _) = accepted?;
                // This broker has no lease timers. A failed request never
                // lets the watchdog past its pre-exec cgroup check.
                if let Err(error) = deadline(scope_request(stream, supervisor.uid.as_raw(), |id, pid| start_scope(&bus, id, pid))).await {
                    tracing::warn!(%error, "VM scope request refused");
                }
            }
        }
    }
}

fn notify_ready(pid: u32) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let address = std::env::var_os("NOTIFY_SOCKET").ok_or(io::ErrorKind::NotFound)?;
    let socket = UnixDatagram::unbound()?;
    let address = match address.as_bytes().strip_prefix(b"@") {
        Some(abstract_name) => SocketAddr::from_abstract_name(abstract_name)?,
        None => SocketAddr::from_pathname(Path::new(&address))?,
    };
    socket.send_to_addr(format!("READY=1\nMAINPID={pid}").as_bytes(), &address)?;
    Ok(())
}

async fn scope_request<Fut: std::future::Future<Output = io::Result<()>>>(
    mut stream: UnixStream,
    supervisor_uid: u32,
    start: impl FnOnce(Uuid, OwnedFd) -> Fut,
) -> io::Result<()> {
    let peer = stream.peer_cred()?;
    if peer.uid() != supervisor_uid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Pin the actual peer before checking its membership. A watchdog exit
    // and PID reuse cannot move some other process into a scope that the
    // next restart will kill.
    let pid = getsockopt(&stream, PeerPidfd)?;
    let peer_pid = peer.pid().ok_or(io::ErrorKind::PermissionDenied)?;
    if std::fs::read_to_string(format!("/proc/{peer_pid}/cgroup"))?
        != std::fs::read_to_string("/proc/self/cgroup")?
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    match stream.read_u8().await? {
        b'G' => return stream.write_all(&[1]).await,
        b'S' => {}
        _ => return Err(io::ErrorKind::InvalidData.into()),
    }
    let mut bytes = [0; 16];
    stream.read_exact(&mut bytes).await?;
    start(Uuid::from_bytes(bytes), pid).await?;
    stream.write_all(&[1]).await
}

async fn start_scope(bus: &zbus::Connection, generation: Uuid, pid: OwnedFd) -> io::Result<()> {
    let properties = [
        ("Slice", Value::from(VM_SLICE)),
        ("PIDFDs", Value::from(Array::from(vec![Fd::from(&pid)]))),
    ];
    let aux: Vec<(&str, Vec<(&str, Value<'_>)>)> = Vec::new();
    let reply = bus
        .call_method(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            Some("org.freedesktop.systemd1.Manager"),
            "StartTransientUnit",
            &(vm_scope(generation), "fail", &properties[..], aux),
        )
        .await
        .map_err(io::Error::other)?;
    let _: OwnedObjectPath = reply.body().deserialize().map_err(io::Error::other)?;
    Ok(())
}

async fn deadline<T>(task: impl std::future::Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(REQUEST_BOUND, task).await?
}

pub(super) struct StartupFence(());

async fn worker() -> io::Result<()> {
    worker_with(sessions::live::Worker::spawn).await
}

/// The worker, with the session worker's start supplied. The installed one
/// is `Worker::spawn`; only the ignored lab entry of `lab_proof10` passes
/// another.
async fn worker_with(
    spawn: impl FnOnce(&Path, sessions::Journal) -> io::Result<sessions::live::Worker>,
) -> io::Result<()> {
    let owner = user(SUPERVISOR)?.uid;
    let daemon = user(DAEMON)?;
    if owner.is_root() || owner == daemon.uid || owner != nix::unistd::geteuid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let fenced = deadline(async {
        let name = std::env::var_os(SCOPE_BROKER_ENV).ok_or(io::ErrorKind::NotFound)?;
        let gate = unix::UnixStream::connect_addr(&SocketAddr::from_abstract_name(
            name.as_encoded_bytes(),
        )?)?;
        gate.set_nonblocking(true)?;
        let mut gate = UnixStream::from_std(gate)?;
        if gate.peer_cred()?.uid() != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        gate.write_all(b"G").await?;
        if gate.read_u8().await? != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(StartupFence(()))
    })
    .await?;
    let journal = sessions::Journal::recover(
        Path::new("/var/lib/canaveral-supervisor/sessions"),
        sessions::FencedSlice::from_startup_broker(fenced),
    )?;
    let sessions = spawn(Path::new("/var/lib/canaveral-supervisor"), journal)?;
    let listener = bind(Path::new(SOCKET), daemon.gid)?;
    use std::io::Write;
    std::io::stdout().write_all(&[1])?;
    std::io::stdout().flush()?;
    loop {
        let (connection, _) = listener.accept().await?;
        let _ = sessions.answer(connection, daemon.uid.as_raw()).await;
    }
}

fn bind(path: &Path, daemon_group: Gid) -> io::Result<UnixListener> {
    match std::fs::symlink_metadata(path) {
        Ok(old) if old.file_type().is_socket() && old.uid() == nix::unistd::geteuid().as_raw() => {
            std::fs::remove_file(path)?;
        }
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    chown(path, None, Some(daemon_group))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

pub(super) fn generation_scope_empty(generation: Uuid) -> io::Result<bool> {
    let root = Path::new(CGROUP_ROOT);
    if rustix::fs::statfs(root)?.f_type != libc::CGROUP2_SUPER_MAGIC {
        return Err(io::Error::other("protected VM scopes require cgroup v2"));
    }
    let scope = root.join(&VM_SLICE_CGROUP[1..]).join(vm_scope(generation));
    super::populated(&scope).map(|populated| !populated)
}

async fn fence_installed_scopes() -> io::Result<()> {
    if !nix::unistd::geteuid().is_root() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let root = Path::new(CGROUP_ROOT);
    fence_cgroup(root, &root.join(&VM_SLICE_CGROUP[1..]), FENCE_BOUND).await
}

async fn fence_cgroup(root: &Path, slice: &Path, bound: Duration) -> io::Result<()> {
    if rustix::fs::statfs(root)?.f_type != libc::CGROUP2_SUPER_MAGIC {
        return Err(io::Error::other("protected VM scopes require cgroup v2"));
    }
    fence(slice, bound).await
}

#[cfg(all(test, feature = "native-host-fixture"))]
mod lab_proof10;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scope_request_checks_uid_before_reading() {
        let (_client, server) = UnixStream::pair().unwrap();
        let other_uid = server.peer_cred().unwrap().uid() ^ 1;
        let error = timeout(
            Duration::from_secs(1),
            scope_request(server, other_uid, |_, _| async {
                panic!("must not request a scope for a different UID");
            }),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn scope_request_routes_only_the_exact_peer_and_generation() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let uid = server.peer_cred().unwrap().uid();
        let generation = Uuid::new_v4();
        client.write_all(b"S").await.unwrap();
        client.write_all(generation.as_bytes()).await.unwrap();
        scope_request(server, uid, |actual, pid| async move {
            assert_eq!(actual, generation);
            use std::os::fd::AsRawFd;
            let peer = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pid.as_raw_fd()))?;
            let expected = rustix::process::getpid().as_raw_nonzero().to_string();
            assert!(peer
                .lines()
                .any(|line| line.split_ascii_whitespace().eq(["Pid:", &expected])));
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(client.read_u8().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn renewal_bind_sets_group_permissions_and_preserves_a_foreign_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renewal.sock");
        std::fs::write(&path, b"foreign").unwrap();
        let group = nix::unistd::getegid();
        assert_eq!(
            bind(&path, group).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"foreign");
        std::fs::remove_file(&path).unwrap();
        drop(bind(&path, group).unwrap());
        let _listener = bind(&path, group).unwrap();
        let metadata = std::fs::symlink_metadata(path).unwrap();
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.gid(), group.as_raw());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o660);
    }

    #[tokio::test]
    async fn linux_fence_rejects_plain_files_as_halt_proof() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cgroup.events"), b"populated 0\n").unwrap();
        assert!(fence_cgroup(dir.path(), dir.path(), FENCE_BOUND)
            .await
            .is_err());
    }

    #[cfg(feature = "native-host-fixture")]
    #[tokio::test]
    #[ignore = "requires CANAVERAL_TEST_FREEZER, a dedicated writable Linux cgroup v2 subtree"]
    async fn linux_fence_kills_and_waits_for_a_real_scope() {
        let parent = std::path::PathBuf::from(std::env::var_os("CANAVERAL_TEST_FREEZER").unwrap());
        let slice = parent.join(format!("scope-{}", Uuid::new_v4()));
        std::fs::create_dir(&slice).unwrap();
        let mut process = Command::new("/usr/bin/sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        std::fs::write(
            slice.join("cgroup.procs"),
            process.id().unwrap().to_string(),
        )
        .unwrap();
        assert!(super::super::populated(&slice).unwrap());
        let stopped = fence_cgroup(&parent, &slice, FENCE_BOUND).await;
        let exit = timeout(FENCE_BOUND, process.wait()).await.unwrap().unwrap();
        assert!(!super::super::populated(&slice).unwrap());
        std::fs::remove_dir(slice).unwrap();
        assert!(stopped.is_ok(), "{stopped:?}");
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(exit.signal(), Some(libc::SIGKILL));
    }
}
