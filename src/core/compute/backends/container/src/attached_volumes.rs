use crate::{ContainerSpec, VolumeMount};
use std::collections::BTreeSet;

pub(crate) struct DirectoryMount<'a> {
    pub(crate) mount: &'a VolumeMount,
    pub(crate) source: &'a str,
}

fn destination_valid(destination: &str) -> bool {
    let Some(name) = destination.strip_prefix('/') else {
        return false;
    };
    (1..=63).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !matches!(
            name,
            "bin"
                | "boot"
                | "dev"
                | "etc"
                | "home"
                | "lib"
                | "lib32"
                | "lib64"
                | "libx32"
                | "lost-found"
                | "opt"
                | "proc"
                | "root"
                | "run"
                | "sbin"
                | "sys"
                | "tmp"
                | "usr"
                | "var"
        )
}

/// OCI rendering accepts only a complete, exact set in declaration order.
pub(crate) fn matches(member: &ContainerSpec, bindings: &[DirectoryMount<'_>]) -> bool {
    let mut destinations = BTreeSet::new();
    let mut attachments = BTreeSet::new();
    member.secrets.is_empty()
        && member.volumes.len() == bindings.len()
        && member.volumes.iter().zip(bindings).all(|(mount, binding)| {
            mount == binding.mount
                && destination_valid(&mount.destination)
                && destinations.insert(&mount.destination)
                && attachments.insert(mount.attachment.0)
        })
}

#[cfg(any(test, all(target_os = "linux", feature = "native-fixture")))]
fn exact_task_mount(info: &str, mount_id: u64, mount: &VolumeMount) -> bool {
    info.lines().any(|line| {
        let mut fields = line.split_ascii_whitespace();
        fields.next().and_then(|id| id.parse().ok()) == Some(mount_id)
            && fields.nth(3) == Some(mount.destination.as_str())
            && fields.next().is_some_and(|options| {
                let has = |option| options.split(',').any(|value| value == option);
                ["nosuid", "nodev", "noexec"].into_iter().all(has)
                    && has(if mount.read_only { "ro" } else { "rw" })
            })
    })
}

#[cfg(any(test, all(target_os = "linux", feature = "native-fixture")))]
use crate::{registry::RegistryProject, AttachmentId, Error, Execution, Id, MemberName};
#[cfg(any(test, all(target_os = "linux", feature = "native-fixture")))]
use uuid::Uuid;

#[cfg(any(test, all(target_os = "linux", feature = "native-fixture")))]
#[derive(Debug, Eq, PartialEq, serde::Serialize)]
struct Identity {
    boot: Uuid,
    mount: u64,
    device: (u32, u32),
    inode: u64,
    birth: Option<(i64, u32)>,
    // Without proof that both the mount and inode IDs survive reuse,
    // only the live adapter with the original FD can use the binding.
    session: Option<Uuid>,
}

#[cfg(any(test, all(target_os = "linux", feature = "native-fixture")))]
fn attachment(
    root: Uuid,
    project: RegistryProject,
    execution: Execution,
    member: &MemberName,
    source: (&str, &str, bool),
    identity: &Identity,
) -> Result<AttachmentId, Error> {
    use sha2::{Digest, Sha256};

    let bytes = serde_json::to_vec(&(
        "canaveral.directory.v1",
        root,
        project.organisation,
        project.project,
        execution,
        member,
        source,
        identity,
    ))
    .map_err(|_| Error::PrivateDirectory)?;
    let hash = Sha256::digest(bytes);
    let uuid = Uuid::from_bytes(hash[..16].try_into().expect("SHA-256 prefix"));
    Ok(AttachmentId(
        Id::try_from(uuid).map_err(|_| Error::PrivateDirectory)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: u128) -> Id {
        Uuid::from_u128(value).try_into().unwrap()
    }

    #[test]
    fn attachment_identity_changes_with_backing_and_authority() {
        let execution = Execution {
            organisation: id(1),
            workload: id(2),
            generation: std::num::NonZeroU64::MIN,
            slot: 0,
            node_incarnation: std::num::NonZeroU64::MIN,
            permit: id(3),
        };
        let project = RegistryProject {
            organisation: id(1),
            project: id(4),
        };
        let member: MemberName = "pilot".to_owned().try_into().unwrap();
        let root = Uuid::from_u128(10);
        let path = ("/media", "/run/pilot/media", true);
        let mut identity = Identity {
            boot: Uuid::from_u128(100),
            mount: 10,
            device: (1, 2),
            inode: 3,
            birth: None,
            session: None,
        };
        let mint = |identity: &Identity| {
            attachment(root, project, execution, &member, path, identity).unwrap()
        };
        let original = mint(&identity);
        assert_eq!(mint(&identity), original);
        identity.inode += 1;
        assert_ne!(mint(&identity), original);
        identity.inode -= 1;
        identity.mount += 1;
        assert_ne!(mint(&identity), original);
        identity.mount -= 1;
        identity.boot = Uuid::from_u128(101);
        assert_ne!(mint(&identity), original);
        identity.boot = Uuid::from_u128(100);
        identity.session = Some(Uuid::from_u128(200));
        assert_ne!(mint(&identity), original);
        identity.session = None;
        let other = RegistryProject {
            project: id(5),
            ..project
        };
        assert_ne!(
            attachment(root, other, execution, &member, path, &identity).unwrap(),
            original
        );
        let other = Execution {
            permit: id(5),
            ..execution
        };
        assert_ne!(
            attachment(root, project, other, &member, path, &identity).unwrap(),
            original
        );
        let other = "other".to_owned().try_into().unwrap();
        assert_ne!(
            attachment(root, project, execution, &other, path, &identity).unwrap(),
            original
        );
    }

    #[test]
    fn task_mount_must_have_exact_identity_destination_and_flags() {
        let mount = VolumeMount {
            attachment: AttachmentId(Id::try_from(uuid::Uuid::from_u128(1)).unwrap()),
            destination: "/media".into(),
            read_only: true,
        };
        let info = "90 89 0:44 /data /media ro,nosuid,nodev,noexec - nfs server:/data rw";
        assert!(exact_task_mount(info, 90, &mount));
        assert!(!exact_task_mount(info, 91, &mount));
        for replacement in ["/proc", "/media/sub", "/other"] {
            assert!(!exact_task_mount(
                &info.replace("/media", replacement),
                90,
                &mount
            ));
        }
        for flags in [
            "rw,nosuid,nodev,noexec",
            "ro,nodev,noexec",
            "ro,nosuid,nodev",
        ] {
            assert!(!exact_task_mount(
                &info.replace("ro,nosuid,nodev,noexec", flags),
                90,
                &mount
            ));
        }
    }
}

#[cfg(all(target_os = "linux", feature = "native-fixture"))]
pub(crate) use linux::DirectoryBindings;

#[cfg(all(target_os = "linux", feature = "native-fixture"))]
mod linux {
    use super::*;
    use crate::ReplicaSpec;
    use rustix::fd::OwnedFd;
    use rustix::fs::{self, AtFlags, Mode, OFlags, StatVfsMountFlags, StatxAttributes, StatxFlags};
    use std::collections::BTreeMap;
    use std::path::Path;

    const GUEST_UID: u32 = 65534;
    const OPEN_DIRECTORY: OFlags = OFlags::PATH
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    // Linux 6.8 added IDs which are never recycled within a boot.
    const UNIQUE_MOUNT: StatxFlags = StatxFlags::from_bits_retain(0x4000);

    pub(crate) struct DirectoryBindings {
        entries: BTreeMap<Execution, Vec<Binding>>,
        session: Uuid,
    }

    struct Binding {
        project: RegistryProject,
        member: MemberName,
        mount: VolumeMount,
        source: String,
        identity: Identity,
        // Keep the original inode and mount alive for the lifetime of the binding.
        _pin: OwnedFd,
    }

    impl DirectoryBindings {
        pub(crate) fn new() -> Self {
            Self {
                entries: BTreeMap::new(),
                session: Uuid::new_v4(),
            }
        }

        pub(crate) fn bind(
            &mut self,
            (root, project, execution): (Uuid, RegistryProject, Execution),
            member: &MemberName,
            (destination, source, read_only): (&str, &Path, bool),
            recorded: Option<&VolumeMount>,
        ) -> Result<VolumeMount, Error> {
            if !destination_valid(destination) {
                return Err(Error::PrivateDirectory);
            }
            let source = source_path(source)?;
            let (pin, identity) = source_identity(source, read_only, self.session)?;
            let mount = VolumeMount {
                attachment: attachment(
                    root,
                    project,
                    execution,
                    member,
                    (destination, source, read_only),
                    &identity,
                )?,
                destination: destination.into(),
                read_only,
            };
            if recorded.is_some_and(|existing| existing != &mount) {
                return Err(Error::PrivateDirectory);
            }
            if self.entries.get(&execution).is_some_and(|bindings| {
                bindings.iter().any(|binding| {
                    binding.project == project
                        && binding.member == *member
                        && binding.mount == mount
                        && binding.source == source
                        && binding.identity == identity
                })
            }) {
                return Ok(mount);
            }
            let source_path = Path::new(source);
            if self.entries.iter().any(|(other, bindings)| {
                bindings.iter().any(|binding| {
                    let existing = Path::new(&binding.source);
                    let overlaps = source_path.starts_with(existing)
                        || existing.starts_with(source_path)
                        || (binding.identity.device, binding.identity.inode)
                            == (identity.device, identity.inode);
                    (*other == execution
                        && (binding.project != project
                            || (binding.member == *member
                                && binding.mount.destination == destination)
                            || binding.mount.attachment == mount.attachment))
                        || (overlaps
                            && (*other == execution || !read_only || !binding.mount.read_only))
                })
            }) {
                return Err(Error::PrivateDirectory);
            }
            if self.entries.len() >= 1024 && !self.entries.contains_key(&execution) {
                return Err(Error::PrivateDirectory);
            }
            let bindings = self.entries.entry(execution).or_default();
            if bindings.len() >= 16 * 32 {
                return Err(Error::PrivateDirectory);
            }
            bindings.push(Binding {
                project,
                member: member.clone(),
                mount: mount.clone(),
                source: source.into(),
                identity,
                _pin: pin,
            });
            Ok(mount)
        }

        pub(crate) fn remove(&mut self, execution: Execution) -> bool {
            self.entries.remove(&execution).is_some()
        }

        pub(crate) fn admits(
            &self,
            execution: Execution,
            project: Option<RegistryProject>,
            spec: &ReplicaSpec,
        ) -> bool {
            self.entries.get(&execution).is_none_or(|bindings| {
                bindings
                    .iter()
                    .all(|binding| Some(binding.project) == project)
            }) && self.verify(execution, spec).is_ok()
        }

        pub(crate) fn verify(&self, execution: Execution, spec: &ReplicaSpec) -> Result<(), Error> {
            let bindings = self.entries.get(&execution).map_or(&[][..], Vec::as_slice);
            if bindings.len()
                != spec
                    .containers
                    .iter()
                    .map(|member| member.volumes.len())
                    .sum::<usize>()
            {
                return Err(Error::PrivateDirectory);
            }
            for member in &spec.containers {
                self.mounts(execution, member)?;
            }
            Ok(())
        }

        pub(crate) fn mounts<'a>(
            &'a self,
            execution: Execution,
            member: &ContainerSpec,
        ) -> Result<Vec<DirectoryMount<'a>>, Error> {
            let bound: Vec<_> = self
                .entries
                .get(&execution)
                .into_iter()
                .flatten()
                .filter(|binding| binding.member == member.name)
                .collect();
            let mounts: Vec<_> = member
                .volumes
                .iter()
                .filter_map(|mount| {
                    bound
                        .iter()
                        .find(|binding| binding.mount == *mount)
                        .map(|binding| DirectoryMount {
                            mount: &binding.mount,
                            source: &binding.source,
                        })
                })
                .collect();
            if mounts.len() != bound.len() || !matches(member, &mounts) {
                return Err(Error::PrivateDirectory);
            }
            for binding in bound {
                let (_, current) =
                    source_identity(&binding.source, binding.mount.read_only, self.session)?;
                if current != binding.identity {
                    return Err(Error::PrivateDirectory);
                }
            }
            Ok(mounts)
        }

        pub(crate) fn verify_task(
            &self,
            execution: Execution,
            member: &MemberName,
            pid: u32,
        ) -> Result<(), Error> {
            let Some(bindings) = self.entries.get(&execution) else {
                return Err(Error::PrivateDirectory);
            };
            let info = std::fs::read_to_string(format!("/proc/{pid}/mountinfo"))?;
            let root = fs::open(
                format!("/proc/{pid}/root"),
                OPEN_DIRECTORY - OFlags::NOFOLLOW,
                Mode::empty(),
            )?;
            for binding in bindings.iter().filter(|binding| binding.member == *member) {
                let leaf = fs::openat(
                    &root,
                    &binding.mount.destination[1..],
                    OPEN_DIRECTORY,
                    Mode::empty(),
                )?;
                let stat = fs::statx(
                    &leaf,
                    "",
                    AtFlags::EMPTY_PATH,
                    StatxFlags::INO | StatxFlags::MNT_ID,
                )?;
                if stat.stx_mask & (StatxFlags::INO | StatxFlags::MNT_ID).bits()
                    != (StatxFlags::INO | StatxFlags::MNT_ID).bits()
                    || stat.stx_ino != binding.identity.inode
                    || (stat.stx_dev_major, stat.stx_dev_minor) != binding.identity.device
                    || !exact_task_mount(&info, stat.stx_mnt_id, &binding.mount)
                {
                    return Err(Error::PrivateDirectory);
                }
            }
            Ok(())
        }
    }

    fn source_path(source: &Path) -> Result<&str, Error> {
        let path = source.to_str().ok_or(Error::PrivateDirectory)?;
        let components = path.strip_prefix('/').ok_or(Error::PrivateDirectory)?;
        if path.len() > 4096
            || components.split('/').any(|part| {
                part.is_empty() || part == "." || part == ".." || part.chars().any(char::is_control)
            })
        {
            return Err(Error::PrivateDirectory);
        }
        Ok(path)
    }

    fn source_identity(
        source: &str,
        read_only: bool,
        session: Uuid,
    ) -> Result<(OwnedFd, Identity), Error> {
        let mut dir = fs::open("/", OPEN_DIRECTORY, Mode::empty())?;
        let components = source[1..].split('/');
        let mut components = components.peekable();
        while let Some(part) = components.next() {
            let ancestor = fs::fstat(&dir)?;
            if ancestor.st_uid != 0
                || ancestor.st_mode & 0o022 != 0
                || (components.peek().is_none() && ancestor.st_mode & 0o7777 != 0o700)
            {
                return Err(Error::PrivateDirectory);
            }
            dir = fs::openat(&dir, part, OPEN_DIRECTORY, Mode::empty())?;
        }
        let leaf = fs::fstat(&dir)?;
        if leaf.st_nlink == 0
            || (!read_only
                && (leaf.st_uid != GUEST_UID
                    || fs::fstatvfs(&dir)?
                        .f_flag
                        .contains(StatVfsMountFlags::RDONLY)))
        {
            return Err(Error::PrivateDirectory);
        }
        let mask = StatxFlags::INO | StatxFlags::BTIME;
        let mut info = fs::statx(&dir, "", AtFlags::EMPTY_PATH, mask | UNIQUE_MOUNT)?;
        let unique = info.stx_mask & UNIQUE_MOUNT.bits() != 0;
        if !unique {
            info = fs::statx(&dir, "", AtFlags::EMPTY_PATH, mask | StatxFlags::MNT_ID)?;
        }
        if info.stx_mask & StatxFlags::INO.bits() == 0
            || info.stx_mnt_id == 0
            || (!unique && info.stx_mask & StatxFlags::MNT_ID.bits() == 0)
        {
            return Err(Error::PrivateDirectory);
        }
        let birth = (info.stx_mask & StatxFlags::BTIME.bits() != 0)
            .then_some((info.stx_btime.tv_sec, info.stx_btime.tv_nsec));
        let mount_root = info
            .stx_attributes_mask
            .contains(StatxAttributes::MOUNT_ROOT)
            && info.stx_attributes.contains(StatxAttributes::MOUNT_ROOT);
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let identity = Identity {
            boot: boot.trim().parse().map_err(|_| Error::PrivateDirectory)?,
            mount: info.stx_mnt_id,
            device: (info.stx_dev_major, info.stx_dev_minor),
            inode: info.stx_ino,
            birth,
            session: (!unique || (birth.is_none() && !mount_root)).then_some(session),
        };
        Ok((dir, identity))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn source_path_rejects_noncanonical_paths_and_missing_backing() {
            for source in [
                "relative",
                "/",
                "/run//pilot",
                "/run/../pilot",
                "/run/pilot/",
                "/run/./pilot",
            ] {
                assert!(source_path(Path::new(source)).is_err());
            }
            assert_eq!(
                source_path(Path::new("/run/pilot/config")).unwrap(),
                "/run/pilot/config"
            );
            assert!(source_identity(
                "/run/canaveral-nonexistent-directory/volume",
                true,
                Uuid::nil()
            )
            .is_err());
        }
    }
}
