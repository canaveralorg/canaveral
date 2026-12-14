//! Channels the node opens into a guest: an AF_VSOCK listener that admits
//! the host only.
//!
//! Each admitted connection first receives the agent's generation as eight
//! big-endian bytes, as in stdio mode, and then serves one channel. One
//! channel is served at a time and the target stays alive between them, so a
//! node that reconnects resumes transfers and terminals.
//!
//! Processes in the guest can reach the listener too. Every peer enters the
//! same kernel backlog first. The agent then refuses guests by the peer
//! address the kernel reports, and it keeps accepting while a channel is
//! served, so that guests holding connections open do not occupy the backlog.

use crate::{serve_with_tick, stdio::NonBlocking, ServedTarget, Shared};
use canaveral_agent_protocol::{Fault, Result, IO_TIMEOUT};
use rustix::io::Errno;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::Duration;
use tokio::io::{unix::AsyncFd, AsyncWriteExt, Interest};

/// A listening stream socket and the rule for the peers it admits.
pub struct Listener {
    socket: AsyncFd<OwnedFd>,
    admit: fn(BorrowedFd<'_>) -> bool,
}

impl Listener {
    /// Listen on an AF_VSOCK port for the host (CID 2) only. Must be called
    /// within a Tokio runtime with I/O enabled.
    #[cfg(target_os = "linux")]
    pub fn vsock(port: u32) -> io::Result<Self> {
        Self::new(vsock::listen(port)?, vsock::peer_is_host)
    }

    fn new(socket: OwnedFd, admit: fn(BorrowedFd<'_>) -> bool) -> io::Result<Self> {
        rustix::io::ioctl_fionbio(&socket, true)?;
        // SAFETY: the `OwnedFd` is open, owned by the `AsyncFd` for its whole
        // life and always reports the same descriptor.
        let socket = unsafe { AsyncFd::register_with_interest(socket, Interest::READABLE) }?;
        Ok(Self { socket, admit })
    }

    /// The next admitted connection. Refused ones are closed unanswered.
    async fn accept(&self) -> io::Result<OwnedFd> {
        loop {
            let accepted = self
                .socket
                .async_io(Interest::READABLE, |socket| Ok(accept(socket)?))
                .await;
            let stream = match accepted {
                Ok(stream) => stream,
                // The peer gave up while it was queued, or a signal arrived.
                Err(error)
                    if matches!(
                        Errno::from_io_error(&error),
                        Some(Errno::CONNABORTED | Errno::INTR)
                    ) =>
                {
                    continue
                }
                Err(error) => return Err(error),
            };
            if (self.admit)(stream.as_fd()) {
                return Ok(stream);
            }
        }
    }
}

/// Accept one connection that no command can inherit. A command may start on
/// another thread at any moment, so the kernel must set close-on-exec as it
/// creates the descriptor.
#[cfg(target_os = "linux")]
fn accept(socket: impl AsFd) -> rustix::io::Result<OwnedFd> {
    use rustix::net::SocketFlags;
    rustix::net::accept_with(socket, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK)
}

/// Tests only: the listener ships on Linux alone, and this system has no
/// call that sets the flag atomically.
#[cfg(not(target_os = "linux"))]
fn accept(socket: impl AsFd) -> rustix::io::Result<OwnedFd> {
    let stream = rustix::net::accept(socket)?;
    rustix::io::fcntl_setfd(&stream, rustix::io::FdFlags::CLOEXEC)?;
    Ok(stream)
}

/// Serve the node's connections one after another until the listener or the
/// target fails. While a channel is open, the newest admitted connection
/// waits for it and replaces one that was already waiting.
pub async fn serve_listener<T: ServedTarget + Send + 'static>(
    target: &Shared<T>,
    listener: &Listener,
    generation: u64,
    interval: Duration,
) -> Result<()> {
    if interval.is_zero() {
        return Err(Fault::Limit);
    }
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut waiting = None;
    loop {
        let stream = match waiting.take() {
            Some(stream) => stream,
            None => tokio::select! {
                _ = ticks.tick() => {
                    target.tick().await?;
                    continue;
                }
                accepted = listener.accept() => accepted.map_err(|_| Fault::Io)?,
            },
        };
        let channel = serve_connection(target, stream, generation, interval);
        tokio::pin!(channel);
        loop {
            tokio::select! {
                // A faulty or stale connection cannot end the incarnation.
                _ = &mut channel => break,
                accepted = listener.accept() => waiting = Some(accepted.map_err(|_| Fault::Io)?),
            }
        }
    }
}

async fn serve_connection<T: ServedTarget + Send + 'static>(
    target: &Shared<T>,
    stream: OwnedFd,
    generation: u64,
    interval: Duration,
) -> Result<()> {
    let transport = || -> io::Result<_> {
        let writer = NonBlocking::new(rustix::io::fcntl_dupfd_cloexec(&stream, 3)?)?;
        Ok((NonBlocking::new(stream)?, writer))
    };
    let (reader, mut writer) = transport().map_err(|_| Fault::Io)?;
    tokio::time::timeout(IO_TIMEOUT, writer.write_all(&generation.to_be_bytes()))
        .await
        .map_err(|_| Fault::Deadline)?
        .map_err(|_| Fault::Io)?;
    serve_with_tick(target, None, reader, writer, interval).await
}

#[cfg(target_os = "linux")]
mod vsock {
    use std::io;
    use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

    const BACKLOG: i32 = 16;

    fn address() -> (libc::sockaddr_vm, libc::socklen_t) {
        (
            // SAFETY: `sockaddr_vm` is plain integers, for which all zeros
            // is a valid value.
            unsafe { std::mem::zeroed() },
            std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
        )
    }

    pub fn listen(port: u32) -> io::Result<OwnedFd> {
        // SAFETY: `socket` takes integers only.
        let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `socket` just returned this descriptor and nothing else
        // owns it.
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        let (mut address, length) = address();
        address.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        address.svm_port = port;
        address.svm_cid = libc::VMADDR_CID_ANY;
        // SAFETY: `address` is an initialized `sockaddr_vm` of `length`
        // bytes, and the descriptor is open.
        if unsafe { libc::bind(fd, std::ptr::from_ref(&address).cast(), length) } != 0
            || unsafe { libc::listen(fd, BACKLOG) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    /// Whether the kernel reports the host as the connection's peer.
    pub fn peer_is_host(stream: BorrowedFd<'_>) -> bool {
        let (mut peer, expected) = address();
        let mut length = expected;
        // SAFETY: `peer` is writable for `length` bytes, and the descriptor
        // is open.
        let found = unsafe {
            libc::getpeername(
                stream.as_raw_fd(),
                std::ptr::from_mut(&mut peer).cast(),
                &mut length,
            )
        };
        found == 0
            && length == expected
            && peer.svm_family == libc::AF_VSOCK as libc::sa_family_t
            && peer.svm_cid == libc::VMADDR_CID_HOST
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Agent;
    use canaveral_agent_protocol::{self as wire, Binding, Message};
    use canaveral_capability::{Limits, VERSION};
    use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketType};
    use std::future::Future;
    use std::os::unix::net::UnixStream as StdStream;
    use std::path::Path;
    use tokio::io::AsyncReadExt;
    use tokio::net::UnixStream;
    use uuid::Uuid;

    const GENERATION: u64 = 7;
    const TARGET: Uuid = Uuid::from_u128(1);
    /// Smaller than the numbers of refused connections made below.
    const BACKLOG: i32 = 2;

    /// Unix sockets stand in for vsock: the socket named `host` plays the
    /// host, every other peer a process in the guest.
    fn named_host(stream: BorrowedFd<'_>) -> bool {
        let stream = StdStream::from(stream.try_clone_to_owned().unwrap());
        stream.peer_addr().is_ok_and(|peer| {
            peer.as_pathname()
                .is_some_and(|path| path.ends_with("host"))
        })
    }

    /// Connect without blocking, and retry for a while when the backlog is
    /// full, which Linux and macOS report differently.
    fn dial(directory: &Path, host: bool) -> StdStream {
        for _ in 0..500 {
            let socket = net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
            rustix::io::ioctl_fionbio(&socket, true).unwrap();
            if host {
                let name = directory.join("host");
                let _ = std::fs::remove_file(&name);
                net::bind(&socket, &SocketAddrUnix::new(&name).unwrap()).unwrap();
            }
            let agent = SocketAddrUnix::new(directory.join("agent")).unwrap();
            match net::connect(&socket, &agent) {
                Ok(()) => return StdStream::from(socket),
                Err(Errno::AGAIN | Errno::CONNREFUSED) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        }
        panic!("the backlog stayed full");
    }

    async fn connect(directory: &Path, host: bool) -> UnixStream {
        let directory = directory.to_owned();
        let stream = tokio::task::spawn_blocking(move || dial(&directory, host));
        UnixStream::from_std(stream.await.unwrap()).unwrap()
    }

    async fn open(stream: &mut UnixStream, target: Uuid, generation: u64) -> wire::Result<()> {
        let announced = tokio::time::timeout(Duration::from_secs(5), stream.read_u64())
            .await
            .expect("the agent announces its generation")
            .unwrap();
        assert_eq!(announced, GENERATION);
        let binding = Binding {
            target,
            generation,
            session: Uuid::new_v4(),
        };
        let hello = Message::Hello {
            versions: vec![wire::VERSION],
            contract_versions: vec![VERSION],
            binding: binding.clone(),
        };
        wire::send(stream, &hello, IO_TIMEOUT).await?;
        match wire::receive(stream, IO_TIMEOUT).await? {
            Message::Ready { binding: ready, .. } if ready == binding => Ok(()),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    /// Run `client` against an agent that listens in a directory, within a
    /// deadline.
    async fn with_agent<F: Future<Output = ()>>(client: impl FnOnce(std::path::PathBuf) -> F) {
        // A short path: a Unix socket name holds about 100 bytes.
        let directory = tempfile::Builder::new()
            .prefix("cnv")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        net::bind(
            &socket,
            &SocketAddrUnix::new(directory.path().join("agent")).unwrap(),
        )
        .unwrap();
        net::listen(&socket, BACKLOG).unwrap();
        let listener = Listener::new(socket, named_host).unwrap();
        let agent = Shared::new(
            Agent::with_unverified_workspace(
                directory.path(),
                rustix::process::getuid().as_raw(),
                rustix::process::getgid().as_raw(),
                TARGET,
                GENERATION,
                Limits::default(),
            )
            .unwrap(),
        );
        tokio::select! {
            result = serve_listener(&agent, &listener, GENERATION, crate::TICK) => {
                panic!("the listener stopped: {result:?}")
            }
            done = tokio::time::timeout(
                Duration::from_secs(30),
                client(directory.path().to_owned()),
            ) => done.expect("the client finishes in time"),
        }
    }

    #[tokio::test]
    async fn only_the_host_opens_channels_and_it_can_reconnect() {
        with_agent(|directory| async move {
            let refuse = || async {
                let mut guest = connect(&directory, false).await;
                assert!(matches!(guest.read(&mut [0]).await, Ok(0) | Err(_)));
            };
            refuse().await;
            let mut first = connect(&directory, true).await;
            open(&mut first, TARGET, GENERATION).await.unwrap();
            // Refused connections do not disturb the open channel.
            for _ in 0..8 {
                refuse().await;
            }
            let mut stale = connect(&directory, true).await;
            let mut second = connect(&directory, true).await;
            assert_eq!(stale.read(&mut [0]).await.unwrap(), 0, "replaced");
            wire::send(&mut first, &Message::Ping { nonce: 1 }, IO_TIMEOUT)
                .await
                .unwrap();
            let pong = wire::receive(&mut first, IO_TIMEOUT).await.unwrap();
            assert_eq!(pong, Message::Pong { nonce: 1 });
            drop(first);
            open(&mut second, TARGET, GENERATION).await.unwrap();
        })
        .await;
    }

    /// Many more guest connections than the backlog holds, all kept open by
    /// the guest while a channel is served.
    #[tokio::test]
    async fn guest_connections_held_open_leave_room_for_the_host() {
        with_agent(|directory| async move {
            let mut first = connect(&directory, true).await;
            open(&mut first, TARGET, GENERATION).await.unwrap();
            let mut guests = Vec::new();
            for _ in 0..16 * BACKLOG {
                guests.push(connect(&directory, false).await);
            }
            let mut second = connect(&directory, true).await;
            drop(first);
            open(&mut second, TARGET, GENERATION).await.unwrap();
            for mut guest in guests {
                assert!(matches!(guest.read(&mut [0]).await, Ok(0) | Err(_)));
            }
        })
        .await;
    }

    /// A Hello for another generation or target ends only its own channel.
    #[tokio::test]
    async fn a_stale_generation_opens_no_channel() {
        with_agent(|directory| async move {
            for (target, generation) in [
                (TARGET, GENERATION - 1),
                (TARGET, GENERATION + 1),
                (Uuid::from_u128(2), GENERATION),
            ] {
                let mut stale = connect(&directory, true).await;
                assert!(open(&mut stale, target, generation).await.is_err());
            }
            let mut current = connect(&directory, true).await;
            open(&mut current, TARGET, GENERATION).await.unwrap();
        })
        .await;
    }

    /// Commands start on other threads while connections are accepted. One
    /// that inherited a connection would hold it open for as long as it
    /// runs. Linux only: the fallback for other systems has that gap.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_started_during_an_accept_inherits_no_connection() {
        use std::io::Read;
        use std::process::{Command, Stdio};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        /// Releases the commands also when the test fails.
        struct Finish<'a>(&'a AtomicBool);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        const STARTERS: usize = 4;
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let name = directory.path().join("agent");
        let listener = std::os::unix::net::UnixListener::bind(&name).unwrap();
        let (done, starting) = (AtomicBool::new(false), AtomicUsize::new(STARTERS));
        let mut inherited = 0;
        std::thread::scope(|scope| {
            for _ in 0..STARTERS {
                scope.spawn(|| {
                    let start = || {
                        Command::new("/bin/sleep")
                            .arg("60")
                            .stdin(Stdio::null())
                            .spawn()
                    };
                    let children: Vec<_> = (0..64).map_while(|_| start().ok()).collect();
                    starting.fetch_sub(1, Ordering::SeqCst);
                    while !done.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    for mut child in children {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                });
            }
            let _finish = Finish(&done);
            while inherited == 0 && starting.load(Ordering::SeqCst) != 0 {
                let mut peer = StdStream::connect(&name).unwrap();
                peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                drop(accept(&listener).unwrap());
                // End of file, unless a command still holds the connection.
                inherited += usize::from(!matches!(peer.read(&mut [0]), Ok(0)));
            }
        });
        assert_eq!(inherited, 0, "a command holds an accepted connection");
    }
}
