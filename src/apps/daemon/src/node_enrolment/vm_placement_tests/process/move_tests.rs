//! A planned, stateless move. The four SQLite voters share the coordinator
//! process. Only the two owners open a VM driver, one process per host.
use super::*;
use std::os::unix::fs::PermissionsExt;
use tokio::time::timeout;

#[path = "endpoints.rs"]
mod endpoints;
use endpoints::Endpoints;

const DIRECTORY: &str = "CNV_TEST_MOVE_DIRECTORY";
const ROLE: &str = "CNV_TEST_MOVE_ROLE";
const RUN: &str = "CNV_TEST_MOVE_RUN";
const WINDOW: Duration = Duration::from_secs(300);

pub(super) fn has_line(bytes: &[u8], expected: &[u8]) -> bool {
    bytes.split_inclusive(|byte| *byte == b'\n').any(|line| {
        line.strip_suffix(b"\n")
            .is_some_and(|line| line.strip_suffix(b"\r").unwrap_or(line) == expected)
    })
}

// Both drivers authenticate the same ordered inputs as move-phase1.mjs.
// Check the marker too. Otherwise the destination could report readiness
// for a different workload even with byte-identical disks.
pub(super) fn media_identity(
    files: [[u8; 32]; 3],
    architecture: &str,
    command_line: &str,
    marker: &str,
) -> [u8; 32] {
    let mut identity = ring::digest::Context::new(&ring::digest::SHA256);
    identity.update(b"canaveral-vm-move-v1\0");
    for digest in files {
        identity.update(&digest);
    }
    for item in [architecture, command_line, marker] {
        identity.update(ring::digest::digest(&ring::digest::SHA256, item.as_bytes()).as_ref());
    }
    identity.finish().as_ref().try_into().unwrap()
}

#[test]
fn both_native_move_owners_bind_the_ordered_media_and_boot_settings() {
    let files = [[1; 32], [2; 32], [3; 32]];
    let marker = format!("CANAVERAL_PHASE1_BOOT_{}", "a".repeat(64));
    assert!(has_line(
        format!("log\n{marker}\r\n").as_bytes(),
        marker.as_bytes()
    ));
    assert!(!has_line(marker.as_bytes(), marker.as_bytes()));
    assert!(!has_line(
        format!("{marker}-stale\n").as_bytes(),
        marker.as_bytes()
    ));
    let expected = media_identity(files, "aarch64", "console=hvc0", &marker);
    // Independent vector computed with node:crypto in the lab format.
    assert_eq!(
        expected
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        "d592810e989fdc832acec797300b4a50ff0bb34ea302aef28a36511bea961005"
    );
    let mut swapped = files;
    swapped.swap(1, 2);
    for other in [
        media_identity(swapped, "aarch64", "console=hvc0", &marker),
        media_identity(files, "x86_64", "console=hvc0", &marker),
        media_identity(files, "aarch64", "console=ttyAMA0", &marker),
        media_identity(files, "aarch64", "console=hvc0", "other"),
    ] {
        assert_ne!(other, expected);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Slot {
    Source,
    Destination,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Session {
    run: Uuid,
    slot: Slot,
    media: Option<[u8; 32]>,
}

impl Session {
    pub(super) fn native(self) -> bool {
        self.media.is_some()
    }

    pub(super) fn record(self, value: serde_json::Value) {
        let name = match self.slot {
            Slot::Source => "source.json",
            Slot::Destination => "destination.json",
        };
        persist(&directory(), name, &value);
    }
}

fn persist(dir: &std::path::Path, name: &str, value: &serde_json::Value) {
    use std::io::Write;
    let mut f = tempfile::NamedTempFile::new_in(dir).unwrap();
    writeln!(f, "{value}").unwrap();
    f.as_file().sync_all().unwrap();
    f.persist_noclobber(dir.join(name)).unwrap();
    std::fs::File::open(dir).unwrap().sync_all().unwrap();
}

#[test]
fn separate_supervisors_move_only_after_a_committed_halt() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    if std::env::var_os(ROLE).is_some() {
        owner::<Portable>(&rt);
        return;
    }
    rt.block_on(async {
        let _cluster = CLUSTER.lock().await;
        let directory = tempfile::Builder::new()
            .prefix("cvl-move-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let sockets = Endpoints::bind(directory.path()).unwrap();
        let peers = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let relays = Endpoints::bind(peers.path()).unwrap();
        let run = Uuid::new_v4();
        let module = module_path!().split_once("::").unwrap().1;
        let case = format!("{module}::separate_supervisors_move_only_after_a_committed_halt");
        let mut children = ["source", "destination"].map(|role| {
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &case, "--nocapture", "--test-threads=1"])
                .env(DIRECTORY, peers.path())
                .env(ROLE, role)
                .env(RUN, run.to_string())
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        });
        // Only the simulated owners are started here. The KVM owners run
        // independently under bounded units on their respective workers.
        // Exercise both halves of a management relay. In particular EOF
        // toward the worker must still allow its report back to Control.
        let relay = async |slot| {
            let mut supervisor = relays.accept(slot).await.unwrap();
            let mut control = Endpoints::connect(directory.path(), slot).await.unwrap();
            let (requests, replies) = tokio::io::copy_bidirectional(&mut supervisor, &mut control)
                .await
                .unwrap();
            assert!(requests > 0 && replies > 0);
        };
        timeout(SETUP + DEADLINE * 4, async {
            tokio::join!(
                coordinate(sockets, run, None, directory.path()),
                relay(Slot::Source),
                relay(Slot::Destination)
            );
        })
        .await
        .expect("portable VM move timed out");
        for child in &mut children {
            let status = timeout(DEADLINE, child.wait()).await.unwrap().unwrap();
            assert!(status.success(), "VM supervisor failed: {status}");
        }
        let read = |dir: &std::path::Path, role: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(dir.join(format!("{role}.json"))).unwrap())
                .unwrap()
        };
        let control = read(directory.path(), "control");
        assert_eq!(control["run"], run.to_string());
        for role in ["source", "destination"] {
            let receipt = read(peers.path(), role);
            assert_eq!(receipt["session"]["run"], control["run"]);
            assert_eq!(receipt["session"]["slot"], role);
            assert_eq!(receipt["host"], control[role]);
            assert_eq!(receipt["workload"], control["workload"]);
            for (field, key) in [("boot", "boot"), ("execution", "run"), ("permit", "permit")] {
                assert!(!receipt[field].is_null());
                assert_eq!(receipt[field], control[format!("{role}_{key}")]);
            }
            assert!(receipt["native_halt"].is_null());
        }
    });
}

#[cfg(all(target_os = "linux", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires two approved KVM workers, private management relays and pinned media"]
fn real_kvm_move_between_supervisors() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    if std::env::var(ROLE).unwrap() == "control" {
        rt.block_on(async {
            let _cluster = CLUSTER.lock().await;
            let sockets = Endpoints::bind(&directory()).unwrap();
            let run = run_id();
            let expected = std::env::var("CNV_TEST_MOVE_MEDIA_SHA256").unwrap();
            assert_eq!(expected.len(), 64);
            assert!(expected.bytes().all(|b| b.is_ascii_hexdigit()));
            let digest = std::array::from_fn(|i| {
                u8::from_str_radix(&expected[i * 2..i * 2 + 2], 16).unwrap()
            });
            eprintln!("move {run} ready");
            timeout(
                SETUP + WINDOW * 2,
                coordinate(sockets, run, Some(digest), &directory()),
            )
            .await
            .expect("KVM move timed out");
        });
    } else {
        owner::<kvm::Kvm>(&rt);
    }
}

/// Run either owner on the Mac. The existing Linux coordinator checks both
/// owners' inputs and withholds the destination permit through retirement.
#[cfg(all(target_os = "macos", feature = "native-host-fixture"))]
#[test]
#[ignore = "requires an approved Apple host, signed helper and Linux move coordinator"]
fn real_apple_owner_moves_between_supervisors() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    owner::<apple::Apple>(&rt);
}

fn directory() -> std::path::PathBuf {
    std::env::var_os(DIRECTORY)
        .expect("missing move directory")
        .into()
}

fn run_id() -> Uuid {
    let run: Uuid = std::env::var(RUN).unwrap().parse().unwrap();
    assert!(!run.is_nil());
    run
}

fn owner<G: Guest>(rt: &Runtime) {
    let slot = match std::env::var(ROLE).unwrap().as_str() {
        "source" => Slot::Source,
        "destination" => Slot::Destination,
        _ => panic!("unknown supervisor role"),
    };
    let session = Session {
        run: run_id(),
        slot,
        media: G::move_media(),
    };
    let (mut stream, setup) = rt.block_on(async {
        let mut stream = timeout(DEADLINE, Endpoints::connect(&directory(), slot))
            .await
            .unwrap()
            .unwrap();
        send(&mut stream, &session).await;
        // The destination may be ready for the entire source lease. It
        // cannot prepare anything until Control sends its new permit.
        let (echo, setup): (Session, Setup) = timeout(WINDOW + SETUP, async {
            let echo = read_frame(&mut stream, REQUEST_LIMIT).await.unwrap();
            let setup = read_frame(&mut stream, REPLY_LIMIT).await.unwrap();
            (echo, setup)
        })
        .await
        .expect("timed out waiting for placement");
        assert_eq!(echo, session);
        (stream, setup)
    });
    let trust = HostRenewalTrust::from_verified_checkpoint(
        &setup.checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let report = run_guest::<G>(rt, &mut stream, setup, trust, Some(session));
    rt.block_on(send(&mut stream, &report));
}

async fn accept(sockets: &Endpoints, session: Session) -> std::io::Result<UnixStream> {
    let mut stream = sockets.accept(session.slot).await?;
    let hello: Session = receive(&mut stream).await;
    if hello != session {
        return Err(std::io::Error::other("wrong move run, slot or media"));
    }
    send(&mut stream, &hello).await;
    Ok(stream)
}

#[tokio::test]
async fn move_rejects_crossed_roles_and_stale_runs_before_placement() {
    let directory = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let sockets = Endpoints::bind(directory.path()).unwrap();
    let expected = Session {
        run: Uuid::new_v4(),
        slot: Slot::Source,
        media: Some([1; 32]),
    };
    for wrong in [
        Session {
            media: Some([2; 32]),
            ..expected
        },
        Session {
            slot: Slot::Destination,
            ..expected
        },
        Session {
            run: Uuid::new_v4(),
            ..expected
        },
    ] {
        let mut peer = Endpoints::connect(directory.path(), expected.slot)
            .await
            .unwrap();
        send(&mut peer, &wrong).await;
        assert!(accept(&sockets, expected).await.is_err());
        assert_eq!(
            timeout(DEADLINE, peer.read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
}

async fn coordinate(
    sockets: Endpoints,
    run: Uuid,
    media: Option<[u8; 32]>,
    records: &std::path::Path,
) {
    let (mut first, mut second) = timeout(SETUP, async {
        tokio::try_join!(
            accept(
                &sockets,
                Session {
                    run,
                    media,
                    slot: Slot::Source
                }
            ),
            accept(
                &sockets,
                Session {
                    run,
                    media,
                    slot: Slot::Destination
                }
            ),
        )
    })
    .await
    .expect("expected both supervisors")
    .expect("supervisor handshake failed");
    drop(sockets);
    let lab = start_four_voter_lab().await;
    let store = &lab.stores[lab.old];
    let voter = &lab.voters[lab.old];
    let link = ControlLink {
        store,
        controller: voter.subject.actor(),
        checkpoint: &lab.checkpoint,
        endpoint: lab.addresses[lab.old],
        ca: &voter.ca.certificate,
    };
    let source = &lab.source;
    let destination = VmClient {
        key: lab.other_key,
        subject: lab.other.subject,
        state: MemberState::vm_lab(link.endpoint, lab.other.clone(), &lab.checkpoint),
    };
    assert_ne!(source.subject, destination.subject);
    let (halt, grant) = timeout(
        WINDOW,
        link.until_halt(&mut first, source, &lab.issued, lab.work, None),
    )
    .await
    .expect("source deadline");
    let source_grant = link.confirmation(&halt, grant).await;
    // Both supervisors are connected. Even after a physical stop, losing
    // the report must leave the reservation unavailable to the destination.
    let early = control_command(
        store,
        link.controller,
        Mutation::AssignPermanent {
            object: lab.work.object,
            replica: lab.work.replica,
            generation: lab.work.generation(),
            node: destination.subject.actor(),
            expected_revision: lab.revision,
        },
    )
    .await;
    assert_eq!(
        early,
        Applied::Rejected(ErrorCode::AssignmentAlreadyReserved)
    );
    assert!(matches!(
        destination.report(&halt).await,
        Err(Failure::Api(ErrorCode::PermanentReportAuthority))
    ));
    let mut wrong_host = halt.clone();
    wrong_host.work.permit.node = destination.subject.actor();
    wrong_host.execution.node = destination.subject.actor();
    assert!(matches!(
        destination.report(&wrong_host).await,
        Err(Failure::Api(ErrorCode::PermanentReportAuthority))
    ));
    let mut wrong = halt.clone();
    wrong.execution.execution_generation = Uuid::new_v4();
    assert!(matches!(
        source.report(&wrong).await,
        Err(Failure::Api(ErrorCode::PermanentReportAuthority))
    ));
    assert!(admission_for_run(store, &halt).await.is_some());
    source.report(&halt).await.unwrap();
    let retired = store.leader_barrier().await.unwrap().through;
    assert!(retired.index > source_grant.index);
    assert!(store
        .renewal_commit_evidence(source_grant)
        .await
        .unwrap()
        .is_none());
    for replica in &lab.stores {
        assert_eq!(admission_for_run(replica, &halt).await, None);
    }
    let replacement = move_stopped(store, source, &destination, lab.work, lab.revision).await;
    let permitted = store.leader_barrier().await.unwrap().through;
    assert!(permitted.index > retired.index);
    // This is the first point at which the destination learns the work.
    let (finished, grant) = timeout(
        WINDOW,
        link.until_halt(
            &mut second,
            &destination,
            &lab.other,
            replacement,
            media.map(|_| halt.execution.boot_origin),
        ),
    )
    .await
    .expect("destination deadline");
    assert_eq!(halt.execution.workload_id, finished.execution.workload_id);
    assert_eq!(halt.execution.generation, finished.execution.generation);
    assert_ne!(
        halt.execution.execution_generation,
        finished.execution.execution_generation
    );
    let destination_grant = link.confirmation(&finished, grant).await;
    assert!(destination_grant.index > permitted.index);
    source.report(&halt).await.unwrap();
    for replica in &lab.stores {
        assert_eq!(admission_for_run(replica, &halt).await, None);
        let current = admission_for_run(replica, &finished).await.unwrap();
        assert_eq!(current.execution, finished.execution);
        assert_eq!(current.permit_id, replacement.permit.id);
        assert_eq!(
            control_proof::current(replica).await.unwrap(),
            lab.checkpoint
        );
    }
    destination.report(&finished).await.unwrap();
    for replica in &lab.stores {
        assert_eq!(admission_for_run(replica, &finished).await, None);
    }
    let released = unassign(store, link.controller, destination.subject, replacement).await;
    assert!(matches!(released, Applied::Recorded { .. }));
    let closed = store.leader_barrier().await.unwrap().through;
    assert!(closed.index > destination_grant.index);
    stop_four_voter_lab(lab.listeners, lab.stores).await;
    let value = serde_json::json!({
        "media": media, "source_boot":halt.execution.boot_origin,
        "destination_boot":finished.execution.boot_origin,
        "run": run, "workload": halt.execution.workload_id,
        "source": source.subject.node_id, "destination": destination.subject.node_id,
        "source_run": halt.execution.execution_generation,
        "destination_run": finished.execution.execution_generation,
        "source_permit": lab.work.permit.id, "destination_permit": replacement.permit.id,
        "source_grant": source_grant, "after_source_retirement": retired,
        "after_destination_permit": permitted, "destination_grant": destination_grant,
        "after_destination_release": closed,
    });
    persist(records, "control.json", &value);
    eprintln!("move receipt {value}");
}

impl ControlLink<'_> {
    async fn confirmation(
        &self,
        report: &placement::VmStop,
        heartbeat: Heartbeat,
    ) -> canaveral_store::replication::LogPosition {
        let admission = admission_for_run(self.store, report).await.unwrap();
        assert_eq!(admission.execution, report.execution);
        assert_eq!(admission.permit_id, report.work.permit.id);
        let authority = self.store.leader_command_authority().await.unwrap();
        let roster = roster_from_verified_checkpoint(
            self.checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let command = renewal::prepare(heartbeat, &roster, admission, authority).unwrap();
        let receipt = self
            .store
            .lookup_renewal_confirmation(authority.term, &command)
            .await
            .unwrap();
        let proof = self
            .store
            .renewal_commit_evidence(receipt.applied)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(proof.membership, authority.membership);
        assert_eq!(proof.issuer, authority.leader);
        receipt.applied
    }
}
