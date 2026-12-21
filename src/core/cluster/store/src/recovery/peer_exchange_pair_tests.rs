//! The store-test worker half of the Linux pair trial (D106 item 8).
//!
//! This is a test-only, opt-in variant of the `peer_exchange_lab` rehearsal
//! for a pair of disposable private copies of actual four-voter stores, with
//! genuine lab CLI approvals. It reuses the claim and restart phases of that
//! rehearsal and **stops before seed and publish**: the operator seeds and
//! publishes from the two exported cold images, with the real profile and
//! clock. The synthetic trial is unchanged.
//!
//! Two ignored entries, both in the parent module:
//!
//! - `lab_prepare_pair` reads one explicit input directory,
//!   `CANAVERAL_LAB_PAIR_INPUT` (absolute, mode 0700, holding exactly
//!   `lower.identity.json`, `higher.identity.json`, `lower.approval.json` and
//!   `higher.approval.json`, each a regular 0600 file), and writes a new
//!   private directory, `CANAVERAL_LAB_PREPARE_DIR`, with a `lower` and a
//!   `higher` fixture directory. An identity file is the daemon's
//!   `identity.json` (`installationId`, `nodeId`, `epoch`, `replicated`
//!   true); an approval file is the CLI's `SignedRecoveryApproval`. Each
//!   side's directory holds its manifest (initial deployed incarnation 1),
//!   an ephemeral leaf key and certificate, the other side's leaf
//!   certificate as the enrolled pin, the ephemeral fixture CA certificate
//!   (never its key) and its own approval, byte for byte. It reads no other
//!   file, no deployment key and no database, and writes no `store.db`: the
//!   operator stages each cold `store.db` (regular, 0600) into its own side
//!   only. Roles are fixed by sorted node ID; the lower ID is `lower`.
//! - `lab_pair_worker` runs `claim`, `restart` or `reopen` for one side,
//!   with the environment of `lab_worker`, and the wall clock for approval
//!   windows. Its events and markers are those of `lab_worker`. `restart`
//!   ends on the lower side once the higher receipt is durable and
//!   confirmed. `reopen` (cold, no network) checks the old epoch is refused
//!   on both sides, that the higher side still cannot help, that the lower
//!   side still holds both receipts and has no publication target, and then
//!   writes each store as `export.db` (the event `exported`). New event on
//!   the lower side: `lower-receipts-durable`.
//!
//! Every approval must be live at the wall clock of every phase, so the
//! operator signs one with a window covering the whole trial.

use super::*;
use canaveral_domain::{ApprovalWindow, RecoveryApproval};
use std::collections::BTreeSet;

const INCARNATION: u64 = 1;
const INPUT_NAMES: [&str; 4] = [
    "lower.identity.json",
    "higher.identity.json",
    "lower.approval.json",
    "higher.approval.json",
];
/// Files a pair fixture must not hold: they belong to other trials or to a
/// later step.
const FOREIGN: [&str; 6] = [
    SELECTED,
    RETURN_LEAF,
    RETURN_JOIN,
    RETURN_NEXT,
    SPARE_KEY,
    SPARE,
];
const MOST_INPUT_BYTES: u64 = 64 * 1024;

fn wall() -> u64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .unwrap_or(0);
    check(seconds > 0, "wall-clock");
    seconds
}

/// The daemon's replicated `identity.json`: three identity fields and the
/// replication flag, and nothing else.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplicaMarker {
    installation_id: Uuid,
    node_id: Uuid,
    epoch: u64,
    replicated: bool,
}

/// A regular, owner-only, bounded file of the input directory.
fn read_input(directory: &Path, name: &str) -> Result<Vec<u8>, &'static str> {
    let path = directory.join(name);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "pair-input-missing-file")?;
    if !(meta.file_type().is_file() && meta.mode() & 0o177 == 0 && meta.len() <= MOST_INPUT_BYTES) {
        return Err("pair-input-file-not-private");
    }
    std::fs::read(path).map_err(|_| "pair-input-missing-file")
}

struct Inputs {
    markers: [StoreMarker; 2],
    approvals: [Vec<u8>; 2],
}

/// Read and cross-check the four input files, and nothing else.
fn read_inputs(input: &Path, now: u64) -> Result<Inputs, &'static str> {
    let meta = std::fs::symlink_metadata(input).map_err(|_| "pair-input-missing")?;
    if !(meta.file_type().is_dir() && meta.mode() & 0o077 == 0) {
        return Err("pair-input-not-private");
    }
    for entry in std::fs::read_dir(input).map_err(|_| "pair-input-missing")? {
        let name = entry.map_err(|_| "pair-input-missing")?.file_name();
        if !name
            .to_str()
            .is_some_and(|name| INPUT_NAMES.contains(&name))
        {
            return Err("pair-input-unexpected-file");
        }
    }
    let identity = |name: &str| -> Result<StoreMarker, &'static str> {
        let replica: ReplicaMarker =
            serde_json::from_slice(&read_input(input, name)?).map_err(|_| "pair-identity")?;
        if !replica.replicated {
            return Err("pair-identity");
        }
        Ok(StoreMarker {
            installation_id: replica.installation_id,
            node_id: replica.node_id,
            epoch: replica.epoch,
        })
    };
    let markers = [
        identity("lower.identity.json")?,
        identity("higher.identity.json")?,
    ];
    let [lower, higher] = markers;
    if lower.installation_id != higher.installation_id || lower.epoch != higher.epoch {
        return Err("pair-identity-mixed");
    }
    if lower.node_id >= higher.node_id {
        return Err("pair-roles");
    }
    let approvals = [
        read_input(input, "lower.approval.json")?,
        read_input(input, "higher.approval.json")?,
    ];
    let signed = [
        SignedRecoveryApproval::from_json(&approvals[0]).map_err(|_| "pair-approval")?,
        SignedRecoveryApproval::from_json(&approvals[1]).map_err(|_| "pair-approval")?,
    ];
    let survivors: BTreeSet<Uuid> = [lower.node_id, higher.node_id].into();
    for (marker, signed) in markers.iter().zip(&signed) {
        let approval = &signed.approval;
        if approval.installation_id != marker.installation_id
            || approval.epoch != marker.epoch
            || marker.epoch.checked_add(1) != Some(approval.new_epoch)
        {
            return Err("pair-approval-identity");
        }
        if approval.candidate != marker.node_id {
            return Err("pair-approval-candidate");
        }
        let alive: BTreeSet<Uuid> = approval
            .voters
            .difference(&approval.lost)
            .copied()
            .collect();
        if !approval.lost.is_subset(&approval.voters) || alive != survivors {
            return Err("pair-approval-roster");
        }
        if approval.window(now) != ApprovalWindow::Valid {
            return Err("pair-approval-window");
        }
    }
    let (first, second) = (&signed[0].approval, &signed[1].approval);
    if first.voters != second.voters
        || first.lost != second.lost
        || first.lost_hosts != second.lost_hosts
        || first.activation != second.activation
        || first.nonce == second.nonce
    {
        return Err("pair-approval-mixed");
    }
    Ok(Inputs { markers, approvals })
}

/// Validate everything first, then write the two fixture directories below
/// the new `root`. No database is written or read.
pub(super) fn prepare_pair(input: &Path, root: &Path, now: u64) -> Result<(), &'static str> {
    if !(input.is_absolute() && root.is_absolute()) {
        return Err("pair-path-not-absolute");
    }
    if root.starts_with(input)
        || input.starts_with(root)
        || !root.parent().is_some_and(Path::is_dir)
        || root.symlink_metadata().is_ok()
    {
        return Err("pair-root-not-new");
    }
    let inputs = read_inputs(input, now)?;

    let authority = issuer();
    let identities = inputs
        .markers
        .map(|marker| PeerIdentity::from_marker(marker, INCARNATION));
    let keys = [KeyPair::generate().unwrap(), KeyPair::generate().unwrap()];
    let leaves = [
        certificate(&authority, identities[0], &keys[0]),
        certificate(&authority, identities[1], &keys[1]),
    ];
    private_directory(root);
    for (index, role) in [Role::Lower, Role::Higher].into_iter().enumerate() {
        let directory = root.join(role.name());
        private_directory(&directory);
        let manifest = Manifest {
            role,
            local: inputs.markers[index],
            own: identities[index],
            peer: identities[1 - index],
        };
        let write = |name: &str, bytes: &[u8]| private_file(&directory.join(name), bytes);
        write(MANIFEST, &serde_json::to_vec(&manifest).unwrap());
        write(LEAF_KEY, &keys[index].serialize_der());
        write(LEAF, leaves[index].as_ref());
        write(PEER_LEAF, leaves[1 - index].as_ref());
        // The CA certificate only. Its key is dropped with this function.
        write(AUTHORITY, authority.der().as_ref());
        write(APPROVAL, &inputs.approvals[index]);
    }
    Ok(())
}

pub(super) fn prepare_entry() {
    let root = PathBuf::from(environment("CANAVERAL_LAB_PREPARE_DIR"));
    let input = PathBuf::from(environment("CANAVERAL_LAB_PAIR_INPUT"));
    if let Err(code) = prepare_pair(&input, &root, wall()) {
        panic!("lab check failed: {code}");
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "LAB prepared fixtures=2");
    let _ = out.flush();
}

// ----------------------------------------------------------------- worker

/// A pair fixture, loaded with the wall clock. Every check here runs before
/// the store is opened, so a mixed-up directory changes nothing.
fn pair_fixture(directory: &Path) -> Fixture {
    let fixture = Fixture::load_at(directory, wall());
    let manifest = &fixture.manifest;
    let store = must(
        std::fs::symlink_metadata(fixture.store()),
        "pair-store-missing",
    );
    check(
        store.file_type().is_file() && store.mode() & 0o177 == 0,
        "pair-store-not-private",
    );
    for name in FOREIGN {
        check(
            directory.join(name).symlink_metadata().is_err(),
            "pair-foreign-file",
        );
    }
    check(
        manifest.own.incarnation == INCARNATION && manifest.peer.incarnation == INCARNATION,
        "pair-incarnation",
    );
    let sorted = match manifest.role {
        Role::Lower => manifest.own.node_id < manifest.peer.node_id,
        Role::Higher => manifest.own.node_id > manifest.peer.node_id,
    };
    check(sorted, "pair-roles");
    let approval = &fixture.approval.approval;
    check(
        approval.candidate == manifest.local.node_id
            && approval.installation_id == manifest.local.installation_id
            && approval.epoch == manifest.local.epoch
            && manifest.peer.installation_id == manifest.local.installation_id
            && manifest.peer.epoch == manifest.local.epoch,
        "pair-approval-not-own",
    );
    fixture
}

/// Cold, no network, after the second death of the higher side. Nothing is
/// seeded or published; both stores are written out as `export.db`.
async fn reopen(fixture: Fixture) {
    let role = fixture.role();
    match role {
        Role::Higher => {
            check(surrendered(&fixture), "higher-not-durable");
            log(role, "reopened-surrendered");
            assert_cannot_help(&fixture).await;
            log(role, "higher-cannot-help");
        }
        Role::Lower => {
            assert_old_epoch_refused(&fixture).await;
            let receipts = must(
                collected_receipts(fixture.store(), fixture.local()).await,
                "lower-receipts-lost",
            );
            check(
                receipts.len() == 2
                    && receipts[0].local == fixture.local()
                    && receipts[1].local == fixture.peer()
                    && receipts[1].intent == receipts[0].intent,
                "lower-receipts-shape",
            );
            check(
                fixture
                    .directory
                    .join(TARGET_DIRECTORY)
                    .symlink_metadata()
                    .is_err(),
                "lower-has-target",
            );
            log(role, "lower-receipts-durable");
        }
    }
    write_export(&fixture);
}

pub(super) async fn worker_entry() {
    let phase = environment("CANAVERAL_LAB_PHASE");
    check(
        ["claim", "restart", "reopen"].contains(&phase.as_str()),
        "phase",
    );
    let deadline = Instant::now() + seconds("CANAVERAL_LAB_DEADLINE_SECS", 120, 600);
    let fixture = pair_fixture(Path::new(&environment("CANAVERAL_LAB_DIR")));
    if phase == "reopen" {
        reopen(fixture).await;
        return;
    }
    let (bind, peer) = bound(fixture.role());
    log(fixture.role(), &format!("start phase={phase}"));
    match phase.as_str() {
        "claim" => claim_phase(fixture, bind, peer, deadline).await,
        _ => restart_phase(fixture, bind, peer, deadline, Winner::Stops).await,
    }
}

// ------------------------------------------------------------- regression

const PAIR_WORKER_TEST: &str = "recovery::tests::publish::peer_exchange_lab::lab_pair_worker";

fn pair_worker(directory: &Path, phase: &str, bind: u16, peer: u16) -> tokio::process::Command {
    worker_of(PAIR_WORKER_TEST, directory, phase, bind, peer)
}

/// Genuine-form approval for `candidate`, with a window around the wall
/// clock, signed by the lab operator key.
fn wall_approval(
    intent: &Intent,
    candidate: Uuid,
    nonce: u128,
    now: u64,
) -> SignedRecoveryApproval {
    let mut intent = intent.clone();
    intent.candidate = candidate;
    intent.approval_id = Uuid::from_u128(nonce);
    let mut approval = approval(&intent);
    approval.created_at = now - 10;
    approval.expires_at = now + 600;
    sign(approval)
}

/// The four input files, as values a test can spoil.
#[derive(Clone)]
struct Sample {
    identities: [serde_json::Value; 2],
    approvals: [SignedRecoveryApproval; 2],
}

impl Sample {
    fn write(&self, directory: &Path) {
        private_directory(directory);
        for (name, bytes) in [
            (
                INPUT_NAMES[0],
                serde_json::to_vec(&self.identities[0]).unwrap(),
            ),
            (
                INPUT_NAMES[1],
                serde_json::to_vec(&self.identities[1]).unwrap(),
            ),
            (
                INPUT_NAMES[2],
                serde_json::to_vec(&self.approvals[0]).unwrap(),
            ),
            (
                INPUT_NAMES[3],
                serde_json::to_vec(&self.approvals[1]).unwrap(),
            ),
        ] {
            private_file(&directory.join(name), &bytes);
        }
    }

    /// Re-sign an approval after a change, so only that change is wrong.
    fn change(&mut self, side: usize, edit: impl FnOnce(&mut RecoveryApproval)) {
        edit(&mut self.approvals[side].approval);
        self.approvals[side] = sign(self.approvals[side].approval.clone());
    }
}

/// Two frozen four-voter stores of one installation, and the input a lab
/// operator would hand over for them.
async fn sample(now: u64) -> (Sample, [Vec<u8>; 2]) {
    let (lower, higher, intent) = pair().await;
    let identity = |survivor: &Survivor| {
        let mut replica = serde_json::to_value(survivor.local).unwrap();
        replica["replicated"] = true.into();
        replica
    };
    let sample = Sample {
        identities: [identity(&lower), identity(&higher)],
        approvals: [
            wall_approval(&intent, lower.local.node_id, 77, now),
            wall_approval(&intent, higher.local.node_id, 78, now),
        ],
    };
    (sample, [frozen_bytes(&lower), frozen_bytes(&higher)])
}

fn stage(root: &Path, images: &[Vec<u8>; 2]) {
    for (role, image) in ["lower", "higher"].into_iter().zip(images) {
        private_file(&root.join(role).join(STORE), image);
    }
}

#[tokio::test]
async fn pair_prepare_writes_one_side_of_material_and_no_database() {
    let work = tempfile::tempdir().unwrap();
    let now = wall();
    let (sample, _) = sample(now).await;
    let input = work.path().join("input");
    sample.write(&input);
    let before: Vec<_> = INPUT_NAMES
        .iter()
        .map(|name| std::fs::read(input.join(name)).unwrap())
        .collect();
    let root = work.path().join("fixtures");
    prepare_pair(&input, &root, now).unwrap();

    assert_eq!(std::fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
    let names = [
        "approval.json",
        "ca.der",
        "leaf.der",
        "leaf.key",
        "manifest.json",
        "peer-leaf.der",
    ];
    for role in ["lower", "higher"] {
        let directory = root.join(role);
        assert_eq!(std::fs::metadata(&directory).unwrap().mode() & 0o777, 0o700);
        let mut seen: Vec<String> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                assert_eq!(entry.metadata().unwrap().mode() & 0o777, 0o600);
                entry.file_name().into_string().unwrap()
            })
            .collect();
        seen.sort();
        assert_eq!(seen, names, "{role}");
    }
    let read = |role: &str, name: &str| std::fs::read(root.join(role).join(name)).unwrap();
    // The approvals are the CLI's bytes, and each side holds only its own.
    assert_eq!(read("lower", APPROVAL), before[2]);
    assert_eq!(read("higher", APPROVAL), before[3]);
    assert_ne!(read("lower", LEAF_KEY), read("higher", LEAF_KEY));
    assert_eq!(read("lower", PEER_LEAF), read("higher", LEAF));
    assert_eq!(read("higher", PEER_LEAF), read("lower", LEAF));
    assert_eq!(read("lower", AUTHORITY), read("higher", AUTHORITY));
    // The input is untouched.
    for (name, bytes) in INPUT_NAMES.iter().zip(&before) {
        assert_eq!(&std::fs::read(input.join(name)).unwrap(), bytes);
    }
    // A cold pair fixture loads, but only once its store is staged.
    let lower = Fixture::load_at(&root.join("lower"), now);
    let higher = Fixture::load_at(&root.join("higher"), now);
    assert_eq!(lower.role(), Role::Lower);
    assert_eq!(higher.role(), Role::Higher);
    assert_eq!(lower.manifest.own.incarnation, 1);
    assert_eq!(higher.manifest.peer, lower.manifest.own);
    assert_eq!(lower.manifest.peer, higher.manifest.own);
    assert_eq!(lower.approval.approval.candidate, lower.local().node_id);
    assert_eq!(higher.approval.approval.candidate, higher.local().node_id);
    assert!(!lower.store().exists() && !higher.store().exists());
    // A second prepare onto the same root is refused.
    assert_eq!(prepare_pair(&input, &root, now), Err("pair-root-not-new"));
}

#[tokio::test]
async fn pair_prepare_refuses_mixed_or_malformed_input_and_writes_nothing() {
    let now = wall();
    let (base, _) = sample(now).await;
    type Spoil = fn(&mut Sample);
    let cases: [(&str, Spoil, &str); 15] = [
        ("roles-swapped", |s| s.identities.swap(0, 1), "pair-roles"),
        (
            "same-node",
            |s| s.identities[1] = s.identities[0].clone(),
            "pair-roles",
        ),
        (
            "other-installation",
            |s| s.identities[1]["installationId"] = Uuid::from_u128(0xfeed).to_string().into(),
            "pair-identity-mixed",
        ),
        (
            "other-epoch",
            |s| s.identities[1]["epoch"] = 9.into(),
            "pair-identity-mixed",
        ),
        (
            "not-replicated",
            |s| s.identities[0]["replicated"] = false.into(),
            "pair-identity",
        ),
        (
            "unknown-identity-field",
            |s| s.identities[0]["key"] = "x".into(),
            "pair-identity",
        ),
        (
            "approvals-swapped",
            |s| s.approvals.swap(0, 1),
            "pair-approval-candidate",
        ),
        (
            "approval-other-installation",
            |s| s.change(1, |a| a.installation_id = Uuid::from_u128(0xfeed)),
            "pair-approval-identity",
        ),
        (
            "approval-other-epoch",
            |s| s.change(0, |a| a.epoch += 1),
            "pair-approval-identity",
        ),
        (
            "approval-new-epoch",
            |s| s.change(0, |a| a.new_epoch += 1),
            "pair-approval-identity",
        ),
        (
            "approval-third-candidate",
            |s| s.change(0, |a| a.candidate = Uuid::from_u128(0xfeed)),
            "pair-approval-candidate",
        ),
        (
            "approval-roster-differs",
            |s| {
                s.change(1, |a| {
                    a.lost_hosts.insert(Uuid::from_u128(0xfeed));
                })
            },
            "pair-approval-mixed",
        ),
        (
            "approval-survivors-not-the-pair",
            |s| {
                for side in 0..2 {
                    s.change(side, |a| a.lost.clear());
                }
            },
            "pair-approval-roster",
        ),
        (
            "approval-nonce-reused",
            |s| {
                let nonce = s.approvals[0].approval.nonce;
                s.change(1, |a| a.nonce = nonce);
            },
            "pair-approval-mixed",
        ),
        (
            "approval-expired",
            |s| s.change(1, |a| a.expires_at = a.created_at + 1),
            "pair-approval-window",
        ),
    ];
    for (name, spoil, code) in cases {
        let work = tempfile::tempdir().unwrap();
        let mut sample = base.clone();
        spoil(&mut sample);
        let input = work.path().join("input");
        sample.write(&input);
        let root = work.path().join("fixtures");
        assert_eq!(prepare_pair(&input, &root, now), Err(code), "{name}");
        assert!(root.symlink_metadata().is_err(), "{name} wrote");
    }
    // Directory and file form.
    let build = |work: &Path| {
        let input = work.join("input");
        base.write(&input);
        input
    };
    let refuse = |work: &Path, input: &Path, code: &str| {
        assert_eq!(
            prepare_pair(input, &work.join("fixtures"), now),
            Err(code),
            "{code}"
        );
        assert!(work.join("fixtures").symlink_metadata().is_err());
    };
    let permit = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap()
    };
    for (extra, code) in [
        ("leaf.key", "pair-input-unexpected-file"),
        ("store.db", "pair-input-unexpected-file"),
    ] {
        let work = tempfile::tempdir().unwrap();
        let input = build(work.path());
        std::fs::write(input.join(extra), b"x").unwrap();
        refuse(work.path(), &input, code);
    }
    let work = tempfile::tempdir().unwrap();
    let input = build(work.path());
    std::fs::remove_file(input.join(INPUT_NAMES[3])).unwrap();
    refuse(work.path(), &input, "pair-input-missing-file");

    let work = tempfile::tempdir().unwrap();
    let input = build(work.path());
    permit(&input, 0o755);
    refuse(work.path(), &input, "pair-input-not-private");

    let work = tempfile::tempdir().unwrap();
    let input = build(work.path());
    permit(&input.join(INPUT_NAMES[2]), 0o644);
    refuse(work.path(), &input, "pair-input-file-not-private");

    let work = tempfile::tempdir().unwrap();
    let input = build(work.path());
    std::fs::remove_file(input.join(INPUT_NAMES[0])).unwrap();
    std::os::unix::fs::symlink(input.join(INPUT_NAMES[1]), input.join(INPUT_NAMES[0])).unwrap();
    refuse(work.path(), &input, "pair-input-file-not-private");

    let work = tempfile::tempdir().unwrap();
    let input = build(work.path());
    let nested = input.join("nested");
    assert_eq!(prepare_pair(&input, &nested, now), Err("pair-root-not-new"));
    assert_eq!(
        prepare_pair(Path::new("input"), &work.path().join("fixtures"), now),
        Err("pair-path-not-absolute")
    );
}

/// The whole pair trial over loopback with every assertion of the original
/// rehearsal that applies before seeding: it stops there and exports.
#[tokio::test]
async fn local_loopback_pair_trial_stops_before_seed_and_exports_both_images() {
    let work = tempfile::tempdir().unwrap();
    let now = wall();
    let (sample, images) = sample(now).await;
    let input = work.path().join("input");
    sample.write(&input);
    let root = work.path().join("fixtures");
    prepare_pair(&input, &root, now).unwrap();
    stage(&root, &images);
    let (lower, higher) = (root.join("lower"), root.join("higher"));
    let cold_lower = dump(&lower.join(STORE));

    // Claim: both self-pledge, the higher reply is withheld, the higher
    // process is ended at its marker.
    let (lower_port, higher_port) = free_ports();
    let lower_child = pair_worker(&lower, "claim", lower_port, higher_port)
        .spawn()
        .unwrap();
    let higher_child = pair_worker(&higher, "claim", higher_port, lower_port)
        .spawn()
        .unwrap();
    let higher_text = end_at(higher_child, MARKER).await;
    let (lower_text, lower_ok) = finish(lower_child).await;
    assert!(lower_ok, "the lower worker failed");
    assert_clean_lines(&lower_text, work.path());
    assert_clean_lines(&higher_text, work.path());
    assert_eq!(
        events(&lab_lines(&lower_text)),
        [
            "endpoints",
            "start",
            "pledged",
            "listening",
            "claiming",
            "claim-finished",
            "higher-claim-refused",
            "claim-unanswered-nothing-collected",
        ]
    );
    assert_eq!(
        events(&lab_lines(&higher_text)),
        [
            "endpoints",
            "start",
            "pledged",
            "listening",
            "claiming",
            "claim-finished",
            "own-claim-refused",
            "converted",
        ]
    );
    assert_ne!(dump(&lower.join(STORE)), cold_lower);

    // Restart: cold. The old epoch is refused on both, the higher side
    // replays the exact receipt twice and confirms the lower side's record,
    // and is ended a second time. The lower side stops there.
    let (lower_port, higher_port) = free_ports();
    let lower_child = pair_worker(&lower, "restart", lower_port, higher_port)
        .spawn()
        .unwrap();
    let higher_child = pair_worker(&higher, "restart", higher_port, lower_port)
        .spawn()
        .unwrap();
    let ((lower_text, lower_ok), higher_text) =
        tokio::join!(finish(lower_child), end_at(higher_child, CONFIRMED_MARKER));
    assert!(lower_ok, "the restarted lower worker failed");
    assert_clean_lines(&lower_text, work.path());
    assert_clean_lines(&higher_text, work.path());
    assert_eq!(
        events(&lab_lines(&lower_text)),
        [
            "endpoints",
            "start",
            "old-epoch-refused",
            "listening",
            "pledged",
            "replay-collected",
            "receipt-confirmed",
        ]
    );
    assert_eq!(
        events(&lab_lines(&higher_text)),
        [
            "endpoints",
            "start",
            "old-epoch-refused",
            "listening",
            "replay-served",
            "replay-served",
            "replay-identical",
            "receipt-confirmed",
            "higher-cannot-publish",
        ]
    );
    for side in [&lower, &higher] {
        assert!(!side.join(TARGET_DIRECTORY).exists(), "seeded or published");
        assert!(!side.join(SELECTED).exists());
    }

    // Reopen: cold, no network. Each store is exported.
    let lower_child = pair_worker(&lower, "reopen", 0, 0).spawn().unwrap();
    let higher_child = pair_worker(&higher, "reopen", 0, 0).spawn().unwrap();
    let ((lower_text, lower_ok), (higher_text, higher_ok)) =
        tokio::join!(finish(lower_child), finish(higher_child));
    assert!(lower_ok && higher_ok, "a reopened worker failed");
    assert_clean_lines(&lower_text, work.path());
    assert_clean_lines(&higher_text, work.path());
    assert_eq!(
        events(&lab_lines(&lower_text)),
        ["lower-receipts-durable", "exported"]
    );
    assert_eq!(
        events(&lab_lines(&higher_text)),
        ["reopened-surrendered", "higher-cannot-help", "exported"]
    );
    for side in [&lower, &higher] {
        let export = side.join(EXPORT);
        assert_eq!(std::fs::metadata(&export).unwrap().mode() & 0o777, 0o600);
        assert!(!side.join(TARGET_DIRECTORY).exists());
        // The image is the store as it stands, in one file.
        assert_eq!(dump(&export), dump(&side.join(STORE)));
    }
    let local = |side: &Path| Fixture::load_at(side, now).local();
    let receipts = collected_receipts(lower.join(EXPORT), local(&lower))
        .await
        .unwrap();
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[1].local, local(&higher));
    assert!(has_surrendered(&Connection::open(higher.join(EXPORT)).unwrap()).unwrap());
}

#[tokio::test]
async fn local_loopback_pair_worker_refuses_a_mixed_up_directory_before_touching_a_store() {
    let work = tempfile::tempdir().unwrap();
    let now = wall();
    let (sample, images) = sample(now).await;
    let input = work.path().join("input");
    sample.write(&input);
    let root = work.path().join("fixtures");
    prepare_pair(&input, &root, now).unwrap();
    stage(&root, &images);
    let (lower, higher) = (root.join("lower"), root.join("higher"));
    let cold = [dump(&lower.join(STORE)), dump(&higher.join(STORE))];

    let fails = |directory: PathBuf, phase: &'static str| async move {
        let (first, second) = free_ports();
        let child = pair_worker(&directory, phase, first, second)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (text, ok) = finish(child).await;
        assert!(!ok, "{phase} accepted a spoiled directory");
        assert!(lab_lines(&text)
            .iter()
            .all(|line| !line.contains("pledged")));
    };
    // The other side's approval.
    let swapped = tempfile::tempdir().unwrap();
    let mixed = swapped.path().join("lower");
    std::fs::create_dir(&mixed).unwrap();
    std::fs::set_permissions(&mixed, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    for name in [MANIFEST, STORE, LEAF_KEY, LEAF, PEER_LEAF, AUTHORITY] {
        private_file(&mixed.join(name), &std::fs::read(lower.join(name)).unwrap());
    }
    private_file(
        &mixed.join(APPROVAL),
        &std::fs::read(higher.join(APPROVAL)).unwrap(),
    );
    fails(mixed.clone(), "claim").await;
    fails(mixed, "restart").await;
    // The other side's manifest under this side's approval.
    let crossed = swapped.path().join("higher");
    std::fs::create_dir(&crossed).unwrap();
    std::fs::set_permissions(
        &crossed,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    for name in [STORE, LEAF_KEY, LEAF, PEER_LEAF, AUTHORITY, APPROVAL] {
        private_file(
            &crossed.join(name),
            &std::fs::read(higher.join(name)).unwrap(),
        );
    }
    private_file(
        &crossed.join(MANIFEST),
        &std::fs::read(lower.join(MANIFEST)).unwrap(),
    );
    fails(crossed, "claim").await;
    // An unstaged store, a foreign file and a phase this trial lacks.
    let bare = swapped.path().join("bare");
    std::fs::create_dir(&bare).unwrap();
    std::fs::set_permissions(&bare, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    for name in [MANIFEST, LEAF_KEY, LEAF, PEER_LEAF, AUTHORITY, APPROVAL] {
        private_file(&bare.join(name), &std::fs::read(lower.join(name)).unwrap());
    }
    fails(bare.clone(), "claim").await;
    private_file(&bare.join(STORE), &images[0]);
    private_file(&bare.join(SELECTED), &images[1]);
    fails(bare, "claim").await;
    fails(lower.clone(), "export").await;
    fails(lower.clone(), "return").await;
    assert_eq!(dump(&lower.join(STORE)), cold[0]);
    assert_eq!(dump(&higher.join(STORE)), cold[1]);
}
