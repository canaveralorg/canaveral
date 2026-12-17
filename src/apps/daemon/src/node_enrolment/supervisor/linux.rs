use super::{answer, fence, Client};
use crate::local_cli::Failure;
use canaverald::compute::protected::service::{
    vm_scope, SCOPE_BROKER_ENV, VM_SLICE, VM_SLICE_CGROUP,
};
use nix::{
    sys::socket::{getsockopt, sockopt::PeerPidfd},
    unistd::{Group, User},
};
use std::io;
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
const SOCKET_ENV: &str = "CANAVERAL_VM_SUPERVISOR_SOCKET";
const REQUEST_BOUND: Duration = Duration::from_secs(3);
const FENCE_BOUND: Duration = Duration::from_secs(3);
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

pub(super) fn client() -> Option<Client> {
    let path = std::env::var_os(SOCKET_ENV)?;
    Some(Client {
        path: path.into(),
        uid: user(SUPERVISOR).ok()?.uid.as_raw(),
    })
}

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

async fn service() -> io::Result<()> {
    fence_installed_scopes().await?;
    let supervisor = user(SUPERVISOR)?;
    if supervisor.uid.is_root() || supervisor.uid == user(DAEMON)?.uid {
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
    if let Some(kvm) = Group::from_name("kvm")? {
        command.args(["--groups", &kvm.gid.to_string()]);
    } else {
        command.arg("--clear-groups");
    }
    let mut child = command
        .arg(std::env::current_exe()?)
        .arg("--vm-supervisor-worker")
        .env(SCOPE_BROKER_ENV, broker_name)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pid = child.id().ok_or(io::ErrorKind::BrokenPipe)?;
    let mut ready = [0];
    let mut stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    timeout(REQUEST_BOUND, async {
        let (proof, _) = broker.accept().await?;
        scope_request(&bus, proof, supervisor.uid.as_raw()).await?;
        stdout.read_exact(&mut ready).await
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
                if let Err(error) = deadline(scope_request(&bus, stream, supervisor.uid.as_raw())).await {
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

async fn scope_request(
    bus: &zbus::Connection,
    mut stream: UnixStream,
    supervisor_uid: u32,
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
    let generation = Uuid::from_bytes(bytes);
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
    stream.write_all(&[1]).await
}

async fn deadline<T>(task: impl std::future::Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(REQUEST_BOUND, task).await?
}

async fn worker() -> io::Result<()> {
    let owner = user(SUPERVISOR)?.uid;
    let daemon = user(DAEMON)?.uid;
    if owner.is_root() || owner == daemon || owner != nix::unistd::geteuid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    deadline(async {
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
        Ok(())
    })
    .await?;
    let listener = bind(SOCKET, 0o666)?;
    use std::io::Write;
    std::io::stdout().write_all(&[1])?;
    std::io::stdout().flush()?;
    loop {
        let (connection, _) = listener.accept().await?;
        // VM dispatch supplies active bindings in package 8. Until then an
        // installed supervisor opens no execution authority over the socket.
        let _ = timeout(REQUEST_BOUND, answer(connection, daemon.as_raw(), None)).await;
    }
}

fn bind(path: &str, mode: u32) -> io::Result<UnixListener> {
    match std::fs::symlink_metadata(path) {
        Ok(old) if old.file_type().is_socket() && old.uid() == nix::unistd::geteuid().as_raw() => {
            std::fs::remove_file(path)?;
        }
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(listener)
}

async fn fence_installed_scopes() -> io::Result<()> {
    if !nix::unistd::geteuid().is_root() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if rustix::fs::statfs(CGROUP_ROOT)?.f_type != libc::CGROUP2_SUPER_MAGIC {
        return Err(io::Error::other("protected VM scopes require cgroup v2"));
    }
    fence(
        &Path::new(CGROUP_ROOT).join(&VM_SLICE_CGROUP[1..]),
        FENCE_BOUND,
    )
    .await
}
