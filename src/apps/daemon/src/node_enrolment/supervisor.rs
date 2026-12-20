//! Private renewal forwarding. The daemon carries signed bytes, and the
//! owning supervisor verifies them against its own applied placement trust.
#[cfg(test)]
use super::read_frame;
use super::write_frame;
use canaveral_supervisor::renewal::Heartbeat;
#[cfg(test)]
use canaveral_supervisor::Outcome;
use canaverald::control_renewal::RosterHandoff;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::path::PathBuf;
use tokio::net::UnixStream;
#[cfg(test)]
use {
    crate::local_cli::Failure,
    canaveral_supervisor::renewal::VerifiedEnvelope,
    canaverald::control_renewal::{HostHeartbeats, HostRenewalTrust},
};

const FRAME_LIMIT: usize = super::REPLY_LIMIT * 2;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
pub(super) mod sessions;

#[cfg(target_os = "linux")]
pub(crate) use linux::service_command;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SignedRenewal {
    pub envelope: Vec<u8>,
    pub signature: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Record { retry: Option<u64> },
    Deliver(SignedRenewal),
    Activate(Box<RosterHandoff>),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Heartbeat(Box<Heartbeat>),
    NoOutstandingRequest,
    Delivered,
    Activated,
    Unavailable,
}

#[cfg(test)]
struct Client {
    path: PathBuf,
    uid: u32,
}

#[cfg(test)]
impl Client {
    async fn exchange(&self, request: Request) -> Option<Reply> {
        let mut connection = UnixStream::connect(&self.path).await.ok()?;
        if connection.peer_cred().ok()?.uid() != self.uid {
            return None;
        }
        write_frame(&mut connection, &request, FRAME_LIMIT)
            .await
            .ok()?;
        read_frame(&mut connection, FRAME_LIMIT).await.ok()
    }
}

#[cfg(test)]
struct Session<'a> {
    owner: &'a HostHeartbeats,
    trust: &'a mut HostRenewalTrust,
}

#[cfg(test)]
async fn answer(
    mut connection: UnixStream,
    daemon_uid: u32,
    session: Option<Session<'_>>,
) -> Result<(), Failure> {
    if connection.peer_cred().map_err(|_| Failure::Network)?.uid() != daemon_uid {
        return Err(Failure::Network);
    }
    let request = read_frame(&mut connection, FRAME_LIMIT).await?;
    let reply = match (session, request) {
        (Some(session), Request::Record { retry }) => {
            match session.owner.record_request(retry).await {
                Some(Ok(heartbeat)) => Reply::Heartbeat(Box::new(heartbeat)),
                Some(Err(Outcome::NoOutstandingRequest)) => Reply::NoOutstandingRequest,
                _ => Reply::Unavailable,
            }
        }
        (Some(session), Request::Deliver(signed)) => {
            match VerifiedEnvelope::verify(
                &signed.envelope,
                &signed.signature,
                session.trust.configuration().roster,
            ) {
                Ok(verified) => {
                    session.owner.deliver(verified).await;
                    Reply::Delivered
                }
                Err(_) => Reply::Unavailable,
            }
        }
        (Some(session), Request::Activate(handoff)) => {
            // A handoff never moves the session into another epoch.
            let epoch = session.trust.epoch();
            let next = handoff.steps.last().and_then(|step| {
                HostRenewalTrust::from_verified_checkpoint(&step.checkpoint, epoch)
            });
            match next {
                Some(next)
                    if matches!(
                        session.owner.activate_roster(&handoff, epoch).await,
                        Some(Ok(()))
                    ) =>
                {
                    *session.trust = next;
                    Reply::Activated
                }
                _ => Reply::Unavailable,
            }
        }
        (None, _) => Reply::Unavailable,
    };
    write_frame(&mut connection, &reply, FRAME_LIMIT).await
}

#[cfg(any(target_os = "linux", test))]
async fn legacy_without_session(
    connection: &mut UnixStream,
    _request: Request,
) -> Result<(), crate::local_cli::Failure> {
    write_frame(connection, &Reply::Unavailable, FRAME_LIMIT).await
}

#[cfg(any(target_os = "linux", test))]
use {
    canaveral_supervisor::{BootClock, Instant},
    std::{io, path::Path, time::Duration},
    tokio::time::sleep,
};

#[cfg(any(target_os = "linux", test))]
async fn fence(slice: &Path, bound: Duration) -> io::Result<()> {
    if !populated(slice)? {
        return Ok(());
    }

    match std::fs::write(slice.join("cgroup.kill"), b"1") {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound && !populated(slice)? => {
            return Ok(())
        }
        Err(error) => return Err(error),
    }
    let clock = BootClock::open().ok_or(io::Error::other("boot clock unavailable"))?;
    let now = || {
        clock
            .sample_non_decreasing()
            .map(|(_, time)| time)
            .ok_or(io::Error::other("boot clock unavailable"))
    };
    let end = Instant(
        now()?
            .0
            .saturating_add(bound.as_nanos().try_into().unwrap_or(u64::MAX)),
    );
    while populated(slice)? {
        if now()? >= end {
            return Err(io::Error::other(
                "cannot confirm protected VM slice is empty",
            ));
        }
        sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn populated(slice: &Path) -> io::Result<bool> {
    match std::fs::read_to_string(slice.join("cgroup.events")) {
        Ok(events) => match events.lines().find(|line| line.starts_with("populated ")) {
            Some("populated 0") => Ok(false),
            Some("populated 1") => Ok(true),
            _ => Err(io::ErrorKind::InvalidData.into()),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound && !slice.try_exists()? => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) async fn forward_grant_fixture<T>(
    path: PathBuf,
    trust: &HostRenewalTrust,
    signed: SignedRenewal,
    receive: impl FnOnce(VerifiedEnvelope) -> T,
) -> T {
    use canaverald::control_renewal::SupervisorHeartbeat;

    let uid = rustix::process::geteuid().as_raw();
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let (owner, mut inbox) = HostHeartbeats::channel();
    let mut trust = trust.clone();
    let serve = async {
        let (connection, _) = listener.accept().await.unwrap();
        answer(
            connection,
            uid,
            Some(Session {
                owner: &owner,
                trust: &mut trust,
            }),
        )
        .await
        .unwrap();
    };
    let forward = async {
        let client = Client { path, uid };
        assert!(matches!(
            client.exchange(Request::Deliver(signed)).await,
            Some(Reply::Delivered)
        ));
    };
    let consume = async {
        let SupervisorHeartbeat::Deliver(reply) = inbox.recv().await.unwrap() else {
            panic!("expected a signed renewal");
        };
        receive(*reply)
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(serve, forward, consume).2
    })
    .await
    .expect("local supervisor exchange timed out")
}
