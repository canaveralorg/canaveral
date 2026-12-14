//! Channels the node opens into a guest: an AF_VSOCK listener that admits
//! the host only.
//!
//! Each admitted connection first receives the agent's generation as eight
//! big-endian bytes, as in stdio mode, and then serves one channel. One
//! channel is served at a time and the target stays alive between them, so a
//! node that reconnects resumes transfers and terminals.
//!
//! Processes in the guest can reach the listener too. They are refused by
//! the peer address the kernel reports, and connections keep being accepted
//! while a channel is served, so refused ones cannot fill the backlog the
//! host needs.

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
                .async_io(Interest::READABLE, |socket| {
                    Ok(rustix::net::accept(socket)?)
                })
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
            rustix::io::fcntl_setfd(&stream, rustix::io::FdFlags::CLOEXEC)?;
            if (self.admit)(stream.as_fd()) {
                return Ok(stream);
            }
        }
    }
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
    use std::os::unix::net::UnixStream as StdStream;
    use std::path::Path;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;
    use uuid::Uuid;

    const GENERATION: u64 = 7;

    /// Unix sockets stand in for vsock: the socket named `host` plays the
    /// host, every other peer a process in the guest.
    fn named_host(stream: BorrowedFd<'_>) -> bool {
        let stream = StdStream::from(stream.try_clone_to_owned().unwrap());
        stream.peer_addr().is_ok_and(|peer| {
            peer.as_pathname()
                .is_some_and(|path| path.ends_with("host"))
        })
    }

    fn connect(directory: &Path, host: bool) -> UnixStream {
        let socket = net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        if host {
            let name = directory.join("host");
            let _ = std::fs::remove_file(&name);
            net::bind(&socket, &SocketAddrUnix::new(&name).unwrap()).unwrap();
        }
        net::connect(
            &socket,
            &SocketAddrUnix::new(directory.join("agent")).unwrap(),
        )
        .unwrap();
        let socket = StdStream::from(socket);
        socket.set_nonblocking(true).unwrap();
        UnixStream::from_std(socket).unwrap()
    }

    async fn open(stream: &mut UnixStream, target: Uuid) -> wire::Result<()> {
        let generation = tokio::time::timeout(Duration::from_secs(5), stream.read_u64())
            .await
            .expect("the agent announces its generation")
            .unwrap();
        assert_eq!(generation, GENERATION);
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

    #[tokio::test]
    async fn only_the_host_opens_channels_and_it_can_reconnect() {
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
        // Smaller than the refused connections made below.
        net::listen(&socket, 2).unwrap();
        let listener = Listener::new(socket, named_host).unwrap();
        let target = Uuid::from_u128(1);
        let agent = Shared::new(
            Agent::with_unverified_workspace(
                directory.path(),
                rustix::process::getuid().as_raw(),
                rustix::process::getgid().as_raw(),
                target,
                GENERATION,
                Limits::default(),
            )
            .unwrap(),
        );
        let client = async {
            let refuse = || async {
                let mut guest = connect(directory.path(), false);
                let mut byte = [0];
                let read = tokio::time::timeout(Duration::from_secs(5), guest.read(&mut byte));
                assert!(matches!(read.await.unwrap(), Ok(0) | Err(_)));
            };
            refuse().await;
            let mut first = connect(directory.path(), true);
            open(&mut first, target).await.unwrap();
            // Refused connections do not disturb the open channel or keep
            // the host from queueing its next one.
            for _ in 0..8 {
                refuse().await;
            }
            let mut stale = connect(directory.path(), true);
            let mut second = connect(directory.path(), true);
            assert_eq!(stale.read(&mut [0]).await.unwrap(), 0, "replaced");
            wire::send(&mut first, &Message::Ping { nonce: 1 }, IO_TIMEOUT)
                .await
                .unwrap();
            let pong = wire::receive(&mut first, IO_TIMEOUT).await.unwrap();
            assert_eq!(pong, Message::Pong { nonce: 1 });
            drop(first);
            open(&mut second, target).await.unwrap();
            second.shutdown().await.unwrap();
            // A Hello for another target ends only its own channel.
            let mut wrong = connect(directory.path(), true);
            assert!(open(&mut wrong, Uuid::from_u128(2)).await.is_err());
            let mut third = connect(directory.path(), true);
            open(&mut third, target).await.unwrap();
        };
        tokio::select! {
            result = serve_listener(&agent, &listener, GENERATION, crate::TICK) => {
                panic!("the listener stopped: {result:?}")
            }
            () = client => {}
        }
    }
}
