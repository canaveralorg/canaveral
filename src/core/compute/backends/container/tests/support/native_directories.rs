use super::linux::{ctr, require_started};
use super::native_registry;
use canaveral_container::registry::{ImageProcessRefusal, RegistryProject};
use canaveral_container::*;
use rustix::fs::{chown, Gid, Uid};
use serde_json::json;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const CASE: &str = "containerd_directory_bindings_survive_reopen_and_gate_task_release";
pub const RECOVERY_CASE: &str = "containerd_directory_loss_allows_only_owned_containment";

pub fn run(
    root: &Path,
    project: RegistryProject,
    request: impl Fn(u64) -> Request,
    open: impl Fn() -> Runtime,
    floors: &AuthorityFloors,
) {
    let request = |operation: u64| request(2000 + operation);
    let execution = request(1).execution;
    let member: MemberName = "directories".to_owned().try_into().unwrap();
    let sources = root.join("directory-bindings");
    fs::DirBuilder::new().mode(0o700).create(&sources).unwrap();
    let config = sources.join("config");
    let media = sources.join("media");
    let replacement = sources.join("replacement");
    let saved = sources.join("saved");
    fs::DirBuilder::new().mode(0o700).create(&config).unwrap();
    chown(
        &config,
        Some(Uid::from_raw(65534)),
        Some(Gid::from_raw(65534)),
    )
    .unwrap();
    for path in [&media, &replacement] {
        fs::create_dir(path).unwrap();
        // The guest could create a file here if the bind were writable.
        fs::set_permissions(path, fs::Permissions::from_mode(0o777)).unwrap();
    }

    let bind = |runtime: &mut Runtime, destination, source: &Path, read_only| {
        runtime.bind_directory(project, execution, &member, destination, source, read_only)
    };
    let unrelated = |operation| Request {
        execution: Execution {
            workload: Uuid::from_u128(91).try_into().unwrap(),
            permit: Uuid::from_u128(92).try_into().unwrap(),
            ..execution
        },
        ..request(operation)
    };
    let other = unrelated(3).execution;
    let mut runtime = open();
    runtime
        .bind_directory(project, other, &member, "/config", &config, false)
        .unwrap();
    assert!(matches!(
        bind(&mut runtime, "/config", &config, false),
        Err(Error::PrivateDirectory)
    ));
    assert!(runtime.discard_unused_directory_bindings(other).unwrap());
    assert!(!runtime.discard_unused_directory_bindings(other).unwrap());
    let writable = bind(&mut runtime, "/config", &config, false).unwrap();
    let read_only = bind(&mut runtime, "/media", &media, true).unwrap();
    let volumes = vec![writable.clone(), read_only.clone()];
    let pulled = native_registry::loopback(
        root,
        project,
        Some(json!({
            "Entrypoint": ["/hello"],
            "Cmd": ["directory-probe"],
            "Env": ["HOME=/config"],
            "Volumes": {"/config": {}},
            "Healthcheck": {"Test": ["CMD", "/check"]},
        })),
    );
    assert!(matches!(
        pulled.checked_process(),
        Err(ImageProcessRefusal::Volumes)
    ));
    assert!(matches!(
        pulled.process_for_mounts(&volumes, Some(&["CMD-SHELL", "/check"])),
        Err(ImageProcessRefusal::Healthcheck)
    ));
    let process = pulled
        .process_for_mounts(&volumes, Some(&["CMD", "/check"]))
        .unwrap();
    assert_eq!(process.environment["HOME"], "/config");
    let image = pulled.image_digest().clone();
    let spec = ReplicaSpec {
        containers: vec![ContainerSpec {
            name: member.clone(),
            image: image.clone(),
            command: process.command().unwrap(),
            environment: process.environment,
            limits: Limits {
                cpu_millis: 500,
                memory_bytes: 32 << 20,
                processes: 32,
            },
            ports: Vec::new(),
            volumes,
            secrets: Vec::new(),
        }],
    };
    assert_eq!(
        runtime.create(request(0), spec.clone(), floors).unwrap(),
        Outcome::Refused(Refusal::UnsupportedInput)
    );
    assert_eq!(
        runtime
            .create_with_registry_images(project, request(1), spec.clone(), vec![pulled], floors)
            .unwrap(),
        Outcome::Applied(Effect::Create)
    );
    let owned = ctr(root, &["containers", "list", "--quiet"]);
    assert_eq!(owned.lines().count(), 1);
    drop(runtime);

    let mut runtime = open();
    let replay = |runtime: &mut Runtime, project| {
        runtime
            .create_with_registry_images(project, request(1), spec.clone(), Vec::new(), floors)
            .unwrap()
    };
    assert_eq!(replay(&mut runtime, project), Outcome::Held);
    assert_eq!(runtime.start(request(2), floors).unwrap(), Outcome::Held);
    let wrong_project = RegistryProject {
        project: Uuid::from_u128(99).try_into().unwrap(),
        ..project
    };
    let wrong_member = "other".to_owned().try_into().unwrap();
    for (scope, name, destination, source, read_only) in [
        (wrong_project, &member, "/config", &config, false),
        (project, &wrong_member, "/config", &config, false),
        (project, &member, "/other", &config, false),
        // The same guest-owned backing can otherwise be opened read-only.
        (project, &member, "/config", &config, true),
    ] {
        assert!(matches!(
            runtime.bind_directory(scope, execution, name, destination, source, read_only),
            Err(Error::PrivateDirectory)
        ));
    }
    let original_inode = fs::metadata(&media).unwrap().ino();
    fs::rename(&media, &saved).unwrap();
    fs::rename(&replacement, &media).unwrap();
    assert_ne!(fs::metadata(&media).unwrap().ino(), original_inode);
    assert!(matches!(
        bind(&mut runtime, "/media", &media, true),
        Err(Error::PrivateDirectory)
    ));
    fs::rename(&media, &replacement).unwrap();
    fs::rename(&saved, &media).unwrap();
    assert_eq!(
        bind(&mut runtime, "/media", &media, true).unwrap(),
        read_only
    );
    assert_eq!(replay(&mut runtime, project), Outcome::Held);
    assert_eq!(
        bind(&mut runtime, "/config", &config, false).unwrap(),
        writable
    );
    assert_eq!(replay(&mut runtime, wrong_project), Outcome::Held);
    assert_eq!(
        replay(&mut runtime, project),
        Outcome::Applied(Effect::Create)
    );

    assert!(matches!(
        runtime.discard_unused_directory_bindings(execution),
        Err(Error::PrivateDirectory)
    ));
    assert!(matches!(
        runtime.bind_directory(project, other, &member, "/config", &config, false),
        Err(Error::PrivateDirectory)
    ));
    let shared = runtime
        .bind_directory(project, other, &member, "/media", &media, true)
        .unwrap();
    assert_ne!(shared.attachment, read_only.attachment);
    assert_eq!(
        runtime
            .create_with_registry_images(project, unrelated(1), spec.clone(), Vec::new(), floors)
            .unwrap(),
        Outcome::Refused(Refusal::OperationConflict)
    );
    assert_eq!(
        runtime
            .create_with_registry_images(project, unrelated(3), spec, Vec::new(), floors)
            .unwrap(),
        Outcome::Refused(Refusal::UnsupportedInput)
    );
    assert_eq!(
        runtime.start(unrelated(4), floors).unwrap(),
        Outcome::Refused(Refusal::StaleExecution)
    );
    assert_eq!(ctr(root, &["containers", "list", "--quiet"]), owned);
    assert!(ctr(root, &["tasks", "list", "--quiet"]).is_empty());

    let staged = root.join("directory-mount-substituted");
    fs::write(root.join("substitute-directory-mount"), []).unwrap();
    let start = request(5);
    assert_eq!(
        runtime.start(start, floors).unwrap(),
        Outcome::Failed(Effect::Start)
    );
    assert!(
        staged.is_file(),
        "fixture did not prepare a task with the substitute"
    );
    assert_eq!(fs::metadata(&media).unwrap().ino(), original_inode);
    assert!(ctr(root, &["tasks", "list", "--quiet"]).is_empty());
    assert_eq!(ctr(root, &["containers", "list", "--quiet"]), owned);
    assert!(
        !config.join("ran").exists(),
        "guest code ran before verification"
    );

    drop(runtime);
    let mut runtime = open();
    assert_eq!(
        bind(&mut runtime, "/media", &media, true).unwrap(),
        read_only
    );
    assert_eq!(
        bind(&mut runtime, "/config", &config, false).unwrap(),
        writable
    );
    assert_eq!(
        runtime.start(start, floors).unwrap(),
        Outcome::Failed(Effect::Start)
    );
    require_started(root, runtime.start(request(6), floors));
    check_task_mounts(root, &config, &media);
    assert!(!media.join("forbidden").exists());
    assert_eq!(
        runtime.stop(request(7), floors).unwrap(),
        Outcome::Applied(Effect::Stop)
    );
    assert_eq!(
        runtime.destroy(request(8), floors).unwrap(),
        Outcome::Applied(Effect::Destroy)
    );
    assert_eq!(
        runtime
            .prune_cached_image(request(9), image, floors)
            .unwrap(),
        Outcome::CachePruned
    );
    assert!(ctr(root, &["containers", "list", "--quiet"]).is_empty());
    assert!(ctr(root, &["tasks", "list", "--quiet"]).is_empty());
    fs::remove_dir_all(sources).unwrap();
    fs::remove_file(staged).unwrap();
    println!("{CASE} passed");
}

pub fn recover(
    root: &Path,
    project: RegistryProject,
    request: impl Fn(u64) -> Request,
    open: impl Fn() -> Runtime,
    floors: &AuthorityFloors,
) {
    let request = |operation: u64| request(2100 + operation);
    let execution = request(1).execution;
    let member = "directory-recovery".to_owned().try_into().unwrap();
    let sources = root.join("directory-recovery");
    fs::DirBuilder::new().mode(0o700).create(&sources).unwrap();
    let source = sources.join("data");
    fs::create_dir(&source).unwrap();
    let bind = |runtime: &mut Runtime| {
        runtime.bind_directory(project, execution, &member, "/media", &source, true)
    };
    let mut runtime = open();
    let mounted = bind(&mut runtime).unwrap();
    let pulled = native_registry::loopback(root, project, None);
    let image = pulled.image_digest().clone();
    let spec = ReplicaSpec {
        containers: vec![ContainerSpec {
            name: member.clone(),
            image: image.clone(),
            command: vec!["/hello".into()],
            environment: Default::default(),
            limits: Limits {
                cpu_millis: 500,
                memory_bytes: 32 << 20,
                processes: 32,
            },
            ports: Vec::new(),
            volumes: vec![mounted],
            secrets: Vec::new(),
        }],
    };
    assert_eq!(
        runtime
            .create_with_registry_images(project, request(1), spec.clone(), vec![pulled], floors)
            .unwrap(),
        Outcome::Applied(Effect::Create)
    );
    require_started(root, runtime.start(request(2), floors));
    let task = ctr(root, &["containers", "list", "--quiet"]);
    let id = task.trim();
    assert_eq!(task.lines().count(), 1);
    assert!(ctr(root, &["tasks", "list", "--quiet"])
        .lines()
        .any(|task| task == id));

    fs::rename(&source, sources.join("original")).unwrap();
    let observation = runtime.observe_current(execution, floors).unwrap();
    assert!(observation.held);
    assert_eq!(observation.replica, Lifecycle::Unknown);
    drop(runtime);

    fs::create_dir(&source).unwrap();
    let mut runtime = open();
    assert!(matches!(bind(&mut runtime), Err(Error::PrivateDirectory)));
    assert_eq!(
        runtime
            .create_with_registry_images(project, request(1), spec, Vec::new(), floors)
            .unwrap(),
        Outcome::Held
    );
    let observation = runtime.observe_current(execution, floors).unwrap();
    assert!(observation.held);
    assert_eq!(observation.replica, Lifecycle::Unknown);

    // A task under the expected name and cgroup is still held if its
    // container does not match the journal's operation stamp.
    let info: serde_json::Value =
        serde_json::from_str(&ctr(root, &["containers", "info", id])).unwrap();
    let stamp = info["Labels"]["canaveral.operation"].as_str().unwrap();
    ctr(
        root,
        &["containers", "label", id, "canaveral.operation=foreign"],
    );
    let refused = runtime.stop(request(3), floors).unwrap();
    assert_eq!(ctr(root, &["tasks", "list", "--quiet"]).trim(), id);
    ctr(
        root,
        &[
            "containers",
            "label",
            id,
            &format!("canaveral.operation={stamp}"),
        ],
    );
    assert_eq!(refused, Outcome::Held);

    assert_eq!(
        runtime.stop(request(4), floors).unwrap(),
        Outcome::Applied(Effect::Stop)
    );
    assert!(ctr(root, &["tasks", "list", "--quiet"]).is_empty());
    let observation = runtime.observe_current(execution, floors).unwrap();
    assert!(!observation.held);
    assert!(matches!(observation.replica, Lifecycle::Absent { .. }));
    drop(runtime);

    fs::remove_dir(&source).unwrap();
    let mut runtime = open();
    assert_eq!(
        runtime.destroy(request(5), floors).unwrap(),
        Outcome::Applied(Effect::Destroy)
    );
    let observation = runtime.observe_current(execution, floors).unwrap();
    assert!(!observation.held);
    assert!(matches!(observation.replica, Lifecycle::Absent { .. }));
    assert!(ctr(root, &["containers", "list", "--quiet"]).is_empty());
    assert!(ctr(root, &["tasks", "list", "--quiet"]).is_empty());
    assert!(!ctr(root, &["snapshots", "list"])
        .lines()
        .any(|row| row.split_ascii_whitespace().next() == Some(id)));
    assert_eq!(
        runtime
            .prune_cached_image(request(6), image, floors)
            .unwrap(),
        Outcome::CachePruned
    );
    fs::remove_dir_all(sources).unwrap();
    println!("{RECOVERY_CASE} passed");
}

fn check_task_mounts(root: &Path, config: &Path, media: &Path) {
    let tasks = ctr(root, &["tasks", "list"]);
    let fields = tasks
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>();
    let [_, pid, "RUNNING"] = fields.as_slice() else {
        panic!("directory probe did not stay running");
    };
    let proc = Path::new("/proc").join(pid);
    let mounts = fs::read_to_string(proc.join("mountinfo")).unwrap();
    for (destination, source, access) in [("config", config, "rw"), ("media", media, "ro")] {
        let mounted = fs::metadata(proc.join("root").join(destination)).unwrap();
        let expected = fs::metadata(source).unwrap();
        assert_eq!(
            (mounted.dev(), mounted.ino()),
            (expected.dev(), expected.ino())
        );
        let destination = format!("/{destination}");
        let mut rows = mounts.lines().filter_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.nth(4)? == destination)
                .then(|| fields.next())
                .flatten()
        });
        let options: Vec<_> = rows.next().unwrap().split(',').collect();
        assert!(rows.next().is_none());
        for flag in [access, "nosuid", "nodev", "noexec"] {
            assert!(options.contains(&flag), "{destination} was missing {flag}");
        }
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    let marker = config.join("ran");
    while fs::read(&marker).as_deref().ok() != Some(b"ready") {
        assert!(
            Instant::now() < deadline,
            "guest did not confirm the read-only denial"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
