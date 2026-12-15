//! One protocol session against a built guest agent. The image trial runs it
//! inside a guest, and a conformance test runs it on the host, so the trial
//! proves the shipped binary serves the protocol and not only that it starts.

use canaveral_agent_protocol::{Binding, Deadlines, Message, NodeDriver};
use canaveral_capability::{Operation, Path, Reply, Request};
use std::ffi::OsString;
use std::path::Path as FsPath;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(30);

/// Runs `agent` with `args` (`ROOT UID GID TARGET`, the agent's own argument
/// contract) and checks four things: it announces a non-zero generation, it
/// answers the hello with an advertisement, it answers one `files.stat` of the
/// workspace root (the empty path) with a correlated success, and it exits with status 0 once
/// its input ends.
pub async fn probe(agent: &FsPath, args: &[OsString]) -> Result<(), String> {
    let target = args
        .last()
        .and_then(|target| target.to_str())
        .and_then(|target| Uuid::parse_str(target).ok())
        .ok_or("the last argument must be the target UUID")?;
    let mut child = tokio::process::Command::new(agent)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start the agent: {error}"))?;
    let mut stdout = child.stdout.take().ok_or("no agent output")?;
    let stdin = child.stdin.take().ok_or("no agent input")?;

    let generation = within("the generation", stdout.read_u64())
        .await?
        .map_err(|error| format!("the agent announced no generation: {error}"))?;
    if generation == 0 {
        return Err("the agent announced generation zero".into());
    }
    let binding = Binding {
        target,
        generation,
        session: Uuid::new_v4(),
    };
    let mut driver = within(
        "the advertisement",
        NodeDriver::connect(
            stdout,
            stdin,
            binding,
            vec![canaveral_capability::VERSION],
            Deadlines::default(),
        ),
    )
    .await?
    .map_err(|fault| format!("the handshake failed: {fault:?}"))?;
    if driver.advertisement().operations.is_empty() {
        return Err("the agent advertised no operations".into());
    }

    let request = Request::new(
        Operation::FilesStat,
        None,
        Path {
            path: String::new(),
        },
    )
    .map_err(|error| format!("cannot encode the request: {error:?}"))?;
    let id = 1;
    within(
        "sending the request",
        driver.send(Message::Request { id, request }),
    )
    .await?
    .map_err(|fault| format!("cannot send the request: {fault:?}"))?;
    loop {
        match within("the reply", driver.next())
            .await?
            .map_err(|fault| format!("no reply: {fault:?}"))?
        {
            Message::Reply {
                id: answered,
                reply: Reply::Ok(_),
            } if answered == id => break,
            Message::Reply {
                id: answered,
                reply,
            } if answered == id => {
                return Err(format!("files.stat failed: {reply:?}"));
            }
            _ => {}
        }
    }

    // Dropping the driver closes the agent's input, which ends it.
    drop(driver);
    let status = within("the exit", child.wait())
        .await?
        .map_err(|error| format!("cannot wait for the agent: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the agent exited with {status}"))
    }
}

async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> Result<T, String> {
    tokio::time::timeout(LIMIT, future)
        .await
        .map_err(|_| format!("timed out waiting for {what}"))
}
