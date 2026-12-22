//! Private, single-replica directory attachment exercise. This is a local
//! runtime owner with synthetic identities, no cluster placement or failover.
//! Only tools/lab/directory-replica.sh prepares the required guest layout.

#[cfg(not(all(target_os = "linux", feature = "native-fixture")))]
fn main() {
    eprintln!("requires Linux and the native-fixture feature");
    std::process::exit(2);
}

#[cfg(all(target_os = "linux", feature = "native-fixture"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    pilot::run()
}

#[cfg(all(target_os = "linux", feature = "native-fixture"))]
mod pilot {
    use canaveral_container::{registry::*, *};
    use std::{
        collections::BTreeMap, fs, io::Write, num::NonZeroU64, os::unix::fs::MetadataExt,
        path::Path, sync::Arc, thread, time::Duration,
    };
    use uuid::Uuid;

    const ROOT: &str = "/srv/cvl-pilot";
    const TOOLS: &str = "/opt/canaveral-container-runtime";
    const LIMITS: Limits = Limits {
        cpu_millis: 1800,
        memory_bytes: 2560 << 20,
        processes: 384,
    };
    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    struct Anonymous;
    impl RegistryCredentials for Anonymous {
        fn bearer_login(
            &self,
            _: RegistryProject,
            _: &str,
            _: &str,
            _: &reqwest::Url,
        ) -> std::result::Result<Option<RegistryLogin>, PullError> {
            Ok(None)
        }
    }

    fn fetch(project: RegistryProject, image: &ImageDigest) -> Result<PulledImage> {
        let reference = RegistryReference::parse(image.as_str())?;
        let client = RegistryClient::new(
            project,
            Arc::new(Anonymous),
            Path::new(ROOT).join("staging"),
            PullLimits {
                timeout: Duration::from_secs(300),
                concurrent: 1,
                ..Default::default()
            },
        )?;
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let pin = executor.block_on(client.resolve(&reference))?;
        // Require the native leaf digest, not a mutable tag or an index.
        if &pin.image_digest()? != image {
            return Err("select the Linux guest's platform manifest".into());
        }
        Ok(executor.block_on(client.pull(&pin))?)
    }

    fn open(project: RegistryProject, floors: &AuthorityFloors) -> Result<(Runtime, OutputReader)> {
        let base = Path::new(TOOLS);
        let receipt = fs::read_to_string(base.join("binaries.sha256"))?;
        let tool = |name: &str| -> Result<VerifiedTool> {
            let rel = format!("bin/{name}");
            let digest = receipt
                .lines()
                .filter_map(|line| line.split_once("  "))
                .find_map(|(digest, file)| (file == rel).then_some(digest))
                .ok_or("runtime pin missing")?;
            Ok(VerifiedTool::new(base.join(rel), digest.into())?)
        };
        let root = Path::new(ROOT);
        let config = ContainerdConfig {
            organisation: project.organisation,
            supervisor_key: None,
            cgroups: CgroupBudget {
                parent: "/sys/fs/cgroup/canaveral-pilot".into(),
                limits: LIMITS,
            },
            image_disk: ImageDiskBudget {
                root: root.join("images"),
                max_cache_bytes: 8 << 30,
                max_image_bytes: 2 << 30,
            },
            socket: root.join("run/containerd.sock"),
            version: fs::read_to_string(base.join("version"))?.trim().to_owned(),
            ctr: tool("ctr")?,
            shim: tool("containerd-shim-runc-v2")?,
            runc: tool("runc")?,
        };
        Ok(Runtime::open_with_output(
            &root.join("journal"),
            config,
            floors,
            |_| {
                eprintln!("pilot member output unavailable");
            },
        )?)
    }

    // Only the guest operator chooses backing stores. Require each to be
    // an actual mount. An empty directory exposed by an unmount is invalid.
    fn attach(
        rt: &mut Runtime,
        project: RegistryProject,
        execution: Execution,
        member: &MemberName,
    ) -> Result<Vec<VolumeMount>> {
        let info = fs::read_to_string("/proc/self/mountinfo")?;
        let mut volumes = Vec::new();
        for (name, read_only) in [("config", false), ("cache", false), ("media", true)] {
            let path = format!("{ROOT}/{name}");
            let mut rows = info.lines().filter_map(|row| {
                let mut fields = row.split_ascii_whitespace();
                (fields.nth(4)? == path).then(|| fields.next()).flatten()
            });
            let options = rows.next().ok_or("missing directory mount")?;
            if rows.next().is_some()
                || ![
                    "nosuid",
                    "nodev",
                    "noexec",
                    if read_only { "ro" } else { "rw" },
                ]
                .iter()
                .all(|required| options.split(',').any(|value| &value == required))
            {
                return Err("unexpected backing mount".into());
            }
            volumes.push(rt.bind_directory(
                project,
                execution,
                member,
                &format!("/{name}"),
                Path::new(&path),
                read_only,
            )?);
        }
        Ok(volumes)
    }

    fn applied(outcome: Outcome, effect: Effect) -> Result<()> {
        if outcome != Outcome::Applied(effect) {
            return Err(format!("pilot {effect:?} returned {outcome:?}").into());
        }
        println!("pilot {effect:?} applied");
        Ok(())
    }

    const NODE_IMAGE: &str = "registry-1.docker.io/library/node@sha256:d7c0d0e26a08caae4633b9be54935402065f0fa12746fbeabc4ce59a2e19c365";

    fn check_guest() -> Result<bool> {
        let hostname = fs::read_to_string("/etc/hostname")?;
        let marker = fs::symlink_metadata("/etc/canaveral-lab-guest")?;
        let root = fs::symlink_metadata(ROOT)?;
        if !rustix::process::geteuid().is_root()
            || !matches!(
                hostname.trim(),
                "lima-cvl-lab-jf" | "lima-cvl-lab-vol-c" | "lima-cvl-lab-db"
            )
            || !marker.is_file()
            || marker.uid() != 0
            || marker.gid() != 0
            || marker.mode() & 0o7777 != 0o600
            || marker.len() != 0
            || !root.is_dir()
            || root.uid() != 0
            || root.mode() & 0o7777 != 0o700
            || fs::canonicalize(ROOT)? != Path::new(ROOT)
        {
            return Err("disposable Linux guest required".into());
        }
        Ok(hostname.trim() == "lima-cvl-lab-db")
    }

    // Keep the initiating failure and the cleanup disposition. Neither an
    // earlier error nor a changed backing releases the owner from containment.
    fn finish(result: Result<()>, contain: impl FnOnce() -> Result<()>) -> Result<()> {
        match (result, contain()) {
            (result, Ok(())) => result,
            (Ok(()), Err(problem)) => Err(problem),
            (Err(first), Err(problem)) => Err(format!("{first}; cleanup failed: {problem}").into()),
        }
    }

    // An uncertain reply can follow an actual engine create. Attempt
    // containment from the journal even when no task was started.
    fn require_created(
        creation: std::result::Result<Outcome, Error>,
        contain: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        match creation {
            Ok(Outcome::Held) => finish(applied(Outcome::Held, Effect::Create), contain),
            Err(error) => finish(Err(error.into()), contain),
            Ok(outcome) => applied(outcome, Effect::Create),
        }
    }

    pub(super) fn run() -> Result<()> {
        let watchlist = check_guest()?;
        let args: Vec<_> = std::env::args().skip(1).collect();
        let [action, generation, reference] = args.as_slice() else {
            return Err("expected serve GENERATION IMAGE".into());
        };
        let generation: NonZeroU64 = generation.parse()?;
        if action != "serve" || generation.get() > 999_999_999 {
            return Err("invalid pilot run".into());
        }
        if watchlist && reference != NODE_IMAGE {
            return Err("the database guest requires the pinned Node image".into());
        }
        let image = ImageDigest::try_from(reference.to_owned())?;
        let id = |n| Id::try_from(Uuid::from_u128(n)).unwrap();
        let project = RegistryProject {
            organisation: id(1),
            project: id(2),
        };
        let execution = Execution {
            organisation: project.organisation,
            workload: id(3),
            generation,
            slot: 0,
            node_incarnation: NonZeroU64::MIN,
            permit: id(10 + u128::from(generation.get())),
        };
        let request = |step| Request {
            operation: NonZeroU64::new(generation.get() * 10 + step).unwrap(),
            execution,
        };
        let member = MemberName::try_from("server".to_owned())?;
        let floors =
            AuthorityFloors::new(None, BTreeMap::new(), Default::default(), BTreeMap::new());
        let run = Path::new(ROOT).join("run");
        let closed = run.join(format!("closed-{generation}"));
        let running = run.join("running");
        let stop = run.join("stop");
        let cancel = run.join(format!("cancel-{generation}"));
        if closed.try_exists()?
            || running.try_exists()?
            || stop.try_exists()?
            || cancel.try_exists()?
        {
            return Err("previous run or stop marker present".into());
        }
        let (mut runtime, _) = open(project, &floors)?;
        let volumes = attach(&mut runtime, project, execution, &member)?;
        let pulled = fetch(project, &image)?;
        let (command, mut environment) = if watchlist {
            let process = pulled
                .process_for_mounts(&volumes, None)
                .map_err(|why| why.field())?;
            (
                vec!["/usr/local/bin/node".into(), "/media/app.mjs".into()],
                process.environment,
            )
        } else {
            let process = pulled
                // The guest owner probes /health on the task loopback before
                // opening its socket. Never run an image's shell command here.
                .process_for_mounts(
                    &volumes,
                    Some(&[
                        "CMD-SHELL",
                        r#"curl --noproxy 'localhost' -Lk -fsS "${HEALTHCHECK_URL}" || exit 1"#,
                    ]),
                )
                .map_err(|why| why.field())?;
            if process
                .environment
                .get("HEALTHCHECK_URL")
                .map(String::as_str)
                != Some("http://localhost:8096/health")
            {
                return Err("unsupported image probe target".into());
            }
            let command = process
                .command()
                .ok_or("image requires an explicit command")?;
            (command, process.environment)
        };
        environment.insert("HOME".into(), "/config".into());
        environment.insert("TMPDIR".into(), "/cache".into());
        // ASP.NET can poll its configuration without requesting inotify on
        // the media tree. The isolated fixture keeps inotify unavailable.
        if !watchlist {
            environment.insert("DOTNET_USE_POLLING_FILE_WATCHER".into(), "1".into());
        }
        let spec = ReplicaSpec {
            containers: vec![ContainerSpec {
                name: member.clone(),
                image,
                command,
                environment,
                limits: LIMITS,
                ports: vec![Port {
                    number: 8096,
                    protocol: Protocol::Tcp,
                }],
                volumes: volumes.clone(),
                secrets: Vec::new(),
            }],
        };
        if cancel.try_exists()? {
            return Err("launch cancelled during pull".into());
        }
        let creation =
            runtime.create_with_registry_images(project, request(1), spec, vec![pulled], &floors);
        drop(runtime);
        // Only a verified stop authorizes destruction. A held result
        // preserves the journal and leaves the generation without a seal.
        let contain = |runtime: &mut Runtime| -> Result<()> {
            applied(runtime.stop(request(3), &floors)?, Effect::Stop)?;
            applied(runtime.destroy(request(4), &floors)?, Effect::Destroy)?;
            if running.try_exists()? {
                fs::remove_file(&running)?;
            }
            if stop.is_dir() {
                fs::remove_dir(&stop)?;
            }
            fs::File::create_new(&closed)?;
            Ok(())
        };
        // Re-establish ownership from disk before any task can run. If that
        // open fails, try one fresh open exclusively for Stop and Destroy.
        let recover = || {
            let (mut owner, _) = open(project, &floors)?;
            contain(&mut owner)
        };
        require_created(creation, recover)?;
        let (mut runtime, output) = match open(project, &floors) {
            Ok(pair) => pair,
            Err(error) => return finish(Err(error), recover),
        };
        let result = (|| -> Result<()> {
            if attach(&mut runtime, project, execution, &member)? != volumes {
                return Err("directory identity changed on reopen".into());
            }
            println!("pilot bindings verified after reopen");
            if cancel.try_exists()? {
                return Err("launch cancelled before start".into());
            }
            applied(runtime.start(request(2), &floors)?, Effect::Start)?;
            let mut announced = false;
            while !stop.try_exists()? {
                if cancel.try_exists()? {
                    return Err("launch cancelled during start".into());
                }
                let state = runtime.observe_current(execution, &floors)?;
                if state.held || state.replica != Lifecycle::Running || !state.foreign.is_empty() {
                    return Err(format!("pilot inventory: {:?}", state.replica).into());
                }
                if !announced {
                    let ready = run.join(format!("ready-{generation}"));
                    writeln!(fs::File::create_new(&ready)?, "{generation}")?;
                    // Publish the complete generation number without replacing
                    // a marker that another execution has already written.
                    fs::hard_link(&ready, &running)?;
                    fs::remove_file(ready)?;
                    announced = true;
                }
                thread::sleep(Duration::from_secs(2));
            }
            Ok(())
        })();
        // Keep captured text out of the system journal and lab evidence.
        if result.is_err() {
            if let Ok(mut file) = fs::File::create_new(run.join(format!("failure-{generation}"))) {
                for tail in output.snapshot(execution) {
                    let _ = writeln!(file, "{}\n{}", tail.stdout.text, tail.stderr.text);
                }
            }
        }
        finish(result, || contain(&mut runtime))
    }

    #[test]
    fn uncertain_create_requires_containment_and_never_authorises_start() {
        for creation in [Ok(Outcome::Held), Err(Error::EngineUnavailable)] {
            let mut attempted = false;
            let failure = require_created(creation, || {
                attempted = true;
                Err("stop held".into())
            })
            .unwrap_err();
            assert!(attempted);
            assert!(failure.to_string().contains("cleanup failed: stop held"));
        }
        let mut closed = false;
        assert!(require_created(Ok(Outcome::Held), || {
            closed = true;
            Ok(())
        })
        .is_err());
        assert!(closed);
        let unexpected = || panic!("a definitive result needs no recovery");
        require_created(Ok(Outcome::Applied(Effect::Create)), unexpected).unwrap();
        assert!(require_created(Ok(Outcome::Failed(Effect::Create)), unexpected).is_err());
        assert!(
            require_created(Ok(Outcome::Refused(Refusal::StaleExecution)), unexpected).is_err()
        );
    }

    #[test]
    fn containment_runs_after_failure_and_preserves_both_errors() {
        let mut attempted = false;
        let failure = finish(Err("binding lost".into()), || {
            attempted = true;
            Err("stop held".into())
        })
        .unwrap_err();
        assert!(attempted);
        assert_eq!(
            failure.to_string(),
            "binding lost; cleanup failed: stop held"
        );
        assert_eq!(
            finish(Err("open".into()), || Ok(()))
                .unwrap_err()
                .to_string(),
            "open"
        );
        assert_eq!(
            finish(Ok(()), || Err("destroy".into()))
                .unwrap_err()
                .to_string(),
            "destroy"
        );
        finish(Ok(()), || Ok(())).unwrap();
    }
}
