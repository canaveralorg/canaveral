//! `session_probe AGENT ROOT UID GID TARGET`: starts the agent with
//! `ROOT UID GID TARGET` and runs one protocol session against it. Exits 0 on
//! success and 1 with the reason otherwise. The image trial runs it in a guest.

#[cfg(unix)]
#[path = "../tests/support/session_probe.rs"]
mod session_probe;

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut arguments = std::env::args_os().skip(1);
    let Some(agent) = arguments.next() else {
        eprintln!("usage: session_probe AGENT ROOT UID GID TARGET");
        std::process::exit(2);
    };
    let rest: Vec<_> = arguments.collect();
    if rest.len() != 4 {
        eprintln!("usage: session_probe AGENT ROOT UID GID TARGET");
        std::process::exit(2);
    }
    if let Err(message) = session_probe::probe(agent.as_ref(), &rest).await {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    eprintln!("the guest agent runs on Linux and macOS only");
    std::process::exit(2);
}
