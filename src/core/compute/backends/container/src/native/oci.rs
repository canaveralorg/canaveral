use crate::attached_volumes::{self, DirectoryMount};
use crate::{AttachedNetwork, ContainerSpec, Error};
use serde_json::json;

#[cfg(target_os = "linux")]
pub(crate) const SPEC_TYPE: &str = "types.containerd.io/opencontainers/runtime-spec/1/Spec";
pub(super) const OWNER: &str = "canaveral.execution";
const CLONE_NAMESPACE_MASK: u64 = 0x7e02_0080;
const LINUX_ENOSYS: u32 = 38;

// Moby default allows these x86-64 ABI entries. Each row names the
// unfiltered equivalent already in our common allowlist.
// Compare Linux's syscall_64.tbl with the ARM64 asm-generic ABI when updating.
const X86_ALIASES: &[(&str, &str)] = &[
    ("access", "faccessat"),
    ("creat", "openat"),
    ("dup2", "dup3"),
    ("epoll_create", "epoll_create1"),
    ("epoll_wait", "epoll_pwait"),
    ("eventfd", "eventfd2"),
    ("getdents", "getdents64"),
    ("getpgrp", "getpgid"),
    ("lstat", "newfstatat"),
    ("mkdir", "mkdirat"),
    ("open", "openat"),
    ("pause", "rt_sigsuspend"),
    ("pipe", "pipe2"),
    ("poll", "ppoll"),
    ("readlink", "readlinkat"),
    ("rename", "renameat"),
    ("rmdir", "unlinkat"),
    ("select", "pselect6"),
    ("stat", "newfstatat"),
    ("time", "clock_gettime"),
    ("unlink", "unlinkat"),
];

// These argumentless ABI entries use fixed flags in the kernel. Apply the
// same namespace mask as clone before admitting either entry.
const X86_FIXED_CLONES: &[(&str, u64)] = &[
    ("fork", 0x11),    // SIGCHLD
    ("vfork", 0x4111), // CLONE_VFORK | CLONE_VM | SIGCHLD
];

pub(super) fn spec(
    member: &ContainerSpec,
    cgroup: &str,
    owner: &str,
    network: Option<&AttachedNetwork>,
    directories: &[DirectoryMount<'_>],
) -> Result<Vec<u8>, Error> {
    render(
        member,
        cgroup,
        owner,
        network,
        directories,
        std::env::consts::ARCH,
    )
}

#[cfg(test)]
fn matches_spec(
    member: &ContainerSpec,
    cgroup: &str,
    owner: &str,
    network: Option<&AttachedNetwork>,
    directories: &[DirectoryMount<'_>],
    actual: &[u8],
    architecture: &str,
) -> Result<bool, Error> {
    Ok(actual == render(member, cgroup, owner, network, directories, architecture)?)
}

fn render(
    member: &ContainerSpec,
    cgroup: &str,
    owner: &str,
    network: Option<&AttachedNetwork>,
    directories: &[DirectoryMount<'_>],
    arch: &str,
) -> Result<Vec<u8>, Error> {
    if !attached_volumes::matches(member, directories) {
        return Err(Error::PrivateDirectory);
    }
    let annotation = if network.is_some() {
        "attached-project"
    } else {
        "isolated-placeholder"
    };
    let architecture = match arch {
        "x86_64" => "SCMP_ARCH_X86_64",
        "aarch64" => "SCMP_ARCH_AARCH64",
        _ => return Err(Error::EngineUnavailable),
    };
    let environment: Vec<_> = member
        .environment
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    // Moby's Apache-2.0 default is a compatibility reference. This list is a
    // deliberately smaller independent allowlist. See the crate contract.
    // Allow ordinary application I/O, memory, process and thread operations.
    // Administrative interfaces (including namespace changes, mounting, BPF,
    // ptrace, keyrings and kernel modules) are denied by default.
    let mut syscalls = vec![
        "access",
        "arch_prctl",
        "bind",
        "brk",
        "capget",
        "chdir",
        "clock_gettime",
        "clock_nanosleep",
        "close",
        "close_range",
        "connect",
        "dup",
        "dup2",
        "dup3",
        "epoll_create1",
        "epoll_ctl",
        "epoll_pwait",
        "epoll_pwait2",
        "epoll_wait",
        "eventfd2",
        "execve",
        "execveat",
        "exit",
        "exit_group",
        "faccessat",
        "faccessat2",
        "fcntl",
        "fstat",
        "fstatfs",
        "futex",
        "getcwd",
        "getdents64",
        "getegid",
        "geteuid",
        "getgid",
        "getgroups",
        "getpeername",
        "getpgid",
        "getpid",
        "getppid",
        "getrandom",
        "getrlimit",
        "getrusage",
        "getsockname",
        "getsockopt",
        "gettid",
        "gettimeofday",
        "getuid",
        "ioctl",
        "kill",
        "listen",
        "lseek",
        "madvise",
        "membarrier",
        "mmap",
        "mprotect",
        "mremap",
        "munmap",
        "nanosleep",
        "newfstatat",
        "openat",
        "pipe2",
        "poll",
        "ppoll",
        "pread64",
        "preadv",
        "prlimit64",
        "pselect6",
        "pwrite64",
        "pwritev",
        "read",
        "readlink",
        "readlinkat",
        "readv",
        "recvfrom",
        "recvmmsg",
        "recvmsg",
        "restart_syscall",
        "rseq",
        "rt_sigaction",
        "rt_sigpending",
        "rt_sigprocmask",
        "rt_sigreturn",
        "rt_sigsuspend",
        "rt_sigtimedwait",
        "sched_getaffinity",
        "sched_yield",
        "select",
        // Transfer between already-open readable and writable descriptors.
        "sendfile",
        "sendmmsg",
        "sendmsg",
        "sendto",
        "set_robust_list",
        "set_tid_address",
        "setpgid",
        "setsid",
        "setsockopt",
        "shutdown",
        "sigaltstack",
        "stat",
        "statfs",
        "statx",
        "sysinfo",
        "tgkill",
        "umask",
        "uname",
        "wait4",
        "waitid",
        "write",
        "writev",
        "accept",
        "accept4",
        "fallocate",
        "fdatasync",
        "ftruncate",
        "fsync",
        "mkdir",
        "mkdirat",
        "renameat",
        "renameat2",
        "rmdir",
        "sched_setaffinity",
        "unlink",
        "unlinkat",
    ];
    // Keep the historical ordering for exact OCI ownership checks. Names
    // without an ARM64 syscall number have no effect on that architecture.
    if arch == "x86_64" {
        let aliases: Vec<_> = X86_ALIASES
            .iter()
            .filter(|(legacy, modern)| syscalls.contains(modern) && !syscalls.contains(legacy))
            .map(|&(legacy, _)| legacy)
            .collect();
        syscalls.extend(aliases);
        syscalls.extend(
            X86_FIXED_CLONES.iter().filter_map(|&(legacy, flags)| {
                (flags & CLONE_NAMESPACE_MASK == 0).then_some(legacy)
            }),
        );
    }
    let namespaces: Vec<_> = ["pid", "network", "ipc", "uts", "mount", "cgroup"]
        .into_iter()
        .map(|kind| match network {
            Some(network) if kind == "network" => {
                json!({"type":kind, "path":network.namespace_path()})
            }
            _ => json!({"type":kind}),
        })
        .collect();
    let mut mounts = vec![
        json!({"destination":"/proc","type":"proc","source":"proc","options":["nosuid","noexec","nodev"]}),
        json!({"destination":"/dev","type":"tmpfs","source":"tmpfs","options":["nosuid","noexec","mode=755","size=65536k"]}),
        json!({"destination":"/tmp","type":"tmpfs","source":"tmpfs","options":["nosuid","noexec","nodev","mode=1777","size=65536k"]}),
    ];
    if let Some(network) = network {
        mounts.push(json!({
            "destination":"/etc/resolv.conf",
            "type":"bind",
            "source":network.resolver_path(),
            "options":["bind","ro","nosuid","nodev","noexec"]
        }));
    }
    for directory in directories {
        let access = if directory.mount.read_only {
            "ro"
        } else {
            "rw"
        };
        mounts.push(json!({
            "destination":directory.mount.destination,
            "type":"bind",
            "source":directory.source,
            "options":["bind",access,"nosuid","nodev","noexec"]
        }));
    }
    let mut value = json!({
        "ociVersion": "1.1.0",
        "process": {
            "terminal": false, "user": {"uid": 65534, "gid": 65534},
            "args": member.command, "env": environment, "cwd": "/",
            "noNewPrivileges": true, "oomScoreAdj": 1000,
            "rlimits": [
                {"type":"RLIMIT_CORE","hard":0,"soft":0},
                {"type":"RLIMIT_NOFILE","hard":1024,"soft":1024}
            ],
            "capabilities": {"bounding":[],"effective":[],"inheritable":[],"permitted":[],"ambient":[]}
        },
        "root": {"path":"rootfs", "readonly":true},
        "hostname": "container",
        "mounts": mounts,
        "linux": {
            "namespaces": namespaces,
            "cgroupsPath": cgroup,
            "resources": {
                "devices": [{"allow":false,"access":"rwm"}],
                "cpu":{"quota":u64::from(member.limits.cpu_millis)*100,"period":100000},
                "memory":{"limit":member.limits.memory_bytes,"swap":member.limits.memory_bytes},
                "pids":{"limit":member.limits.processes}
            },
            "maskedPaths":["/proc/acpi","/proc/kcore","/proc/keys","/proc/latency_stats","/proc/timer_list","/proc/scsi","/proc/sched_debug","/proc/timer_stats","/proc/interrupts","/proc/uptime","/sys/firmware"],
            "readonlyPaths":["/proc/asound","/proc/bus","/proc/fs","/proc/irq","/proc/sys","/proc/sysrq-trigger"],
            "seccomp": {
                "defaultAction":"SCMP_ACT_ERRNO",
                "architectures":[architecture],
                "syscalls":[
                    {"names":syscalls,"action":"SCMP_ACT_ALLOW"},
                    {"names":["clone"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":CLONE_NAMESPACE_MASK,"valueTwo":0,"op":"SCMP_CMP_MASKED_EQ"}]},
                    {"names":["clone3"],"action":"SCMP_ACT_ERRNO","errnoRet":LINUX_ENOSYS},
                    {"names":["socket","socketpair"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":1,"op":"SCMP_CMP_EQ"}]},
                    {"names":["socket"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":2,"op":"SCMP_CMP_EQ"}]},
                    {"names":["socket"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":10,"op":"SCMP_CMP_EQ"}]},
                    {"names":["prctl"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":15,"op":"SCMP_CMP_EQ"}]},
                    {"names":["prctl"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":16,"op":"SCMP_CMP_EQ"}]},
                    {"names":["prctl"],"action":"SCMP_ACT_ALLOW",
                     "args":[{"index":0,"value":39,"op":"SCMP_CMP_EQ"}]}
                ]
            }
        },
        "annotations": {OWNER: owner, "canaveral.network": annotation}
    });
    // The directory pilot has only its own loopback interface. The .NET
    // network-change listener and libc getifaddrs use NETLINK_ROUTE. Allow
    // those two socket forms only in an isolated lab namespace, never on a
    // project network. No administrative capability is added.
    #[cfg(any(test, feature = "native-fixture"))]
    if network.is_none() && !directories.is_empty() {
        let rules = value["linux"]["seccomp"]["syscalls"]
            .as_array_mut()
            .unwrap();
        // A .NET File.Copy backup restores mode and timestamps on the
        // new file. The root and read-only mounts stay immutable.
        rules.push(json!({"names":["utimensat","fchmod"],"action":"SCMP_ACT_ALLOW"}));
        for kind in [3, 3 | 0x80000] {
            // SOCK_RAW, optionally SOCK_CLOEXEC
            rules.push(json!({"names":["socket"],"action":"SCMP_ACT_ALLOW",
                "args":[
                    {"index":0,"value":16,"op":"SCMP_CMP_EQ"},
                    {"index":1,"value":kind,"op":"SCMP_CMP_EQ"},
                    {"index":2,"value":0,"op":"SCMP_CMP_EQ"}
                ]
            }));
        }
    }
    // Libc can retry newer syscalls such as pwritev2 through allowed older
    // interfaces when the kernel reports ENOSYS.
    value["linux"]["seccomp"]["defaultErrnoRet"] = json!(LINUX_ENOSYS);
    serde_json::to_vec(&value).map_err(|_| Error::EngineUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;
    use serde_json::Value;

    fn member() -> ContainerSpec {
        ContainerSpec {
            name: "fixture".to_owned().try_into().unwrap(),
            image: format!("registry.example/test@sha256:{}", "a".repeat(64))
                .try_into()
                .unwrap(),
            command: vec!["/bin/process".into(), "fixture".into()],
            environment: [("LANG".into(), "C".into())].into(),
            limits: Limits {
                cpu_millis: 500,
                memory_bytes: 32 << 20,
                processes: 32,
            },
            volumes: Vec::new(),
            ports: Vec::new(),
            secrets: Vec::new(),
        }
    }

    fn actual(member: &ContainerSpec) -> Value {
        serde_json::from_slice(
            &spec(
                member,
                "/canaveral-fixture/r-fixture/member",
                "execution-fixture",
                None,
                &[],
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn oci_directory_binds_require_exact_mounts_and_keep_the_sandbox() {
        use crate::{AttachmentId, Id, SecretId, SecretReference, VolumeMount};
        let id = |id| Id::try_from(uuid::Uuid::from_u128(id)).unwrap();
        let mounted = |id_number, destination: &str, read_only| VolumeMount {
            attachment: AttachmentId(id(id_number)),
            destination: destination.into(),
            read_only,
        };
        let mut member = member();
        member.volumes = vec![mounted(1, "/config", false), mounted(2, "/media", true)];
        let directories = [
            DirectoryMount {
                mount: &member.volumes[0],
                source: "/run/pilot/config",
            },
            DirectoryMount {
                mount: &member.volumes[1],
                source: "/run/pilot/media",
            },
        ];
        let cgroup = "/canaveral-fixture/r-fixture/member";
        let owner = "execution-fixture";
        let actual = spec(&member, cgroup, owner, None, &directories).unwrap();
        let doc: Value = serde_json::from_slice(&actual).unwrap();
        let original = actual_for(std::env::consts::ARCH);
        assert_eq!(doc["root"], original["root"]);
        assert_eq!(
            doc["process"]["capabilities"],
            original["process"]["capabilities"]
        );
        let mut policy = doc["linux"].clone();
        let rules = policy["seccomp"]["syscalls"].as_array_mut().unwrap();
        for kind in [0x80003, 3] {
            assert_eq!(
                rules.pop().unwrap(),
                json!({
                    "names":["socket"], "action":"SCMP_ACT_ALLOW","args":[
                        {"index":0,"value":16,"op":"SCMP_CMP_EQ"},
                        {"index":1,"value":kind,"op":"SCMP_CMP_EQ"},
                        {"index":2,"value":0,"op":"SCMP_CMP_EQ"}
                    ]
                })
            );
        }
        assert_eq!(
            rules.pop().unwrap(),
            json!({"names":["utimensat","fchmod"],"action":"SCMP_ACT_ALLOW"})
        );
        assert_eq!(policy, original["linux"]);
        let network = crate::attached_network::fixture_network(
            id(1),
            crate::Execution {
                organisation: id(2),
                workload: id(3),
                generation: std::num::NonZeroU64::MIN,
                slot: 0,
                node_incarnation: std::num::NonZeroU64::MIN,
                permit: id(4),
            },
            1,
        );
        let attached: Value = serde_json::from_slice(
            &spec(&member, cgroup, owner, Some(&network), &directories).unwrap(),
        )
        .unwrap();
        assert_eq!(attached["linux"]["seccomp"], original["linux"]["seccomp"]);
        for (index, (destination, source, access)) in [
            ("/config", "/run/pilot/config", "rw"),
            ("/media", "/run/pilot/media", "ro"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                doc["mounts"][index + 3],
                json!({
                    "destination": destination, "source": source, "type": "bind",
                    "options": ["bind", access, "nosuid", "nodev", "noexec"]
                })
            );
        }
        let compares = |bindings: &[DirectoryMount<'_>], bytes: &[u8]| {
            matches_spec(
                &member,
                cgroup,
                owner,
                None,
                bindings,
                bytes,
                std::env::consts::ARCH,
            )
        };
        assert!(compares(&directories, &actual).unwrap());
        assert!(compares(&directories[..1], &actual).is_err());
        let mut changed = doc;
        changed["mounts"][3]["source"] = json!("/run/pilot/replacement");
        assert!(!compares(&directories, &serde_json::to_vec(&changed).unwrap()).unwrap());
        changed["mounts"][3]["source"] = json!("/run/pilot/config");
        changed["mounts"][3]["options"][0] = json!("rbind");
        assert!(!compares(&directories, &serde_json::to_vec(&changed).unwrap()).unwrap());

        let mut invalid = member.clone();
        invalid.secrets.push(SecretReference {
            secret: SecretId(id(3)),
            destination: "/secret".into(),
        });
        assert!(spec(&invalid, cgroup, owner, None, &directories).is_err());
        invalid.secrets.clear();
        invalid.volumes.clear();
        assert!(spec(&invalid, cgroup, owner, None, &directories).is_err());

        for mount in [
            mounted(3, "/config", true),
            mounted(1, "/media", true),
            mounted(3, "/etc", true),
            mounted(3, "/config/subdir", true),
        ] {
            invalid.volumes = vec![member.volumes[0].clone(), mount];
            let bindings = [
                DirectoryMount {
                    mount: &invalid.volumes[0],
                    source: "/run/pilot/config",
                },
                DirectoryMount {
                    mount: &invalid.volumes[1],
                    source: "/run/pilot/media",
                },
            ];
            assert!(spec(&invalid, cgroup, owner, None, &bindings).is_err());
        }
    }

    #[test]
    fn oci_golden() {
        let expected: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/oci.json")).unwrap();
        assert_eq!(actual_for("x86_64"), expected);
        let mut arm_expected = expected;
        arm_expected["linux"]["seccomp"]["architectures"] = json!(["SCMP_ARCH_AARCH64"]);
        let arm_syscalls = arm_expected["linux"]["seccomp"]["syscalls"][0]["names"]
            .as_array_mut()
            .unwrap();
        let last_common = arm_syscalls
            .iter()
            .position(|name| name == "unlinkat")
            .unwrap();
        arm_syscalls.truncate(last_common + 1);
        assert_eq!(actual_for("aarch64"), arm_expected);
        assert_eq!(actual(&member()), actual_for(std::env::consts::ARCH));
    }

    fn actual_for(arch: &str) -> Value {
        serde_json::from_slice(
            &render(
                &member(),
                "/canaveral-fixture/r-fixture/member",
                "execution-fixture",
                None,
                &[],
                arch,
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn attached_project_uses_exact_namespace_and_read_only_stub() {
        use crate::{Execution, Id};
        let id = |id| Id::try_from(uuid::Uuid::from_u128(id)).unwrap();
        let execution = Execution {
            organisation: id(1),
            workload: id(2),
            generation: std::num::NonZeroU64::MIN,
            slot: 0,
            node_incarnation: std::num::NonZeroU64::MIN,
            permit: id(3),
        };
        let network = crate::attached_network::fixture_network(id(4), execution, 5);
        let member = member();
        let cgroup = "/canaveral-fixture/r-fixture/member";
        let owner = "execution-fixture";
        let attached = spec(&member, cgroup, owner, Some(&network), &[]).unwrap();
        let document: Value = serde_json::from_slice(&attached).unwrap();
        assert_eq!(
            document["annotations"]["canaveral.network"],
            "attached-project"
        );
        let namespaces = document["linux"]["namespaces"].as_array().unwrap();
        assert!(namespaces.contains(&json!({
            "type":"network", "path":"/run/fixture/namespace"
        })));
        assert!(!namespaces.contains(&json!({"type":"network"})));
        assert!(document["mounts"].as_array().unwrap().contains(&json!({
            "destination":"/etc/resolv.conf",
            "type":"bind",
            "source":"/run/fixture/resolv.conf",
            "options":["bind","ro","nosuid","nodev","noexec"]
        })));
        assert!(!matches_spec(
            &member,
            cgroup,
            owner,
            None,
            &[],
            &attached,
            std::env::consts::ARCH,
        )
        .unwrap());
    }

    #[test]
    fn x86_fork_uses_current_profile() {
        let member = member();
        let cgroup = "/canaveral-fixture/r-fixture/member";
        let owner = "execution-fixture";
        let current = render(&member, cgroup, owner, None, &[], "x86_64").unwrap();
        assert!(matches_spec(&member, cgroup, owner, None, &[], &current, "x86_64").unwrap());
        assert!(!matches_spec(&member, cgroup, "foreign", None, &[], &current, "x86_64").unwrap());
        let x86 = actual_for("x86_64");
        let arm = actual_for("aarch64");
        for (profile, allow_fork) in [(x86, true), (arm, false)] {
            let rules = profile["linux"]["seccomp"]["syscalls"].as_array().unwrap();
            assert_eq!(
                rules.iter().any(|rule| rule["action"] == "SCMP_ACT_ALLOW"
                    && rule["names"].as_array().unwrap().contains(&json!("fork"))),
                allow_fork
            );
            assert!(rules.contains(&json!({
                "names":["clone"],"action":"SCMP_ACT_ALLOW",
                "args":[{"index":0,"value":0x7e02_0080_u64,"valueTwo":0,"op":"SCMP_CMP_MASKED_EQ"}]
            })));
            assert!(rules.contains(&json!({
                "names":["clone3"],"action":"SCMP_ACT_ERRNO","errnoRet":38
            })));
        }
    }

    #[test]
    fn x86_aliases_follow_the_unfiltered_generic_allowlist() {
        fn unfiltered(profile: &Value, name: &str) -> bool {
            profile["linux"]["seccomp"]["syscalls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| {
                    rule["action"] == "SCMP_ACT_ALLOW"
                        && rule["args"].is_null()
                        && rule["names"].as_array().unwrap().contains(&json!(name))
                })
        }

        let arm = actual_for("aarch64");
        let x86 = actual_for("x86_64");
        for &(legacy, modern) in X86_ALIASES {
            assert_eq!(
                unfiltered(&x86, legacy),
                unfiltered(&arm, modern),
                "{legacy} vs {modern}"
            );
        }
        for &(name, flags) in X86_FIXED_CLONES {
            assert_eq!(
                unfiltered(&x86, name),
                flags & CLONE_NAMESPACE_MASK == 0,
                "{name}"
            );
            assert!(!unfiltered(&arm, name), "{name}");
        }
        for name in [
            "alarm",
            "chmod",
            "chown",
            "futimesat",
            "inotify_init",
            "ioperm",
            "iopl",
            "lchown",
            "link",
            "mknod",
            "modify_ldt",
            "signalfd",
            "symlink",
            "utime",
            "utimes",
        ] {
            assert!(
                !unfiltered(&x86, name),
                "unexpected x86-64 admission of {name}"
            );
        }
    }

    #[test]
    fn seccomp_unlisted_calls_return_enosys() {
        for arch in ["x86_64", "aarch64"] {
            let value = actual_for(arch);
            let seccomp = &value["linux"]["seccomp"];
            assert_eq!(seccomp["defaultAction"], "SCMP_ACT_ERRNO");
            assert_eq!(seccomp["defaultErrnoRet"], 38);
            let rules = seccomp["syscalls"].as_array().unwrap();
            for name in [
                "preadv2",
                "pwritev2",
                "openat2",
                "unshare",
                "mount",
                "setns",
                "init_module",
                "ptrace",
                "add_key",
                "bpf",
                "perf_event_open",
                "clock_settime",
            ] {
                assert!(
                    !rules
                        .iter()
                        .any(|rule| rule["names"].as_array().unwrap().contains(&json!(name))),
                    "{arch}: {name} must use the default denial"
                );
            }
        }
    }

    #[test]
    fn oci_limits_and_syscalls_are_deny_by_default() {
        for processes in [1, 32, 65536] {
            let mut member = member();
            member.limits.processes = processes;
            let value = actual(&member);
            let process = &value["process"];
            assert_eq!(process["noNewPrivileges"], true);
            assert_eq!(process["oomScoreAdj"], 1000);
            assert_eq!(process["user"]["uid"], 65534);
            assert!(process["capabilities"]
                .as_object()
                .unwrap()
                .values()
                .all(|list| list.as_array().unwrap().is_empty()));
            for (name, cap) in [("RLIMIT_CORE", 0), ("RLIMIT_NOFILE", 1024)] {
                assert!(process["rlimits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["type"] == name
                        && entry["soft"] == cap
                        && entry["hard"] == cap));
            }
            assert_eq!(process["rlimits"].as_array().unwrap().len(), 2);
            assert_eq!(value["root"]["readonly"], true);
            assert_eq!(value["linux"]["resources"]["pids"]["limit"], processes);
            assert_eq!(
                value["linux"]["resources"]["memory"]["limit"],
                value["linux"]["resources"]["memory"]["swap"]
            );
            for masked in [
                "/proc/kcore",
                "/proc/sched_debug",
                "/proc/timer_stats",
                "/proc/interrupts",
                "/proc/uptime",
                "/sys/firmware",
            ] {
                assert!(value["linux"]["maskedPaths"]
                    .as_array()
                    .unwrap()
                    .contains(&Value::from(masked)));
            }
            assert_eq!(value["linux"]["seccomp"]["defaultAction"], "SCMP_ACT_ERRNO");
            let allow: Vec<_> = value["linux"]["seccomp"]["syscalls"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|rule| rule["action"] == "SCMP_ACT_ALLOW")
                .collect();
            for forbidden in [
                "unshare",
                "mount",
                "setns",
                "bpf",
                "ptrace",
                "io_uring_setup",
                "mknod",
                "mknodat",
            ] {
                assert!(!allow.iter().any(|rule| rule["names"]
                    .as_array()
                    .unwrap()
                    .contains(&Value::from(forbidden))));
            }
            for (name, wanted) in [
                ("socket", vec![1, 2, 10]),
                ("socketpair", vec![1]),
                ("prctl", vec![15, 16, 39]),
            ] {
                let mut selected = Vec::new();
                for rule in &allow {
                    if rule["names"]
                        .as_array()
                        .unwrap()
                        .contains(&Value::from(name))
                    {
                        let args = rule["args"]
                            .as_array()
                            .expect("sensitive syscall was allowed unconditionally");
                        assert_eq!(args.len(), 1);
                        assert_eq!(args[0]["index"], 0);
                        assert_eq!(args[0]["op"], "SCMP_CMP_EQ");
                        selected.push(args[0]["value"].as_i64().unwrap());
                    }
                }
                assert_eq!(selected, wanted, "{name}");
            }
        }
    }
}
