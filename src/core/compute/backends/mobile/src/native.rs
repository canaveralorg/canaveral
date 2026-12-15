//! The real host: bounded child processes and the installed `canaveral-mobile-native`.
use crate::error::refuse;
use crate::host::*;
use crate::{Code, MobileError, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A tool that prints more than this is stopped and its outcome is unknown.
const OUTPUT_LIMIT: u64 = 4 << 20;
const PROCESS_TABLE_LIMIT: u64 = 64 << 20;
const LAUNCH_LIMIT: Duration = Duration::from_secs(30);

/// Runs device tools as bounded children in their own process group.
pub struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    fn run(&self, command: &Command) -> std::result::Result<CommandOutput, RunFailure> {
        bounded(command, OUTPUT_LIMIT)
    }
}

fn bounded(command: &Command, limit: u64) -> std::result::Result<CommandOutput, RunFailure> {
    let (executable, args) = command.argv.split_first().ok_or(RunFailure::NotStarted)?;
    let mut child = std::process::Command::new(executable)
        .args(args)
        .env_clear()
        .envs(&command.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| RunFailure::NotStarted)?;
    let deadline = Instant::now() + command.timeout;
    let (mut stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let input = command.input.clone();
    // Both pipes are served on their own thread, so a tool that stalls with one of them
    // open cannot hold the caller past the limit.
    std::thread::spawn(move || {
        if let Some(stdin) = &mut stdin {
            let _ = stdin.write_all(&input);
        }
    });
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut data = Vec::new();
        let read = stdout.map(|out| out.take(limit + 1).read_to_end(&mut data));
        let _ = sender.send(matches!(read, Some(Ok(_))).then_some(data));
    });
    let mut early = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => return abandon(child),
        }
        if early.is_none() {
            early = output.try_recv().ok();
        }
        let overflow = matches!(&early, Some(Some(data)) if data.len() as u64 > limit);
        if overflow || Instant::now() >= deadline {
            return abandon(child);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // The tool has exited, so its output ends at once unless a daemon it left behind kept
    // the pipe. That output is incomplete as far as anyone can tell.
    let data = match early {
        Some(data) => data,
        None => output.recv_timeout(Duration::from_secs(2)).ok().flatten(),
    };
    match data {
        Some(stdout) if stdout.len() as u64 <= limit => Ok(CommandOutput {
            status: status.code(),
            stdout,
        }),
        _ => Err(RunFailure::OutcomeUnknown),
    }
}

fn abandon(mut child: Child) -> std::result::Result<CommandOutput, RunFailure> {
    // The unreaped leader keeps the group id from being reused until `wait`.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
    Err(RunFailure::OutcomeUnknown)
}

/// Talks to the installed native helper.
pub struct NativeHost {
    helper: PathBuf,
}

impl NativeHost {
    pub fn new(helper: PathBuf) -> Result<Self> {
        if !helper.is_absolute() {
            return refuse(
                Code::InvalidSpec,
                "The native helper path must be absolute.",
            );
        }
        Ok(Self { helper })
    }

    fn ask(&self, args: &[&str], seconds: u64) -> Result<Value> {
        let mut argv = vec![self.helper.to_string_lossy().into_owned()];
        argv.extend(args.iter().map(|arg| arg.to_string()));
        let command = Command {
            argv,
            env: BTreeMap::new(),
            input: Vec::new(),
            timeout: Duration::from_secs(seconds),
        };
        bounded(&command, 1024)
            .ok()
            .filter(|output| output.status == Some(0))
            .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok())
            .filter(|value| value["version"] == 1)
            .ok_or_else(unavailable)
    }
}

fn unavailable() -> MobileError {
    MobileError::new(
        Code::ObservationUnavailable,
        "The native lease helper gave no valid answer.",
    )
}

fn clock(value: &Value) -> Result<ClockSample> {
    match (
        value["bootSessionID"].as_str(),
        value["continuous"].as_f64(),
    ) {
        (Some(session), Some(continuous)) if continuous >= 0.0 && !session.is_empty() => {
            Ok(ClockSample {
                boot_session_id: session.into(),
                continuous,
            })
        }
        _ => Err(unavailable()),
    }
}

fn absent(pid: i32) -> bool {
    let answer = unsafe { libc::kill(pid, 0) };
    answer == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Collects the detached child when it ends, so it never stays behind as a zombie.
fn reap(mut child: Child) -> mpsc::Receiver<Option<i32>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let status = child.wait().ok().and_then(|status| status.code());
        let _ = sender.send(status);
    });
    receiver
}

impl Host for NativeHost {
    fn platform(&self) -> Platform {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(target_os = "linux") {
            Platform::Linux
        } else {
            Platform::Other
        }
    }

    fn supervise(
        &self,
        storage: &Path,
        request: &Value,
    ) -> std::result::Result<Supervised, LaunchFailure> {
        let mut command = std::process::Command::new(&self.helper);
        command
            .arg("lease-supervise")
            .arg(storage)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Its own session, so it outlives this host process and its terminal or service.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
        };
        let mut child = command.spawn().map_err(|_| LaunchFailure { exit: None })?;
        let supervisor_pid = child.id() as i32;
        let (mut stdin, stdout) = (child.stdin.take(), child.stdout.take());
        // The request can hold an environment, so it travels on stdin and never in argv.
        let line = format!("{request}\n");
        std::thread::spawn(move || {
            if let Some(stdin) = &mut stdin {
                let _ = stdin.write_all(line.as_bytes());
            }
        });
        let (sender, answer) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            if let Some(stdout) = stdout {
                let _ = BufReader::new(stdout.take(4096)).read_line(&mut line);
            }
            let _ = sender.send(line);
        });
        let exit = reap(child);
        let answer = answer.recv_timeout(LAUNCH_LIMIT).unwrap_or_default();
        let value: Value = serde_json::from_str(&answer).unwrap_or_default();
        let pid = value["childPid"]
            .as_i64()
            .and_then(|pid| i32::try_from(pid).ok());
        match pid {
            Some(pid) if pid > 1 && value["supervisorPid"] == supervisor_pid => Ok(Supervised {
                pid,
                supervisor_pid,
            }),
            _ => Err(LaunchFailure {
                exit: exit.recv_timeout(Duration::from_secs(2)).ok().flatten(),
            }),
        }
    }

    fn clock(&self) -> Result<ClockSample> {
        clock(&self.ask(&["lease-clock"], 1)?)
    }

    fn supervisor(&self, storage: &Path) -> Result<SupervisorStatus> {
        let value = self.ask(&["lease-status", &storage.to_string_lossy()], 2)?;
        Ok(SupervisorStatus {
            clock: clock(&value)?,
            state: match value["supervisor"].as_str() {
                Some("held") => SupervisorState::Held,
                Some("free") => SupervisorState::Free,
                Some("absent") => SupervisorState::Absent,
                _ => return Err(unavailable()),
            },
        })
    }

    fn simulator_tree(
        &self,
        storage: &Path,
        device_set: &Path,
        udid: &str,
        probe: TreeProbe,
    ) -> Result<SimulatorTree> {
        let verb = match probe {
            TreeProbe::Observe => "lease-simulator-status",
            TreeProbe::Recover => "lease-simulator-recover",
            TreeProbe::Finish => "lease-simulator-recover-finish",
        };
        // The helper bounds its own process listing at ten seconds.
        let (storage, set) = (storage.to_string_lossy(), device_set.to_string_lossy());
        let value = self.ask(&[verb, &storage, &set, udid], 15)?;
        Ok(SimulatorTree {
            tree: match value["tree"].as_str() {
                Some("absent") => TreeState::Absent,
                Some("present") => TreeState::Present,
                Some("unknown") => TreeState::Unknown,
                _ => return Err(unavailable()),
            },
            observed: value["observed"].as_bool().ok_or_else(unavailable)?,
            recovering: value["recovering"] == true,
        })
    }

    fn command_lines(&self) -> Result<Vec<String>> {
        let command = Command {
            argv: ["/bin/ps", "-axww", "-o", "command="]
                .map(String::from)
                .into(),
            env: BTreeMap::new(),
            input: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let output = bounded(&command, PROCESS_TABLE_LIMIT)
            .ok()
            .filter(|output| output.status == Some(0) && !output.stdout.is_empty())
            .ok_or_else(|| {
                MobileError::new(
                    Code::ObservationUnavailable,
                    "The process list is unavailable.",
                )
            })?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect())
    }

    fn process_absent(&self, pid: i32) -> bool {
        pid > 1 && absent(pid)
    }

    fn group_absent(&self, pgid: i32) -> bool {
        pgid > 1 && absent(-pgid)
    }

    fn port_pair_available(&self, console: u16) -> bool {
        let listen = |port| TcpListener::bind((Ipv4Addr::LOCALHOST, port));
        let Some(adb) = console.checked_add(1) else {
            return false;
        };
        // Both are held at once, so one listener can never answer for the pair.
        let pair = (listen(console), listen(adb));
        matches!(pair, (Ok(_), Ok(_)))
    }

    fn canary(&self) -> Result<Box<dyn Canary>> {
        let open = || -> std::io::Result<Listener> {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            listener.set_nonblocking(true)?;
            let port = listener.local_addr()?.port();
            let (seen, stop) = (
                Arc::new(AtomicUsize::new(0)),
                Arc::new(AtomicBool::new(false)),
            );
            let (count, stopped) = (seen.clone(), stop.clone());
            let thread = std::thread::Builder::new().spawn(move || {
                while !stopped.load(Ordering::SeqCst) {
                    while listener.accept().is_ok() {
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })?;
            Ok(Listener {
                port,
                seen,
                stop,
                thread: Some(thread),
            })
        };
        match open() {
            Ok(canary) => Ok(Box::new(canary)),
            Err(_) => refuse(
                Code::ObservationUnavailable,
                "The isolation canary could not listen.",
            ),
        }
    }
}

struct Listener {
    port: u16,
    seen: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Canary for Listener {
    fn port(&self) -> u16 {
        self.port
    }

    fn connections(&self) -> usize {
        // A connection made just before this call is still in the listener's queue.
        std::thread::sleep(Duration::from_millis(50));
        self.seen.load(Ordering::SeqCst)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        script: &str,
        input: &str,
        seconds: f64,
    ) -> std::result::Result<CommandOutput, RunFailure> {
        ProcessRunner.run(&Command {
            argv: ["/bin/sh", "-c", script].map(String::from).into(),
            env: BTreeMap::from([("ONLY".into(), "this".into())]),
            input: input.into(),
            timeout: Duration::from_secs_f64(seconds),
        })
    }

    #[test]
    fn a_command_gets_its_input_and_only_its_environment() {
        std::env::var_os("HOME").expect("the test needs an inherited variable");
        let output = run("cat; echo \"$ONLY/$HOME\"; exit 3", "in\n", 10.0).unwrap();
        assert_eq!(output.status, Some(3));
        assert_eq!(output.stdout, b"in\nthis/\n");
        assert_eq!(run("kill -9 $$", "", 10.0).unwrap().status, None);
    }

    #[test]
    fn only_a_command_that_never_started_is_definite() {
        let missing = ProcessRunner.run(&Command {
            argv: vec!["/nonexistent/adb".into()],
            env: BTreeMap::new(),
            input: Vec::new(),
            timeout: Duration::from_secs(1),
        });
        assert_eq!(missing, Err(RunFailure::NotStarted));
        assert_eq!(run("sleep 30", "", 0.2), Err(RunFailure::OutcomeUnknown));
    }

    #[test]
    fn a_timeout_ends_the_whole_process_group() {
        let name = format!("cvm-group-{}", uuid::Uuid::new_v4());
        let script = format!("/bin/sh -c 'sleep 30; : {name}' & wait");
        assert_eq!(run(&script, "", 0.5), Err(RunFailure::OutcomeUnknown));
        let host = NativeHost::new("/nonexistent".into()).unwrap();
        for _ in 0..100 {
            if !host
                .command_lines()
                .unwrap()
                .iter()
                .any(|line| line.contains(&name))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("a grandchild survived its command");
    }

    #[test]
    fn oversized_output_is_not_an_answer() {
        let started = Instant::now();
        assert_eq!(run("yes", "", 60.0), Err(RunFailure::OutcomeUnknown));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_missing_or_silent_helper_answers_nothing() {
        for helper in ["/nonexistent/helper", "/bin/echo", "/usr/bin/false"] {
            let host = NativeHost::new(helper.into()).unwrap();
            let path = Path::new("/nonexistent");
            assert!(host.clock().is_err());
            assert!(host.supervisor(path).is_err());
            assert!(host
                .simulator_tree(path, path, "u", TreeProbe::Observe)
                .is_err());
            let launch = host.supervise(path, &serde_json::json!({})).unwrap_err();
            assert_ne!(launch.exit, Some(SUPERVISOR_REFUSED));
        }
        assert!(NativeHost::new("helper".into()).is_err());
    }

    #[test]
    fn absence_is_positive() {
        let host = NativeHost::new("/nonexistent".into()).unwrap();
        assert!(!host.process_absent(std::process::id() as i32));
        assert!(!host.group_absent(unsafe { libc::getpgrp() }));
        for nonsense in [1, 0, -1] {
            assert!(!host.process_absent(nonsense));
            assert!(!host.group_absent(nonsense));
        }
        let mut child = std::process::Command::new("/usr/bin/true")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        child.wait().unwrap();
        assert!(host.process_absent(pid) && host.group_absent(pid));
    }

    #[test]
    fn a_port_pair_needs_both_ports() {
        let host = NativeHost::new("/nonexistent".into()).unwrap();
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(!host.port_pair_available(port));
        assert!(!host.port_pair_available(port - 1));
        assert!(!host.port_pair_available(u16::MAX));
    }

    #[test]
    fn the_canary_counts_connections() {
        let host = NativeHost::new("/nonexistent".into()).unwrap();
        let canary = host.canary().unwrap();
        assert_eq!(canary.connections(), 0);
        drop(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, canary.port())).unwrap());
        assert_eq!(canary.connections(), 1);
    }
}
