//! One real returning guest, restricted to disposable lab control slots and
//! a private copy.
//!
//! The store trusts evidence supplied by a same-user companion over a
//! private Unix socket. The peer UID does not identify a particular process
//! or verify what happened on the network. The store test never loads an
//! enrolment secret, opens a live database or
//! signs a grant. The recovered voter still runs on a private MemoryNetwork.
//! No fixture clock, operator session or synthetic profile is available to
//! the ignored entry. The portable tests supply their own local peer.

use super::super::super::held_return;
use super::*;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

const DIR: &str = "/var/lib/canaveral-core/return-trial";
const FRAME_LIMIT: usize = 64 * 1024;
const INTERVAL: Duration = Duration::from_secs(305);

#[path = "competing_guest_tests.rs"]
mod competing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Context {
    installation: Uuid,
    epoch: u64,
    leader: NodeActor,
    issuer: ControlCaIssuer,
    previous: NodeActor,
    enrolment: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Challenge {
    node: NodeActor,
    ledger_revision: u64,
    revocations_through: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    sender: NodeActor,
    cleanup: RejoinCleanup,
    certificate: RejoinCertificate,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Promoted {
    promoted: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Confirmed {
    confirmed: bool,
}

pub(super) struct Companion(BufReader<UnixStream>);

impl Companion {
    async fn connect(owner: u32) -> Result<Self, Refusal> {
        use std::os::unix::fs::FileTypeExt as _;
        let directory = Path::new(DIR);
        private_directory(directory, Some(owner))?;
        let socket = directory.join("store.sock");
        let metadata = socket
            .symlink_metadata()
            .or_else(|_| refuse("the companion socket is missing"))?;
        if metadata.uid() != owner || !metadata.file_type().is_socket() {
            return refuse("wrong companion socket or owner");
        }
        let stream = UnixStream::connect(socket)
            .await
            .or_else(|_| refuse("the companion is not listening"))?;
        if stream.peer_cred().map(|cred| cred.uid()).ok() != Some(owner) {
            return refuse("the companion has another user");
        }
        Ok(Self(BufReader::new(stream)))
    }

    async fn send<T: Serialize>(&mut self, value: &T) -> Result<(), Refusal> {
        let mut bytes =
            serde_json::to_vec(value).or_else(|_| refuse("cannot encode the local request"))?;
        bytes.push(b'\n');
        if bytes.len() > FRAME_LIMIT {
            return refuse("local request too long");
        }
        tokio::time::timeout(INTERVAL, self.0.get_mut().write_all(&bytes))
            .await
            .or_else(|_| refuse("local request timed out"))?
            .or_else(|_| refuse("local request failed"))
    }

    async fn read<T: DeserializeOwned>(&mut self) -> Result<T, Refusal> {
        let mut bytes = Vec::new();
        let mut stream = (&mut self.0).take(FRAME_LIMIT as u64);
        tokio::time::timeout(INTERVAL, stream.read_until(b'\n', &mut bytes))
            .await
            .or_else(|_| refuse("local reply timed out"))?
            .or_else(|_| refuse("local reply failed"))?;
        if bytes.last() != Some(&b'\n') {
            return refuse("incomplete or oversized local reply");
        }
        serde_json::from_slice(&bytes).or_else(|_| refuse("invalid local reply"))
    }

    pub(super) async fn join(
        &mut self,
        session: &Session,
        lost: &ReturningVoter,
    ) -> Result<RejoinRequest, Refusal> {
        let leader = actor(&session.row(session.marker.node_id)?);
        if leader.incarnation != session.incarnation
            || lost.old.incarnation != lost.node.previous.incarnation
        {
            return refuse("the published or lost incarnation differs from the roster");
        }
        self.send(&Context {
            installation: session.marker.installation_id,
            epoch: session.marker.epoch,
            leader,
            issuer: session.leader_certificate()?.issuer,
            previous: lost.node.previous,
            enrolment: lost.node.enrolment.clone(),
        })
        .await?;
        let request: RejoinRequest = self.read().await?;
        if request.node != lost.node.previous
            || request.epoch != Some(lost.old.epoch)
            || request.enrolment_public_key != lost.node.enrolment
            || request.mesh_public_key == lost.frozen_mesh_key
            || request.mesh_public_key == MESH_KEY
            || request.mesh_public_key.is_empty()
        {
            return refuse("companion join differs from the approved return");
        }
        Ok(request)
    }

    pub(super) async fn cleanup(
        &mut self,
        expected: &RejoinCleanup,
        issuer: &ControlCaIssuer,
    ) -> Result<(RejoinCleanup, RejoinCertificate), Refusal> {
        self.send(&Challenge {
            node: expected.node,
            ledger_revision: expected.ledger_revision,
            revocations_through: expected.revocations_through,
        })
        .await?;
        let evidence: Evidence = self.read().await?;
        if evidence.sender != expected.node
            || &evidence.cleanup != expected
            || &evidence.certificate.issuer != issuer
            || evidence.certificate.fingerprint.is_empty()
            || evidence.certificate.fingerprint == CERTIFICATE
        {
            return refuse("companion evidence differs from the quarantined row or issuer");
        }
        Ok((evidence.cleanup, evidence.certificate))
    }

    pub(super) async fn confirm(&mut self) -> Result<(), Refusal> {
        self.send(&Promoted { promoted: true }).await?;
        if !self.read::<Confirmed>().await?.confirmed {
            return refuse("the returning guest did not confirm promotion");
        }
        Ok(())
    }
}

fn uptime_ns(line: &str) -> Option<u64> {
    let (secs, hundredths) = line.split_ascii_whitespace().next()?.split_once('.')?;
    if hundredths.len() != 2 || !hundredths.bytes().all(|n| n.is_ascii_digit()) {
        return None;
    }
    secs.parse::<u64>()
        .ok()?
        .checked_mul(SECOND)?
        .checked_add(hundredths.parse::<u64>().ok()? * 10_000_000)
}

fn boot() -> Option<RenewalInstant> {
    let origin = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let origin = Uuid::parse_str(origin.trim()).ok()?;
    let elapsed_nanos = uptime_ns(&fs::read_to_string("/proc/uptime").ok()?)?;
    (!origin.is_nil()).then_some(RenewalInstant {
        origin,
        elapsed_nanos,
    })
}

fn measured_profile(
    lab: bool,
    profile: Option<LossTimingProfile>,
    executions: impl Iterator<Item = Uuid>,
) -> Result<LossTimingProfile, Refusal> {
    let Some(profile) = profile.filter(|profile| {
        lab && profile.valid()
            && profile.provenance == LossTimingProvenance::MeasuredLab
            && profile.mesh_drain.is_some()
    }) else {
        return refuse("a lab installation and its measured mesh drain bounds are required");
    };
    for execution in executions {
        if !profile.executions.contains_key(&execution) {
            return refuse("the measured profile does not cover every held execution");
        }
    }
    Ok(profile)
}

/// Fail before intake and the long seed wait. Only read the disposable
/// copy and compare the selected profile again on the running image.
fn frozen_profile(
    path: &Path,
    executions: impl Iterator<Item = Uuid>,
) -> Result<LossTimingProfile, Refusal> {
    use canaveral_domain::persistence::{lab_loss_timing, loss_timing_profile};
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| Refusal("cannot open the frozen timing snapshot".into()))?;
    let rows = crate::records::Rows::new(&db, None);
    measured_profile(
        lab_loss_timing(&rows).map_err(|_| Refusal("cannot read the lab marker".into()))?,
        loss_timing_profile(&rows).map_err(|_| Refusal("cannot read the frozen profile".into()))?,
        executions,
    )
}

pub(super) async fn require_lab_profile(
    session: &Session,
    report: &mut Report,
) -> Result<(), Refusal> {
    let store = session.store()?;
    let profile = store
        .applied_loss_timing_profile()
        .await
        .or_else(|_| refuse("cannot read the applied timing profile"))?
        .ok_or_else(|| Refusal("missing applied timing profile".into()))?;
    if store.lab_loss_timing().await.ok() != Some(true)
        || profile.provenance != LossTimingProvenance::MeasuredLab
        || profile.mesh_drain.is_none()
    {
        return refuse("a lab installation and its measured mesh drain bounds are required");
    }
    report.put("guest_lab_profile_version", profile.version);
    Ok(())
}

fn guard(root: &Path, slot: &str) -> Result<u32, Refusal> {
    let marker = Path::new("/etc/canaveral-lab-guest")
        .symlink_metadata()
        .or_else(|_| refuse("missing disposable guest marker"))?;
    let meta = fs::metadata("/proc/self").or_else(|_| refuse("missing process owner"))?;
    let owner = meta.uid();
    if !cfg!(target_os = "linux")
        || owner == 0
        || !marker.is_file()
        || marker.uid() != 0
        || marker.mode() & 0o7777 != 0o600
        || marker.len() != 0
        || fs::read_to_string("/proc/sys/kernel/hostname")
            .as_deref()
            .ok()
            .map(str::trim)
            != Some(format!("lima-cvl-lab-{slot}").as_str())
        || std::env::var("CVL_TEST_PHASE1_RETURN").ok() != Some(format!("disposable-{slot}-only"))
        || std::env::var(OPT_IN).as_deref() != Ok(OPT_IN_VALUE)
        || std::env::var_os(STAGE).is_some()
        || root != Path::new(DIR)
        || fs::canonicalize(root).as_deref().ok() != Some(root)
    {
        return refuse("wrong guest, user, trial directory or opt-in");
    }
    private_directory(root, Some(owner))
}

async fn run_guest(
    root: &Path,
    work: &Path,
    owner: u32,
    workers: Option<&competing::Trial>,
) -> Result<Report, Refusal> {
    let digest = std::env::var(SUMS_DIGEST).map_err(|_| Refusal("missing input digest".into()))?;
    let inputs = Inputs::open(root, private_directory(work, Some(owner))?, &digest)?;
    let mut report = Report::default();
    let survivors = inputs.copy_survivors(work).await?;
    let mut cut = Cut::check(&survivors, &mut report).await?;
    let count = if workers.is_some() { 2 } else { 1 };
    if cut.survivors.len() != count
        || cut.voters.len() != count * 2
        || cut.lost.len() != count
        || cut.epoch != 1
    {
        return refuse("the guest return does not match the requested recovery cut");
    }
    let held = held_grant::source(&cut, &mut report).await?;
    if let Some(reason) = held_grant::skip_reason(&cut, &held) {
        return refuse(reason);
    }
    let executions = held_return::bind(&cut, &held, &mut report)
        .await?
        .map_err(|reason| Refusal(reason.into()))?;
    let profile = frozen_profile(
        &cut.survivors[cut.selected].copy.path,
        held.grants.keys().copied(),
    )?;
    if workers.is_some()
        && frozen_profile(
            &cut.survivors[1 - cut.selected].copy.path,
            held.grants.keys().copied(),
        )? != profile
    {
        return refuse("the survivors have different timing profiles");
    }
    // The shared source readers label the old offline stages separately.
    report
        .0
        .retain(|(field, _)| !matches!(field.as_str(), "held_grant_scope" | "held_return_scope"));
    report.put(
        "guest_scope",
        "private-store-boot-clock-local-raft-guest-companion",
    );
    let approvals = inputs.approvals(&cut)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Refusal("no wall clock".into()))?
        .as_secs();
    let taken = match workers {
        None => take_in(&cut, approvals, now, Flow::Sequential, &mut report).await?,
        Some(trial) => {
            let directory = work.join("workers");
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .or_else(|_| refuse("could not create the worker copy directory"))?;
            let copies = trial.exports.copy_survivors(&directory).await?;
            trial.check(&copies)?;
            competing::accept_exports(&mut cut, approvals, now, copies, &mut report).await?
        }
    };
    println!("GUEST approval-accepted");
    let published = publish_after_wait(
        &cut,
        &taken,
        Some(&held),
        &mut report,
        SeedWait::Guest(boot),
    )
    .await?;
    let expected =
        Expected::of(&cut, taken.candidate, &published.receipt)?.holding(published.held.as_ref());
    let lost = if workers.is_some() {
        competing::returning_survivor(&published, &cut, taken.candidate)?
    } else {
        lost_voter(&published, &cut, &expected)?.map_err(|reason| Refusal(reason.into()))?
    };
    let watch = held_return::Watch {
        held: &held,
        executions: &executions,
        old_epoch: expected.epoch,
    };
    let mut session = Session::open_with_gate(
        &published,
        &cut,
        &expected,
        RehearsalGate {
            boot: Some(boot),
            ..Default::default()
        },
    )
    .await?;
    let result = tokio::time::timeout(Duration::from_secs(550), async {
        if session
            .store()?
            .applied_loss_timing_profile()
            .await
            .ok()
            .flatten()
            .as_ref()
            != Some(&profile)
        {
            return refuse("the published timing profile differs from the frozen one");
        }
        let companion = Companion::connect(owner).await?;
        watch.unchanged(&session.path, session.marker, "published")?;
        println!("GUEST waiting-for-return");
        session
            .returned(
                &lost,
                Some(&watch),
                ReturnCommands::Nodes,
                &mut report,
                Some(companion),
            )
            .await?;
        if report.get("guest_return_confirmed") != Some("true")
            || report.get("held_return_checkpoints") != Some("5")
            || report.get("return_lost") != Some("returned:control-role-not-restored")
        {
            return refuse("the companion or the return did not finish");
        }
        Ok(())
    })
    .await;
    session.close().await?;
    result.or_else(|_| refuse("guest trial timed out"))??;
    watch.unchanged(&published.target, expected.marker, "stopped")?;
    inputs.unchanged()?;
    if let Some(trial) = workers {
        trial.exports.unchanged()?;
        if report.get("survivor_fenced_starts") != Some("3") {
            return refuse("the other survivor was not excluded on every start");
        }
        for (field, _) in &mut report.0 {
            *field = field.replacen("return_lost", "return_survivor", 1);
        }
        report.put("worker_exports_unchanged", true);
    }
    report.put("inputs_unchanged", true);
    report.put("guest_return", "verified");
    Ok(report)
}

#[tokio::test]
#[ignore = "requires two disposable Linux voters and a private approved copy"]
async fn installed_voter_returns_to_a_private_held_publication() {
    let root = std::env::temp_dir();
    let owner = guard(&root, "c1").expect("refused guest trial");
    let (root, work) = work_copy(&root).expect("missing private work directory");
    let result = run_guest(&root, work.path(), owner, None).await;
    work.close().expect("could not remove private work");
    match result {
        Ok(report) => report.print(),
        Err(Refusal(reason)) => panic!("GUEST refused: {reason}"),
    }
}

#[tokio::test]
async fn a_guest_never_replaces_a_missing_boot_clock_with_fixture_time() {
    let gate = RehearsalGate {
        boot: Some(|| None),
        at: std::sync::Mutex::new(clock_sample(1, SECOND)),
    };
    assert_eq!(gate.renewal_clock(), None);
    assert!(std::panic::catch_unwind(|| gate.set(1)).is_err());
    let missing = SeedWait::Guest(|| None);
    assert!(missing.first().is_err());
    assert!(missing
        .last(clock_sample(1, 0).unwrap(), 1, &mut Report::default())
        .await
        .is_err());
    assert!(GuestWindow::begin(gate.renewal_clock()).is_err());
    let mut window = GuestWindow::begin(clock_sample(1, 0)).unwrap();
    assert!(window.observe(gate.renewal_clock()).is_err());
}

#[tokio::test]
async fn a_guest_refuses_a_reboot_or_discontinuity_during_a_drain() {
    let start = clock_sample(1, 0).unwrap();
    let mut report = Report::default();
    for invalid in [
        SeedWait::Guest(|| clock_sample(2, 1)),
        SeedWait::Guest(|| clock_sample(1, 0)),
    ] {
        assert!(invalid.last(start, 1, &mut report).await.is_err());
    }
    assert!(report.0.is_empty());
    let valid = SeedWait::Guest(|| clock_sample(1, 1));
    assert_eq!(
        valid
            .last(start, 1, &mut report)
            .await
            .unwrap()
            .elapsed_nanos,
        1
    );
    let mut window = GuestWindow::begin(Some(start)).unwrap();
    window.observe(clock_sample(1, SECOND)).unwrap();
    window.observe(clock_sample(1, SECOND)).unwrap();
    assert!(window.observe(clock_sample(2, 2 * SECOND)).is_err());
    assert!(window.observe(clock_sample(1, SECOND - 1)).is_err());
    window.observe(clock_sample(1, 75 * SECOND)).unwrap();
    assert!(window.observe(clock_sample(1, 75 * SECOND + 1)).is_err());
}

#[test]
fn a_guest_requires_measured_mesh_and_execution_bounds_in_a_lab_bootstrap() {
    let mut profile = test_profile();
    let execution = Uuid::from_u128(1);
    let check = |lab, profile: Option<LossTimingProfile>, id| {
        measured_profile(lab, profile, std::iter::once(id))
    };
    assert!(check(true, None, execution).is_err());
    assert!(check(true, Some(profile.clone()), execution).is_err());
    profile.provenance = LossTimingProvenance::MeasuredLab;
    assert!(check(false, Some(profile.clone()), execution).is_err());
    assert!(check(true, Some(profile.clone()), Uuid::from_u128(2)).is_err());
    assert_eq!(
        check(true, Some(profile.clone()), execution).unwrap(),
        profile
    );
    profile.mesh_drain = None;
    assert!(check(true, Some(profile), execution).is_err());
}

#[test]
fn the_guest_return_frames_match_the_shared_example() {
    let value: serde_json::Value =
        serde_json::from_str(include_str!("guest_return_wire.json")).unwrap();
    let join: RejoinRequest = serde_json::from_value(value["join"].clone()).unwrap();
    let promotion: Evidence = serde_json::from_value(value["promotion"].clone()).unwrap();
    assert_eq!(join.epoch, Some(1));
    assert_eq!(promotion.sender.node_id, join.node.node_id);
    assert_eq!(promotion.sender.incarnation, join.node.incarnation + 1);
    assert_eq!(promotion.cleanup.node, promotion.sender);
    assert_eq!(promotion.cleanup.mesh_public_key, join.mesh_public_key);
    assert_eq!(
        promotion.cleanup.enrolment_public_key,
        join.enrolment_public_key
    );
    assert_eq!(promotion.certificate.issuer.ca_fingerprint, "issuer");
    assert_eq!(serde_json::to_value(join).unwrap(), value["join"]);
    assert_eq!(serde_json::to_value(promotion).unwrap(), value["promotion"]);
}

#[test]
fn the_guest_clock_keeps_hundredths_and_refuses_missing_or_malformed_samples() {
    assert_eq!(uptime_ns("678.02 1983.32\n"), Some(678_020_000_000));
    assert_eq!(uptime_ns("0.90"), Some(900_000_000));
    for text in [
        "",
        "0.",
        "x.71",
        "1.1",
        "1.012",
        "1.+8",
        "18446744073709551615.57",
    ] {
        assert_eq!(uptime_ns(text), None);
    }
}

#[tokio::test]
async fn the_return_companion_refuses_partial_or_oversized_frames_and_a_missing_confirmation() {
    for frame in [
        b"{}".to_vec(),
        vec![b'x'; FRAME_LIMIT],
        b"{\"confirmed\":true,\"unknown\":0}\n".to_vec(),
    ] {
        let (source, target) = UnixStream::pair().unwrap();
        let writer = tokio::spawn(async move {
            let mut socket = source;
            let _ = socket.write_all(&frame).await;
        });
        assert!(Companion(BufReader::new(target))
            .read::<Confirmed>()
            .await
            .is_err());
        writer.await.unwrap();
    }
    let (source, target) = UnixStream::pair().unwrap();
    let mut peer = Companion(BufReader::new(source));
    let mut store = Companion(BufReader::new(target));
    peer.send(&Confirmed { confirmed: false }).await.unwrap();
    assert!(store.confirm().await.is_err());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    Enrolment,
    StaleWatermark,
    EarlierSender,
    Issuer,
}

async fn simulated(mut peer: Companion, fault: Fault) -> Result<(), Refusal> {
    let context: Context = peer.read().await?;
    let mesh_public_key = "fresh-guest-mesh".to_string();
    let mut offer = RejoinRequest {
        node: context.previous,
        epoch: Some(context.epoch - 1),
        enrolment_public_key: context.enrolment,
        mesh_public_key,
    };
    if fault == Fault::Enrolment {
        offer.enrolment_public_key.push('x');
    }
    peer.send(&offer).await?;
    if fault == Fault::Enrolment {
        return Ok(());
    }
    let challenge: Challenge = peer.read().await?;
    if challenge.node.node_id != offer.node.node_id
        || challenge.node.incarnation != offer.node.incarnation + 1
    {
        return refuse("wrong challenged incarnation");
    }
    let mut evidence = Evidence {
        sender: challenge.node,
        cleanup: RejoinCleanup {
            node: challenge.node,
            mesh_public_key: offer.mesh_public_key,
            enrolment_public_key: offer.enrolment_public_key,
            ledger_revision: challenge.ledger_revision,
            revocations_through: challenge.revocations_through,
            executions: BTreeSet::new(),
            ephemeral: BTreeSet::new(),
            attached: BTreeSet::new(),
            stale_copies: BTreeSet::new(),
        },
        certificate: RejoinCertificate {
            fingerprint: "lab-certificate".into(),
            issuer: context.issuer,
        },
    };
    match fault {
        Fault::StaleWatermark => evidence.cleanup.revocations_through -= 1,
        Fault::EarlierSender => evidence.sender = offer.node,
        Fault::Issuer => evidence.certificate.issuer.ca_fingerprint.push('f'),
        _ => {}
    }
    peer.send(&evidence).await?;
    if fault == Fault::None {
        assert!(peer.read::<Promoted>().await?.promoted);
        peer.send(&Confirmed { confirmed: true }).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_local_companion_binds_the_return_to_the_approved_voter_and_cleanup() {
    for fault in [
        Fault::None,
        Fault::Enrolment,
        Fault::StaleWatermark,
        Fault::EarlierSender,
        Fault::Issuer,
    ] {
        let lone = held_return::held_lone(Frozen::default()).await;
        let (_work, cut, winner, published, executions) =
            held_return::held_publication(&lone).await;
        let expected = Expected::of(&cut, winner, &published.receipt)
            .unwrap()
            .holding(published.held.as_ref());
        let lost = lost_voter(&published, &cut, &expected).unwrap().unwrap();
        let watch = held_return::Watch {
            held: published.held.as_ref().unwrap(),
            executions: &executions,
            old_epoch: expected.epoch,
        };
        let mut report = Report::default();
        let mut session = Session::open(&published, &cut, &expected).await.unwrap();
        // This fixture does not have a qualified lab profile. The real entry
        // must never turn that absence into a synthetic clock qualification.
        assert!(require_lab_profile(&session, &mut report).await.is_err());
        let (source, target) = UnixStream::pair().unwrap();
        let (result, exchange) = tokio::join!(
            session.returned(
                &lost,
                Some(&watch),
                ReturnCommands::Nodes,
                &mut report,
                Some(Companion(BufReader::new(target)))
            ),
            simulated(Companion(BufReader::new(source)), fault)
        );
        exchange.unwrap();
        match fault {
            Fault::None => {
                result.unwrap();
                assert_eq!(report.get("guest_return_confirmed"), Some("true"));
                assert_eq!(report.get("held_return_checkpoints"), Some("5"));
                assert_eq!(
                    report.get("return_lost_earlier_incarnation_refusals"),
                    Some("4")
                );
                assert_eq!(
                    report.get("return_lost_new_incarnation_controls"),
                    Some("4")
                );
            }
            Fault::Enrolment => {
                assert_eq!(
                    result,
                    refuse("companion join differs from the approved return")
                );
                assert_eq!(
                    actor(&session.row(lost.node.previous.node_id).unwrap()),
                    lost.node.previous
                );
            }
            _ => {
                assert_eq!(
                    result,
                    refuse("companion evidence differs from the quarantined row or issuer")
                );
                assert_eq!(
                    session
                        .row(lost.node.previous.node_id)
                        .unwrap()
                        .cluster
                        .state,
                    NodeState::Joining
                );
            }
        }
        session.close().await.unwrap();
    }
}
