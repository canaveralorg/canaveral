use crate::{registry::RegistryProject, Execution, Id};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

/// Exact bind-mounted namespace and resolver file supplied by the trusted
/// node executor. Keep both pinned until the replica is stopped and detached.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AttachedNetwork {
    project: Id,
    execution: Execution,
    namespace: String,
    resolver: String,
    gateway: Ipv4Addr,
    boot: uuid::Uuid,
    namespace_identity: (u64, u64),
    resolver_identity: (u64, u64),
}

impl AttachedNetwork {
    pub(crate) fn matches(&self, project: RegistryProject, execution: Execution) -> bool {
        project.organisation == execution.organisation
            && self.project == project.project
            && self.execution == execution
    }

    pub(crate) fn namespace_path(&self) -> &str {
        &self.namespace
    }

    pub(crate) fn resolver_path(&self) -> &str {
        &self.resolver
    }
}

/// Search domains the node executor may write into a resolver file. It writes
/// the `cvl` project zone. A replica attached by the previous release keeps
/// its `cnv` resolver file, which this release still verifies, so the replica
/// keeps running across the upgrade; the project resolver answers both zones
/// for that release. Drop `cnv` in the release after.
#[cfg(any(target_os = "linux", test))]
const RESOLVER_SEARCH: [&str; 2] = ["cvl", "cnv"];

/// The one exact resolver file body the node executor writes for each search
/// domain, and nothing else.
#[cfg(any(target_os = "linux", test))]
fn resolver_body(gateway: Ipv4Addr, actual: &[u8]) -> bool {
    RESOLVER_SEARCH
        .iter()
        .any(|zone| actual == format!("nameserver {gateway}\nsearch {zone}\n").as_bytes())
}

/// Read one byte past the longest accepted body, so a longer file is refused.
#[cfg(any(target_os = "linux", test))]
fn resolver_limit(gateway: Ipv4Addr) -> u64 {
    let longest = RESOLVER_SEARCH
        .iter()
        .map(|zone| zone.len())
        .max()
        .unwrap_or(0);
    (format!("nameserver {gateway}\nsearch \n").len() + longest + 1) as u64
}

#[test]
fn resolver_file_accepts_the_project_zone_and_the_legacy_zone_only() {
    let gateway = Ipv4Addr::new(192, 168, 10, 1);
    assert!(resolver_body(
        gateway,
        b"nameserver 192.168.10.1\nsearch cvl\n"
    ));
    // Written by the previous release before an upgrade.
    assert!(resolver_body(
        gateway,
        b"nameserver 192.168.10.1\nsearch cnv\n"
    ));
    for refused in [
        &b"nameserver 192.168.10.1\nsearch cvl cnv\n"[..],
        b"nameserver 192.168.10.1\nsearch cvl",
        b"nameserver 192.168.10.1\nsearch cvl\n\n",
        b"nameserver 192.168.10.1\nsearch CVL\n",
        b"nameserver 192.168.10.1\nsearch example\n",
        b"nameserver 192.168.10.2\nsearch cvl\n",
        b"nameserver 192.168.10.1\n",
        b"",
    ] {
        assert!(
            !resolver_body(gateway, refused),
            "{}",
            String::from_utf8_lossy(refused)
        );
    }
    // The read limit leaves room for one trailing byte, which the exact
    // comparison then refuses.
    assert_eq!(
        resolver_limit(gateway),
        b"nameserver 192.168.10.1\nsearch cvl\n".len() as u64 + 1
    );
}

#[cfg(test)]
pub(crate) fn fixture_network(project: Id, execution: Execution, inode: u64) -> AttachedNetwork {
    AttachedNetwork {
        project,
        execution,
        namespace: "/run/fixture/namespace".into(),
        resolver: "/run/fixture/resolv.conf".into(),
        gateway: Ipv4Addr::new(192, 168, 1, 1),
        boot: uuid::Uuid::from_u128(1),
        namespace_identity: (2, inode),
        resolver_identity: (3, 4),
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::Error;
    use rustix::fs::{self, Mode, OFlags, ResolveFlags};
    use std::fs::File;
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    impl AttachedNetwork {
        /// Both paths must be visible to the private containerd and its runc.
        /// The executor completes project attachment before requesting Start.
        pub fn open(
            project: RegistryProject,
            execution: Execution,
            namespace: &Path,
            resolver: &Path,
            gateway: Ipv4Addr,
        ) -> Result<Self, Error> {
            if project.organisation != execution.organisation || !gateway.is_private() {
                return Err(Error::PrivateDirectory);
            }
            let (namespace, resolver) = (pathname(namespace)?, pathname(resolver)?);
            let (namespace_file, resolver_file) = files(&namespace, &resolver, gateway)?;
            Ok(Self {
                project: project.project,
                execution,
                namespace,
                resolver,
                gateway,
                boot: boot()?,
                namespace_identity: identity(&namespace_file)?,
                resolver_identity: identity(&resolver_file)?,
            })
        }

        pub(crate) fn verify(&self) -> Result<(File, File), Error> {
            let (namespace, resolver) = files(&self.namespace, &self.resolver, self.gateway)?;
            if boot()? != self.boot
                || identity(&namespace)? != self.namespace_identity
                || identity(&resolver)? != self.resolver_identity
            {
                return Err(Error::PrivateDirectory);
            }
            Ok((namespace, resolver))
        }

        pub(crate) fn verify_task(&self, pid: u32) -> Result<(), Error> {
            let namespace = std::fs::metadata(format!("/proc/{pid}/ns/net"))?;
            let root = fs::open(
                format!("/proc/{pid}/root"),
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let resolver = task_resolver(&File::from(root))?;
            if (namespace.dev(), namespace.ino()) != self.namespace_identity
                || identity(&resolver)? != self.resolver_identity
            {
                return Err(Error::EngineUnavailable);
            }
            Ok(())
        }
    }

    fn task_resolver(root: &File) -> Result<File, Error> {
        // Absolute symlinks in the image must resolve from the task's
        // root even though this check runs in the supervisor namespace.
        Ok(File::from(fs::openat2(
            root,
            "etc/resolv.conf",
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS,
        )?))
    }

    #[test]
    fn resolver_lookup_keeps_absolute_symlinks_under_task_root() {
        let host = tempfile::tempdir().unwrap();
        let task = tempfile::tempdir().unwrap();
        let outside = host.path().join("resolv.conf");
        std::fs::write(&outside, "outside").unwrap();
        std::fs::create_dir(task.path().join("etc")).unwrap();
        std::os::unix::fs::symlink(&outside, task.path().join("etc/resolv.conf")).unwrap();
        let root = File::open(task.path()).unwrap();
        assert!(task_resolver(&root).is_err());
        let inside = task.path().join(outside.strip_prefix("/").unwrap());
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, "inside").unwrap();
        assert_eq!(
            identity(&task_resolver(&root).unwrap()).unwrap(),
            identity(&File::open(inside).unwrap()).unwrap()
        );
    }

    fn pathname(path: &Path) -> Result<String, Error> {
        path.to_str()
            .filter(|text| text.len() <= 512)
            .map(str::to_owned)
            .ok_or(Error::PrivateDirectory)
    }

    fn boot() -> Result<uuid::Uuid, Error> {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .parse()
            .map_err(|_| Error::EngineUnavailable)
    }

    fn identity(file: &File) -> Result<(u64, u64), Error> {
        let metadata = file.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }

    fn files(namespace: &str, resolver: &str, gateway: Ipv4Addr) -> Result<(File, File), Error> {
        let namespace = open(namespace)?;
        let host = File::open("/proc/self/ns/net")?;
        if fs::fstatfs(&namespace)?.f_type as u32 != 0x6e73_6673
            || identity(&namespace)? == identity(&host)?
        {
            return Err(Error::PrivateDirectory);
        }
        // NS_GET_NSTYPE reads the type of this nsfs descriptor without a buffer.
        extern "C" {
            fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
        }
        use std::os::fd::AsRawFd;
        if unsafe { ioctl(namespace.as_raw_fd(), 0xb703, 0usize) } != 0x4000_0000 {
            return Err(Error::PrivateDirectory);
        }
        let mut resolver = open(resolver)?;
        let metadata = resolver.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != 0
            || metadata.mode() & 0o777 != 0o444
            || metadata.nlink() != 1
        {
            return Err(Error::PrivateDirectory);
        }
        let mut actual = Vec::new();
        (&mut resolver)
            .take(resolver_limit(gateway))
            .read_to_end(&mut actual)?;
        if !resolver_body(gateway, &actual) {
            return Err(Error::PrivateDirectory);
        }
        Ok((namespace, resolver))
    }

    fn open(path: &str) -> Result<File, Error> {
        let path = Path::new(path);
        if !path.is_absolute() || path.canonicalize()? != path {
            return Err(Error::PrivateDirectory);
        }
        for directory in path.ancestors().skip(1) {
            let attributes = std::fs::symlink_metadata(directory)?;
            let mode = attributes.mode();
            if !attributes.is_dir()
                || attributes.uid() != 0
                || (mode & 0o022 != 0 && mode & 0o1000 == 0)
            {
                return Err(Error::PrivateDirectory);
            }
        }
        let parent = path.parent().ok_or(Error::PrivateDirectory)?;
        if std::fs::metadata(parent)?.mode() & 0o7777 != 0o700 {
            return Err(Error::PrivateDirectory);
        }
        Ok(File::from(fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    }
}
