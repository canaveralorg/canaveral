//! The agent as PID 1 of a directly booted Linux guest.
//!
//! The boot bundle's bootstrap mounts the read-only root filesystem and the
//! launch medium and then executes the agent as PID 1 without arguments.
//! PID 1 mounts the kernel filesystems, reads the launch from the medium,
//! formats and mounts the one blank disk the launch names as the workspace,
//! and starts the agent again as the unprivileged workload user, listening
//! on AF_VSOCK. It serves no capability itself: it stays root only to reap
//! orphans and to fence the guest once that agent ends.
//!
//! Any refusal ends PID 1, which the kernel turns into a panic. There is no
//! retry and no way to reuse a disk that holds data: a boot attempt is
//! consumed, and the node launches a new one.
//!
//! The decisions below are portable and tested everywhere. The system calls
//! around them are in `linux`.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::run;

use canaveral_agent_protocol::boot::{valid_serial, Result, LAUNCH_DIRECTORY, MIN_WORKSPACE_BYTES};
use rustix::process::{Pid, WaitOptions, WaitStatus};
use std::io::{Read, Seek, SeekFrom};
use std::process::{Command, Stdio};

const MIB: u64 = 1024 * 1024;
const MKFS: &str = "/usr/sbin/mkfs.ext4";

/// The `major:minor` device of the launch medium. The medium must be a
/// read-only EROFS filesystem of its own, so a directory baked into the
/// root filesystem never passes for one.
fn launch_mount(mountinfo: &str) -> Result<String> {
    let mounts: Vec<(Vec<&str>, Vec<&str>)> = mountinfo
        .lines()
        .filter_map(|line| line.split_once(" - "))
        .map(|(mount, filesystem)| {
            (
                mount.split_whitespace().collect(),
                filesystem.split_whitespace().collect(),
            )
        })
        .collect();
    let at = |path: &str| {
        mounts
            .iter()
            .find(|(mount, _)| mount.get(4) == Some(&path))
            .filter(|(mount, filesystem)| mount.len() >= 6 && filesystem.len() >= 3)
    };
    let (root, _) = at("/").ok_or("missing root mount")?;
    let (mount, filesystem) = at(LAUNCH_DIRECTORY).ok_or("separate launch mount required")?;
    let has = |options: &str, wanted: &str| options.split(',').any(|option| option == wanted);
    if mount[2] == root[2]
        || mount[3] != "/"
        || filesystem[0] != "erofs"
        || !["ro", "nosuid", "nodev", "noexec"]
            .iter()
            .all(|option| has(mount[5], option))
        || !has(filesystem[2], "ro")
    {
        return Err("invalid launch mount".into());
    }
    Ok(mount[2].to_owned())
}

/// What the kernel reports about a block device with the workspace's
/// serial, never inferred from the order of device names.
struct Candidate {
    serial: String,
    bytes: u64,
    partitioned: bool,
    /// Another block device, such as a device mapper target, uses it.
    held: bool,
    mounted: bool,
}

/// The index of the only device with the workspace's serial. A second
/// match, or anything unexpected about the only one, refuses the boot.
fn discover(candidates: &[Candidate], serial: &str, bytes: u64) -> Result<usize> {
    if !valid_serial(serial) || bytes < MIN_WORKSPACE_BYTES || !bytes.is_multiple_of(4096) {
        return Err("invalid workspace identity".into());
    }
    let mut matches = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.serial == serial);
    let (index, candidate) = matches.next().ok_or("workspace device missing")?;
    if matches.next().is_some()
        || candidate.bytes != bytes
        || candidate.partitioned
        || candidate.held
        || candidate.mounted
    {
        return Err("workspace device is ambiguous or unsafe".into());
    }
    Ok(index)
}

/// Refuse a disk with bytes where partition tables and filesystems put their
/// signatures: the first and last MiB, and the btrfs mirrors. This reads at
/// most 2 MiB and 8 KiB whatever the size, so it does not prove the disk
/// empty. The host does that by creating the disk itself; see
/// [`canaveral_agent_protocol::boot::Workspace`].
fn require_blank(disk: &mut (impl Read + Seek), bytes: u64) -> Result<()> {
    if bytes < 2 * MIB {
        return Err("workspace too small for signature scan".into());
    }
    let mut regions = vec![(0, MIB), (bytes - MIB, MIB)];
    for mirror in [64 * MIB, 256 * 1024 * MIB] {
        if mirror + 4096 <= bytes {
            regions.push((mirror, 4096));
        }
    }
    let mut buffer = [0; 65_536];
    for (offset, mut remaining) in regions {
        disk.seek(SeekFrom::Start(offset))?;
        while remaining != 0 {
            let length = remaining.min(buffer.len() as u64) as usize;
            disk.read_exact(&mut buffer[..length])?;
            if buffer[..length].iter().any(|byte| *byte != 0) {
                return Err("workspace contains existing signatures".into());
            }
            remaining -= length as u64;
        }
    }
    Ok(())
}

/// The one command that writes to the workspace disk. It discards nothing:
/// if the host attached a wrong disk that passed the scan, what mkfs does
/// not overwrite stays recoverable.
fn mkfs(source: &str) -> Command {
    let mut command = Command::new(MKFS);
    command
        .args(["-E", "nodiscard", source])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Wait, through `wait`, until the agent has ended or stopped, and reap
/// every other child meanwhile. Commands run as the agent's user and can stop
/// it with a signal. A stopped agent enforces no limit and cleans up nothing
/// while its sockets stay open, so PID 1 treats it like one that ended.
fn watch(
    agent: Pid,
    mut wait: impl FnMut(WaitOptions) -> rustix::io::Result<Option<(Pid, WaitStatus)>>,
) -> String {
    loop {
        match wait(WaitOptions::UNTRACED) {
            Ok(Some((pid, status))) if pid == agent => {
                return match status.stopping_signal() {
                    Some(signal) => format!("the agent was stopped by signal {signal}"),
                    None => format!("the agent ended: {status:?}"),
                };
            }
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return format!("cannot wait for the agent: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::process::{kill_process, waitpid, Signal};
    use std::io::Cursor;

    #[test]
    fn baked_and_writable_launch_mounts_are_refused() {
        let root = "1 0 253:0 / / ro - erofs /dev/vda ro\n";
        assert!(launch_mount(root).is_err());
        let good = format!(
            "{root}2 1 253:1 / /etc/canaveral ro,nosuid,nodev,noexec - erofs /dev/vdb ro\n"
        );
        assert_eq!(launch_mount(&good).unwrap(), "253:1");
        for bad in [
            good.replace("253:1", "253:0"),
            good.replace("noexec", "exec"),
            good.replace("ro,nosuid", "rw,nosuid"),
            good.replace("/dev/vdb ro", "/dev/vdb rw"),
            good.replace(" - erofs /dev/vdb", " - tmpfs tmpfs"),
            good.replace("253:1 / /etc", "253:1 /subdir /etc"),
            good.replace("/etc/canaveral ro,nosuid,nodev,noexec", "/etc/canaveral"),
            good.replace("1 0 253:0 / / ro", "1 0 253:0 / /other ro"),
        ] {
            assert_ne!(bad, good);
            assert!(launch_mount(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn workspace_needs_one_unused_disk_of_the_exact_size() {
        let serial = "a".repeat(20);
        let candidate = || Candidate {
            serial: "a".repeat(20),
            bytes: MIN_WORKSPACE_BYTES,
            partitioned: false,
            held: false,
            mounted: false,
        };
        let other = || Candidate {
            serial: "b".repeat(20),
            ..candidate()
        };
        let find = |candidates: &[Candidate]| discover(candidates, &serial, MIN_WORKSPACE_BYTES);
        assert_eq!(find(&[other(), candidate()]).unwrap(), 1);
        assert!(find(&[]).is_err());
        assert!(find(&[other()]).is_err());
        assert!(find(&[candidate(), candidate()]).is_err());
        let changes: [fn(&mut Candidate); 4] = [
            |c| c.bytes += 4096,
            |c| c.partitioned = true,
            |c| c.held = true,
            |c| c.mounted = true,
        ];
        for change in changes {
            let mut unsafe_disk = candidate();
            change(&mut unsafe_disk);
            assert!(find(&[unsafe_disk]).is_err());
        }
        assert!(discover(&[candidate()], "short", MIN_WORKSPACE_BYTES).is_err());
    }

    #[test]
    fn formatting_discards_nothing() {
        let command = mkfs("/proc/1/fd/5");
        assert_eq!(command.get_program(), MKFS);
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(arguments, ["-E", "nodiscard", "/proc/1/fd/5"]);
    }

    #[test]
    fn a_stopped_or_ended_agent_ends_the_watch() {
        for (signal, expected) in [(Signal::STOP, "stopped"), (Signal::KILL, "ended")] {
            let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
            let agent = Pid::from_child(&child);
            let (report, seen) = std::sync::mpsc::channel();
            // Wait for this child only: other tests have children too.
            let watcher = std::thread::spawn(move || {
                report.send(watch(agent, |options| waitpid(Some(agent), options)))
            });
            kill_process(agent, signal).unwrap();
            let seen = seen.recv_timeout(std::time::Duration::from_secs(10));
            // Also ends a watch that missed the stop. A child it saw end is
            // already reaped, and its number may belong to another process.
            if !matches!(&seen, Ok(seen) if seen.contains("ended")) {
                let _ = child.kill();
            }
            watcher.join().unwrap().ok();
            let _ = child.wait();
            let seen = seen.expect("the watch notices");
            assert!(seen.contains(expected), "{seen}");
        }
    }

    #[test]
    fn only_a_blank_disk_passes_the_bounded_scan() {
        let size = 65 * MIB as usize;
        let mut disk = vec![0; size];
        for offset in [
            0,
            510,
            1080,
            65_536,
            64 * MIB as usize + 64,
            size - MIB as usize,
            size - 1,
        ] {
            disk[offset] = 1;
            assert!(
                require_blank(&mut Cursor::new(&disk), size as u64).is_err(),
                "{offset}"
            );
            disk[offset] = 0;
        }
        assert!(require_blank(&mut Cursor::new(&disk), size as u64).is_ok());
        assert!(require_blank(&mut Cursor::new(&disk[..4096]), size as u64).is_err());

        #[derive(Default)]
        struct Huge(u64);
        impl Seek for Huge {
            fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
                Ok(0)
            }
        }
        impl Read for Huge {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                buffer.fill(0);
                self.0 += buffer.len() as u64;
                Ok(buffer.len())
            }
        }
        let mut disk = Huge::default();
        require_blank(&mut disk, 1024 * 1024 * MIB).unwrap();
        assert_eq!(disk.0, 2 * MIB + 8192);
    }
}
