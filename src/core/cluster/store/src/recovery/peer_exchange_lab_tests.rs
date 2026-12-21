//! Proof 8 across two processes and two machines (D119, D120, D123, D124).
//!
//! This is a test-only, opt-in rehearsal. Two independently launched test
//! processes, one per disposable guest, each own one survivor's store file
//! and run the `peer_exchange` protocol over enrolled mutual TLS against
//! the one peer they are told to dial. Recovery is entered only through the
//! test-only [`RecoveryEntry::Enabled`] gate; [`RECOVERY_ENTRY`] stays
//! disabled and no production code, protocol or trust rule changes.
//!
//! Three ignored entries and the local regressions:
//!
//! - `lab_prepare` writes two private fixture directories, `lower` and
//!   `higher`, below a new directory named by `CANAVERAL_LAB_PREPARE_DIR`.
//!   Each holds only its own survivor's store file, its own leaf key and
//!   certificate, the other survivor's leaf certificate as the enrolled
//!   pin, the fixture CA certificate (never its key) and its own signed
//!   approval. Everything is generated here, ephemeral, and written
//!   owner-only (directories 0700, files 0600). For the optional `return`
//!   phase it also records the higher survivor's own leaf key as its
//!   enrolment key in both frozen stores, and writes certificates for the
//!   same leaf keys under the identities of the published epoch, plus, on
//!   the higher side only, a spare key that no store enrolled. No private
//!   key is in two directories.
//! - `lab_worker` runs one side from one fixture directory. The phase is
//!   `claim` (both sides self-pledge, the claims race, the higher side
//!   converts durably with its reply lost, prints a fixed marker and
//!   parks), `export` (higher side only, no network: a cold process that
//!   writes a consistent copy of its converted store as `export.db`, which
//!   the operator carries to the lower side as `selected.db`, as the
//!   frozen image recovery selects), `restart` (a cold process: the old
//!   epoch is refused, the higher side serves a fresh authenticated replay
//!   twice, and only the lower side collects the receipts. Once the lower
//!   side has durably recorded the higher receipt it names that exact
//!   receipt over the enrolled channel and the higher side confirms it; only
//!   then does the higher side print a second marker and park, for the
//!   driver to end it. The lower side then seeds from `selected.db` and
//!   publishes a verified image), `reopen` (both sides, cold processes, no
//!   network, after that second death: the surrendered store still cannot
//!   vote or help the old epoch, and the winner starts its published store
//!   afresh as the sole voter) or, optionally after those on both sides,
//!   `return` (cold processes again: the converted higher survivor rejoins
//!   the lower survivor's published store as its next incarnation over a
//!   new enrolled channel, behind cleanup-gated rejoin; see [`ret`]). Run
//!   `return` once, with the environment of `restart` and
//!   `CANAVERAL_LAB_PHASE=return`, on both guests. Every phase starts cold
//!   from the fixture directory alone, so a guest may restart between any
//!   two of them.
//! - `lab_address_policy` and `local_loopback_rehearsal_of_proof_eight`
//!   check the address policy and run the same phases over loopback
//!   with the exact higher process killed at each of its markers.
//!   `local_loopback_return_of_the_converted_survivor` then runs `return`,
//!   and `lab_return_materials_bind_the_committed_enrolment` checks what
//!   prepare writes for it.
//!
//! Environment of `lab_worker` (the command line is the test binary with
//! `--ignored --exact <path> --nocapture`):
//!
//! - `CANAVERAL_LAB_DIR`: the side's fixture directory
//! - `CANAVERAL_LAB_BIND`: the exact IPv4 `address:port` to listen on
//!   (not for `export` or `reopen`)
//! - `CANAVERAL_LAB_PEER`: the exact IPv4 `address:port` of the only peer
//!   (not for `export` or `reopen`)
//! - `CANAVERAL_LAB_PHASE`: `claim`, `export`, `restart`, `reopen` or `return`
//! - `CANAVERAL_LAB_DEADLINE_SECS`: overall bound, default 120, at most 600
//! - `CANAVERAL_LAB_PARK_SECS`: how long the higher side parks after the
//!   marker, default 300, at most 900
//!
//! Both addresses must be loopback or in the pinned Lima user-v2 network
//! (192.168.104.0/24), with a port of 1024 or more.
//! Every wait is bounded and every failure ends the process with a fixed
//! code. Lines name the role, a fixed event, the boot clock and UTC time,
//! never an identity, path, key, receipt or approval.

use super::deployed_copy::rejoin_stage::lab_bridge;
use super::intake::{approval, sign, NOW};
use super::*;
use crate::recovery::peer_exchange::{
    enrolled_transport, leaf_key, marker, Endpoint, ExchangeError, Reply, ReplyFate, Request,
    Served,
};
use crate::replication::{Peer, PeerIdentity};
use base64::Engine as _;
use canaveral_domain::SignedRecoveryApproval;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

const WORKER_TEST: &str = "recovery::tests::publish::peer_exchange_lab::lab_worker";
const MARKER: &str = "LAB-MARKER higher-converted-durable";
const CONFIRMED_MARKER: &str = "LAB-MARKER higher-receipt-confirmed";
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
const LOWER_INCARNATION: u64 = 3;
const HIGHER_INCARNATION: u64 = 5;
const REFUSAL: &str = "already-surrendered";

const MANIFEST: &str = "manifest.json";
const STORE: &str = "store.db";
const SELECTED: &str = "selected.db";
const EXPORT: &str = "export.db";
const LEAF_KEY: &str = "leaf.key";
const LEAF: &str = "leaf.der";
const PEER_LEAF: &str = "peer-leaf.der";
const AUTHORITY: &str = "ca.der";
const APPROVAL: &str = "approval.json";
// Written for the optional `return` phase: the same leaf key under the
// identities of the published epoch, and for the higher side a spare key
// that nobody enrolled.
const RETURN_LEAF: &str = "return-leaf.der";
const RETURN_JOIN: &str = "return-join.der";
const RETURN_NEXT: &str = "return-next.der";
const SPARE_KEY: &str = "return-spare.key";
const SPARE: &str = "return-spare.der";
const FILES: [&str; 14] = [
    MANIFEST,
    STORE,
    SELECTED,
    EXPORT,
    LEAF_KEY,
    LEAF,
    PEER_LEAF,
    AUTHORITY,
    APPROVAL,
    RETURN_LEAF,
    RETURN_JOIN,
    RETURN_NEXT,
    SPARE_KEY,
    SPARE,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Lower,
    Higher,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Lower => "lower",
            Self::Higher => "higher",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    role: Role,
    local: StoreMarker,
    own: PeerIdentity,
    peer: PeerIdentity,
}

/// Fail with a fixed code and nothing else, so no value reaches a log.
fn check(ok: bool, code: &str) {
    if !ok {
        panic!("lab check failed: {code}");
    }
}

fn must<T, E>(result: Result<T, E>, code: &str) -> T {
    match result {
        Ok(value) => value,
        Err(_) => panic!("lab check failed: {code}"),
    }
}

/// One line, with the boot clock where the platform has one and UTC.
fn log(role: Role, event: &str) {
    let boot = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|text| text.split_whitespace().next().map(str::to_owned))
        .unwrap_or_else(|| "na".to_owned());
    let utc = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| format!("{}.{:03}", time.as_secs(), time.subsec_millis()))
        .unwrap_or_else(|_| "na".to_owned());
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "LAB {} {event} boot={boot} utc={utc}", role.name());
    let _ = out.flush();
}

/// The only addresses a lab endpoint may bind or dial: IPv4 loopback or a
/// Lima private lab network, on an unprivileged fixed port.
fn lab_address(text: &str) -> Result<SocketAddr, &'static str> {
    let address: SocketAddr = text.parse().map_err(|_| "address-malformed")?;
    let SocketAddr::V4(v4) = address else {
        return Err("address-not-ipv4");
    };
    let lab = matches!(v4.ip().octets(), [192, 168, 104, 1..=254]);
    if !(v4.ip().is_loopback() || lab) {
        return Err("address-not-lab");
    }
    if v4.port() < 1024 {
        return Err("port-not-fixed");
    }
    Ok(address)
}

fn environment(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) => value,
        Err(_) => panic!("lab check failed: {name} is not set"),
    }
}

fn seconds(name: &str, default: u64, most: u64) -> Duration {
    let value = std::env::var(name)
        .ok()
        .map(|text| text.parse::<u64>().unwrap_or(0))
        .unwrap_or(default);
    check(value > 0 && value <= most, "duration-out-of-range");
    Duration::from_secs(value)
}

// ---------------------------------------------------------------- files

fn private_directory(path: &Path) {
    must(
        std::fs::DirBuilder::new().mode(0o700).create(path),
        "directory-create",
    );
}

fn private_file(path: &Path, bytes: &[u8]) {
    let mut file = must(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path),
        "file-create",
    );
    must(file.write_all(bytes), "file-write");
    must(file.sync_all(), "file-sync");
}

/// A regular, owner-only file of a fixture directory.
fn private_read(directory: &Path, name: &str) -> Vec<u8> {
    let path = directory.join(name);
    let meta = must(std::fs::symlink_metadata(&path), "file-missing");
    check(
        meta.file_type().is_file() && meta.mode() & 0o177 == 0,
        "file-not-private",
    );
    must(std::fs::read(path), "file-read")
}

// ----------------------------------------------------------- certificates

fn issuer() -> CertifiedIssuer<'static, KeyPair> {
    let mut parameters = CertificateParams::default();
    parameters.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    parameters
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Canaveral recovery lab CA");
    CertifiedIssuer::self_signed(parameters, KeyPair::generate().unwrap()).unwrap()
}

fn certificate(
    authority: &CertifiedIssuer<'_, KeyPair>,
    identity: PeerIdentity,
    key: &KeyPair,
) -> CertificateDer<'static> {
    let mut parameters = CertificateParams::new(vec![identity.certificate_dns_name()]).unwrap();
    parameters
        .subject_alt_names
        .push(SanType::URI(identity.certificate_uri().try_into().unwrap()));
    parameters.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ClientAuth,
        ExtendedKeyUsagePurpose::ServerAuth,
    ];
    parameters.signed_by(key, authority).unwrap().der().clone()
}

// ---------------------------------------------------------------- prepare

/// Write the two per-side fixture directories below the new `root`.
async fn prepare(root: &Path) {
    let (lower, higher, intent) = pair().await;
    let mut competing = intent.clone();
    competing.candidate = higher.local.node_id;
    competing.approval_id = Uuid::from_u128(78);
    let chosen = sign(approval(&intent));
    let competing = sign(approval(&competing));

    let authority = issuer();
    let identities = [
        PeerIdentity::from_marker(lower.local, LOWER_INCARNATION),
        PeerIdentity::from_marker(higher.local, HIGHER_INCARNATION),
    ];
    let keys = [KeyPair::generate().unwrap(), KeyPair::generate().unwrap()];
    let leaves = [
        certificate(&authority, identities[0], &keys[0]),
        certificate(&authority, identities[1], &keys[1]),
    ];
    // The higher survivor's committed enrolment key is its own leaf key.
    // Both frozen stores record it, so the selected image and the store
    // published from it do too.
    lab_bridge::bind_enrolment(
        &[&lower, &higher],
        lower.membership().log_id().unwrap(),
        higher.local.node_id,
        &must(leaf_key(&leaves[1]), "leaf-key"),
    );
    let published = ret::identities(lower.local, higher.local);
    let spare = KeyPair::generate().unwrap();

    private_directory(root);
    for (index, role, survivor, signed) in [
        (0, Role::Lower, &lower, &chosen),
        (1, Role::Higher, &higher, &competing),
    ] {
        let directory = root.join(role.name());
        private_directory(&directory);
        let manifest = Manifest {
            role,
            local: survivor.local,
            own: identities[index],
            peer: identities[1 - index],
        };
        let write = |name: &str, bytes: &[u8]| private_file(&directory.join(name), bytes);
        write(MANIFEST, &serde_json::to_vec(&manifest).unwrap());
        write(STORE, &frozen_bytes(survivor));
        write(LEAF_KEY, &keys[index].serialize_der());
        write(LEAF, leaves[index].as_ref());
        write(PEER_LEAF, leaves[1 - index].as_ref());
        // The CA certificate only. Its key is dropped with this function.
        write(AUTHORITY, authority.der().as_ref());
        write(APPROVAL, &serde_json::to_vec(signed).unwrap());
        match role {
            Role::Lower => write(
                RETURN_LEAF,
                certificate(&authority, published.leader, &keys[0]).as_ref(),
            ),
            Role::Higher => {
                write(
                    RETURN_JOIN,
                    certificate(&authority, published.join, &keys[1]).as_ref(),
                );
                write(
                    RETURN_NEXT,
                    certificate(&authority, published.next, &keys[1]).as_ref(),
                );
                write(SPARE_KEY, &spare.serialize_der());
                write(
                    SPARE,
                    certificate(&authority, published.join, &spare).as_ref(),
                );
            }
        }
    }
}

#[tokio::test]
#[ignore = "opt-in lab rehearsal: set CANAVERAL_LAB_PREPARE_DIR"]
async fn lab_prepare() {
    let root = PathBuf::from(environment("CANAVERAL_LAB_PREPARE_DIR"));
    check(root.is_absolute(), "prepare-dir-not-absolute");
    check(
        root.parent().is_some_and(Path::is_dir) && root.symlink_metadata().is_err(),
        "prepare-dir-not-new",
    );
    prepare(&root).await;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "LAB prepared fixtures=2");
    let _ = out.flush();
}

// ----------------------------------------------------------------- worker

struct Fixture {
    directory: PathBuf,
    manifest: Manifest,
    approval: SignedRecoveryApproval,
    /// Unix seconds for approval windows: the fixed test time, or the wall
    /// clock for genuine approvals.
    now: u64,
}

impl Fixture {
    fn load(directory: &Path) -> Self {
        Self::load_at(directory, NOW)
    }

    fn load_at(directory: &Path, now: u64) -> Self {
        let meta = must(std::fs::symlink_metadata(directory), "fixture-missing");
        check(
            meta.file_type().is_dir() && meta.mode() & 0o077 == 0,
            "fixture-not-private",
        );
        for entry in must(std::fs::read_dir(directory), "fixture-list") {
            let name = must(entry, "fixture-list").file_name();
            check(
                // The store's own sidecars and the publication directory and its
                // witness appear once the store has run; no other file may.
                name.to_str().is_some_and(|name| {
                    FILES.contains(&name)
                        || name.starts_with(STORE)
                        || name.starts_with(TARGET_DIRECTORY)
                }),
                "fixture-unexpected-file",
            );
        }
        let manifest: Manifest = must(
            serde_json::from_slice(&private_read(directory, MANIFEST)),
            "manifest",
        );
        let approval = must(
            serde_json::from_slice(&private_read(directory, APPROVAL)),
            "approval",
        );
        check(
            manifest.own == PeerIdentity::from_marker(manifest.local, manifest.own.incarnation)
                && manifest.own.incarnation != 0,
            "manifest-identity",
        );
        Self {
            directory: directory.to_owned(),
            manifest,
            approval,
            now,
        }
    }

    fn role(&self) -> Role {
        self.manifest.role
    }

    fn store(&self) -> PathBuf {
        self.directory.join(STORE)
    }

    fn local(&self) -> StoreMarker {
        self.manifest.local
    }

    fn peer(&self) -> StoreMarker {
        marker(self.manifest.peer)
    }

    fn endpoint(&self, listener: TcpListener, peer: SocketAddr) -> Endpoint {
        let der = |name: &str| CertificateDer::from(private_read(&self.directory, name));
        let key: PrivateKeyDer<'static> =
            PrivatePkcs8KeyDer::from(private_read(&self.directory, LEAF_KEY)).into();
        let pin = must(leaf_key(&der(PEER_LEAF)), "peer-pin");
        let transport = must(
            enrolled_transport(
                listener,
                der(AUTHORITY),
                der(LEAF),
                key,
                self.manifest.peer,
                pin,
            ),
            "transport",
        );
        must(
            Endpoint::new(
                transport,
                self.store(),
                self.local(),
                Peer {
                    identity: self.manifest.peer,
                    addresses: vec![peer],
                },
                EXCHANGE_TIMEOUT,
                self.now,
            ),
            "endpoint",
        )
    }
}

/// Wait, bounded, until the peer's port accepts a connection. The probe
/// carries no handshake; the serving side discards it and keeps listening.
async fn wait_for_peer(peer: SocketAddr, deadline: Instant) {
    loop {
        let probe = tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(peer)).await;
        if matches!(probe, Ok(Ok(_))) {
            return;
        }
        check(Instant::now() < deadline, "peer-unreachable");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Serve one authenticated request. Handshakes that fail, such as a probe
/// or a stranger, never reach the store; the wait stays inside the deadline.
/// `held` is the receipt a `Received` statement may confirm.
async fn serve(
    endpoint: &Endpoint,
    fate: ReplyFate,
    held: Option<&Receipt>,
    deadline: Instant,
) -> Served {
    loop {
        match endpoint.serve_with(fate.clone(), held).await {
            Ok(served) => return served,
            Err(ExchangeError::Transport(_) | ExchangeError::Timeout)
                if Instant::now() < deadline => {}
            Err(_) => panic!("lab check failed: serve"),
        }
    }
}

/// The old voter's ordinary entry refuses it and changes nothing.
async fn assert_old_epoch_refused(fixture: &Fixture) {
    let before = dump(&fixture.store());
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let options = ReplicationOptions::new(network.attach(fixture.manifest.own).unwrap());
    let opened = SqliteStore::open_replicated(fixture.store(), fixture.local(), options).await;
    check(
        opened.err() == Some(OpenError::RecoverySurrendered),
        "old-epoch-open-not-refused",
    );
    check(dump(&fixture.store()) == before, "old-epoch-open-wrote");
}

fn surrendered(fixture: &Fixture) -> bool {
    has_surrendered(&Connection::open(fixture.store()).unwrap()).unwrap()
}

fn bound(fixture_role: Role) -> (SocketAddr, SocketAddr) {
    let bind = must(
        lab_address(&environment("CANAVERAL_LAB_BIND")),
        "bind-address",
    );
    let peer = must(
        lab_address(&environment("CANAVERAL_LAB_PEER")),
        "peer-address",
    );
    check(bind != peer, "bind-equals-peer");
    log(fixture_role, &format!("endpoints bind={bind} peer={peer}"));
    (bind, peer)
}

/// Print one fixed marker and wait for the driver to end this process. A
/// worker that is not ended within the bound fails.
async fn park(marker: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{marker}");
    let _ = out.flush();
    drop(out);
    tokio::time::sleep(seconds("CANAVERAL_LAB_PARK_SECS", 300, 900)).await;
    panic!("lab check failed: park-expired");
}

async fn claim_phase(fixture: Fixture, bind: SocketAddr, peer: SocketAddr, deadline: Instant) {
    let role = fixture.role();
    // A successful TCP probe can precede accept(). Keep the listener
    // unbound until our own pledge is durable, then require the endpoint
    // to recover exactly that pledge before either side handles a claim.
    let own = must(
        intake(
            RecoveryEntry::Enabled,
            fixture.store(),
            fixture.local(),
            fixture.approval.clone(),
            None,
            fixture.now,
        )
        .await,
        "initial-pledge",
    );
    log(role, "pledged");
    let listener = must(TcpListener::bind(bind).await, "bind");
    let endpoint = fixture.endpoint(listener, peer);
    log(role, "listening");

    let pledge = must(endpoint.pledge(fixture.approval.clone()).await, "pledge");
    check(
        pledge == own
            && pledge.local == fixture.local()
            && pledge.intent.candidate == fixture.local().node_id,
        "pledge-shape",
    );

    let claim = async {
        wait_for_peer(peer, deadline).await;
        log(role, "claiming");
        let result = endpoint.claim().await;
        log(role, "claim-finished");
        result
    };
    match role {
        Role::Lower => {
            let (claim, served) =
                tokio::join!(claim, serve(&endpoint, ReplyFate::Send, None, deadline));
            // The higher survivor converted and its reply never arrived.
            check(
                matches!(claim, Err(ExchangeError::Transport(_))),
                "lower-claim-not-unanswered",
            );
            check(
                served.peer == fixture.peer()
                    && served.reply == Reply::Refused(REFUSAL.to_owned())
                    && served.delivered,
                "higher-claim-not-refused",
            );
            log(role, "higher-claim-refused");
            check(
                collected_receipts(fixture.store(), fixture.local())
                    .await
                    .err()
                    == Some(SurrenderError::IncompleteSurrenders),
                "lower-has-receipts-early",
            );
            log(role, "claim-unanswered-nothing-collected");
        }
        Role::Higher => {
            let (claim, served) =
                tokio::join!(claim, serve(&endpoint, ReplyFate::Lose, None, deadline));
            check(
                claim.err() == Some(ExchangeError::Refused(REFUSAL.to_owned())),
                "higher-claim-not-refused",
            );
            log(role, "own-claim-refused");
            check(
                served.peer == fixture.peer()
                    && !served.delivered
                    && matches!(&served.reply, Reply::Converted(receipt)
                        if receipt.local == fixture.local()
                            && receipt.intent.candidate == fixture.peer().node_id),
                "higher-did-not-convert",
            );
            check(surrendered(&fixture), "higher-not-durable");
            // Commit is durable. The harness ends this worker here, before
            // the winner records any receipt.
            log(role, "converted");
            park(MARKER).await;
        }
    }
}

/// The converted survivor cannot help the old epoch: it holds no receipts, will
/// not publish, has no target and cannot take its own approval in again, and
/// the old voter's entry is refused.
async fn assert_cannot_help(fixture: &Fixture) {
    check(
        collected_receipts(fixture.store(), fixture.local())
            .await
            .err()
            == Some(SurrenderError::ReceiptMismatch),
        "higher-collected",
    );
    check(
        publish(
            RecoveryEntry::Enabled,
            fixture.store(),
            fixture.local(),
            effect(),
        )
        .await
        .err()
            == Some(SurrenderError::ReceiptMismatch),
        "higher-published",
    );
    check(
        fixture
            .directory
            .join(TARGET_DIRECTORY)
            .symlink_metadata()
            .is_err(),
        "higher-has-target",
    );
    check(
        intake(
            RecoveryEntry::Enabled,
            fixture.store(),
            fixture.local(),
            fixture.approval.clone(),
            None,
            fixture.now,
        )
        .await
        .err()
            == Some(SurrenderError::ApprovalReplayed),
        "higher-own-approval-live",
    );
    assert_old_epoch_refused(fixture).await;
}

/// The candidate's publication, which is the same one every time.
async fn published(fixture: &Fixture) -> PublishReceipt {
    let published = must(
        publish(
            RecoveryEntry::Enabled,
            fixture.store(),
            fixture.local(),
            effect(),
        )
        .await,
        "publish",
    );
    check(
        published.marker.epoch == fixture.local().epoch + 1,
        "publish-epoch",
    );
    published
}

/// Start the published store in this process and require it to be the sole
/// voter of the new epoch.
async fn start_published(fixture: &Fixture, published: StoreMarker) {
    let target = must(publication_target(fixture.store()), "target");
    check(
        committed_epoch(&target) == published.epoch,
        "published-epoch",
    );
    let (_network, store) = start(&target, published).await;
    check(
        must(store.is_sole_voter().await, "sole-voter"),
        "not-sole-voter",
    );
    must(store.shutdown().await, "shutdown");
}

/// What the lower side does once the higher receipt is durable and confirmed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Winner {
    /// Seed from the carried frozen image and publish (the synthetic trial).
    Publishes,
    /// Stop here: the operator seeds and publishes from the exported images.
    Stops,
}

async fn restart_phase(
    fixture: Fixture,
    bind: SocketAddr,
    peer: SocketAddr,
    deadline: Instant,
    winner: Winner,
) {
    let role = fixture.role();
    // A cold start: only the files of the fixture directory survived.
    assert_old_epoch_refused(&fixture).await;
    log(role, "old-epoch-refused");
    let listener = must(TcpListener::bind(bind).await, "bind");
    let endpoint = fixture.endpoint(listener, peer);
    log(role, "listening");

    match role {
        Role::Higher => {
            check(surrendered(&fixture), "higher-not-durable");
            let first = serve(&endpoint, ReplyFate::Send, None, deadline).await;
            log(role, "replay-served");
            let second = serve(&endpoint, ReplyFate::Send, None, deadline).await;
            log(role, "replay-served");
            check(
                first == second
                    && first.delivered
                    && first.peer == fixture.peer()
                    && matches!(&first.reply, Reply::Converted(receipt)
                        if receipt.local == fixture.local()
                            && receipt.intent.candidate == fixture.peer().node_id),
                "replay-not-identical",
            );
            log(role, "replay-identical");

            // The lower side durably recorded the receipt it replayed and now
            // names it. Only this exact receipt, which this survivor issued,
            // is confirmed over the enrolled channel.
            let Reply::Converted(issued) = first.reply.clone() else {
                panic!("lab check failed: replay-not-converted");
            };
            let confirmation = serve(&endpoint, ReplyFate::Send, Some(&issued), deadline).await;
            check(
                confirmation.peer == fixture.peer()
                    && confirmation.reply == Reply::Confirmed(issued)
                    && confirmation.delivered,
                "receipt-not-confirmed",
            );
            log(role, "receipt-confirmed");

            assert_cannot_help(&fixture).await;
            log(role, "higher-cannot-publish");
            // Confirmed and checked. The harness ends this worker here for the
            // second time, before it is ever started again.
            park(CONFIRMED_MARKER).await;
        }
        Role::Lower => {
            let pledge = must(endpoint.pledge(fixture.approval.clone()).await, "pledge");
            log(role, "pledged");
            wait_for_peer(peer, deadline).await;
            let first = must(endpoint.claim().await, "replay-claim");
            let second = must(endpoint.claim().await, "replay-claim");
            check(
                first == second && first[0] == pledge,
                "replay-not-identical",
            );
            log(role, "replay-collected");
            check(
                collected_receipts(fixture.store(), fixture.local())
                    .await
                    .ok()
                    == Some(first.to_vec())
                    && first[1].local == fixture.peer()
                    && first[1].intent == pledge.intent,
                "receipts-not-durable",
            );
            // The higher receipt is durable here. Say so to its issuer over
            // the enrolled channel and require it to confirm that exact one.
            check(
                must(endpoint.confirm().await, "receipt-confirmation") == first[1],
                "confirmation-not-exact",
            );
            log(role, "receipt-confirmed");
            if winner == Winner::Stops {
                return;
            }

            // Seed from the other survivor's frozen log, publish once and
            // confirm the published image starts as the sole voter.
            let selected_directory = must(tempfile::tempdir(), "scratch");
            let selected = selected_directory.path().join(STORE);
            must(
                std::fs::write(&selected, private_read(&fixture.directory, SELECTED)),
                "scratch-write",
            );
            let mut prepared = must(
                prepare_seed(
                    fixture.store(),
                    fixture.local(),
                    &selected,
                    ReplayGate {
                        selected: PeerIdentity::from_marker(fixture.peer(), 1),
                        policy: Arc::new(ReplayPolicy),
                    },
                    RecoveryTiming {
                        ordinary_wait_ns: 10,
                        certified_hold_ns: 20,
                        slow_host_ppm: 1_000_000,
                        fast_controller_ppm: 1_000_000,
                        maintenance_stop_tail_ns: 2,
                    },
                    0,
                )
                .await,
                "seed-prepare",
            );
            check(
                must(prepared.journal(clock_sample(1, 0)).await, "seed-journal").is_none(),
                "seed-early",
            );
            let seeded = must(prepared.journal(clock_sample(1, 10)).await, "seed-journal");
            check(seeded.is_some(), "seed-not-ready");
            log(role, "seeded");
            let published = published(&fixture).await;
            let again = must(
                publish(
                    RecoveryEntry::Enabled,
                    fixture.store(),
                    fixture.local(),
                    effect(),
                )
                .await,
                "publish-again",
            );
            check(again == published, "publish-not-idempotent");
            start_published(&fixture, published.marker).await;
            log(role, "lower-published-verified");
        }
    }
}

/// Cold processes after the converted survivor was ended for the second
/// time, before `return`. Only files survived, and no network is used: the
/// surrendered store cannot vote or help the old epoch, and the winner's
/// published store starts afresh as the sole voter.
async fn reopen_phase(fixture: Fixture) {
    let role = fixture.role();
    match role {
        Role::Higher => {
            check(surrendered(&fixture), "higher-not-durable");
            log(role, "reopened-surrendered");
            assert_cannot_help(&fixture).await;
            log(role, "higher-cannot-help");
        }
        Role::Lower => {
            let published = published(&fixture).await;
            start_published(&fixture, published.marker).await;
            log(role, "winner-restarted");
        }
    }
}

/// The higher side's converted store as one consistent file, for the
/// operator to carry to the candidate as the selected frozen image.
fn export_phase(fixture: Fixture) {
    check(fixture.role() == Role::Higher, "export-not-higher");
    check(surrendered(&fixture), "higher-not-durable");
    write_export(&fixture);
}

/// One consistent, owner-only `export.db` of the side's store, which must
/// not exist yet.
fn write_export(fixture: &Fixture) {
    let role = fixture.role();
    let target = fixture.directory.join(EXPORT);
    check(target.symlink_metadata().is_err(), "export-exists");
    must(
        Connection::open(fixture.store())
            .unwrap()
            .execute("VACUUM INTO ?1", [target.to_str().unwrap()]),
        "export",
    );
    must(
        std::fs::set_permissions(&target, std::os::unix::fs::PermissionsExt::from_mode(0o600)),
        "export-mode",
    );
    log(role, "exported");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opt-in lab rehearsal: set CANAVERAL_LAB_DIR, _BIND, _PEER and _PHASE"]
async fn lab_worker() {
    let phase = environment("CANAVERAL_LAB_PHASE");
    let deadline = Instant::now() + seconds("CANAVERAL_LAB_DEADLINE_SECS", 120, 600);
    let fixture = Fixture::load(Path::new(&environment("CANAVERAL_LAB_DIR")));
    if phase == "export" {
        export_phase(fixture);
        return;
    }
    if phase == "reopen" {
        reopen_phase(fixture).await;
        return;
    }
    let (bind, peer) = bound(fixture.role());
    log(fixture.role(), &format!("start phase={phase}"));
    match phase.as_str() {
        "claim" => claim_phase(fixture, bind, peer, deadline).await,
        "restart" => restart_phase(fixture, bind, peer, deadline, Winner::Publishes).await,
        "return" => ret::phase(fixture, bind, peer, deadline).await,
        _ => panic!("lab check failed: phase"),
    }
}

#[path = "peer_exchange_pair_tests.rs"]
mod pair;
#[path = "peer_exchange_return_tests.rs"]
mod ret;

/// Prepare the pair trial's fixtures from a sibling input directory (see
/// [`pair`]). It touches no database and reads no key.
#[test]
#[ignore = "opt-in lab rehearsal: set CANAVERAL_LAB_PREPARE_DIR and CANAVERAL_LAB_PAIR_INPUT"]
fn lab_prepare_pair() {
    pair::prepare_entry();
}

/// One side of the pair trial from one fixture directory: `claim`, `restart`
/// or `reopen`. The same environment as `lab_worker`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opt-in lab rehearsal: set CANAVERAL_LAB_DIR, _BIND, _PEER and _PHASE"]
async fn lab_pair_worker() {
    pair::worker_entry().await;
}

// ------------------------------------------------------------ regression

#[test]
fn lab_address_policy() {
    for good in [
        "127.0.0.1:4000",
        "127.0.0.2:65535",
        "192.168.104.1:1024",
        "192.168.104.9:5000",
    ] {
        assert!(lab_address(good).is_ok(), "{good}");
    }
    for bad in [
        "0.0.0.0:4000",
        "10.0.0.1:4000",
        "8.8.8.8:4000",
        "192.168.104.0:4000",
        "192.168.104.255:4000",
        "192.168.105.2:4000",
        "192.168.106.1:4000",
        "192.168.1.1:4000",
        "192.169.105.1:4000",
        "[::1]:4000",
        "127.0.0.1:0",
        "127.0.0.1:80",
        "127.0.0.1",
        "localhost:4000",
        "",
    ] {
        assert!(lab_address(bad).is_err(), "{bad}");
    }
}

fn free_ports() -> (u16, u16) {
    let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let second = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    (
        first.local_addr().unwrap().port(),
        second.local_addr().unwrap().port(),
    )
}

fn worker(directory: &Path, phase: &str, bind: u16, peer: u16) -> tokio::process::Command {
    worker_of(WORKER_TEST, directory, phase, bind, peer)
}

fn worker_of(
    test: &str,
    directory: &Path,
    phase: &str,
    bind: u16,
    peer: u16,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            test,
            "--nocapture",
            "--test-threads=2",
        ])
        .env("CANAVERAL_LAB_DIR", directory)
        .env("CANAVERAL_LAB_BIND", format!("127.0.0.1:{bind}"))
        .env("CANAVERAL_LAB_PEER", format!("127.0.0.1:{peer}"))
        .env("CANAVERAL_LAB_PHASE", phase)
        .env("CANAVERAL_LAB_DEADLINE_SECS", "90")
        .env("CANAVERAL_LAB_PARK_SECS", "120")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    command
}

/// Every `LAB` line a worker printed, in order.
fn lab_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| line.starts_with("LAB"))
        .collect()
}

fn events<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    lines
        .iter()
        .filter_map(|line| line.split_whitespace().nth(2))
        .collect()
}

/// Reads a worker's lines until `stop` or its end, within a bound.
async fn read_until(child: &mut tokio::process::Child, stop: Option<&str>) -> (String, bool) {
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut text = String::new();
    let mut stopped = false;
    let bounded = tokio::time::timeout(Duration::from_secs(180), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            text.push_str(&line);
            text.push('\n');
            if stop == Some(line.as_str()) {
                stopped = true;
                return;
            }
        }
    })
    .await;
    assert!(bounded.is_ok(), "a worker did not finish in time");
    (text, stopped)
}

/// End the exact process this test spawned at its marker, as the lab driver
/// does: any other end, such as an exit or a timeout, fails. Returns its lines.
async fn end_at(mut child: tokio::process::Child, marker: &str) -> String {
    let (text, marked) = read_until(&mut child, Some(marker)).await;
    assert!(marked, "a worker never reached {marker}");
    child.kill().await.unwrap();
    assert!(!child.wait().await.unwrap().success());
    assert_eq!(text.lines().last(), Some(marker));
    text
}

async fn finish(mut child: tokio::process::Child) -> (String, bool) {
    let (text, _) = read_until(&mut child, None).await;
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("a worker did not exit")
        .unwrap();
    (text, status.success())
}

/// Each line is the role, one fixed event and the two clocks, and none
/// carries a path, key or identifier.
fn assert_clean_lines(text: &str, root: &Path) {
    assert!(!text.contains(root.to_str().unwrap()));
    for line in lab_lines(text) {
        if line == MARKER || line == CONFIRMED_MARKER {
            continue;
        }
        assert!(line.contains(" boot=") && line.contains(" utc="), "{line}");
        assert!(!line.contains("node-") && !line.contains("urn:"), "{line}");
    }
}

/// The first phase of proof eight over loopback and the operator's carry of
/// the converted store, with every assertion of the original rehearsal, on
/// fresh fixtures below `work`. Returns the lower and the higher fixture
/// directories, the higher side converted and ended with its reply lost.
async fn rehearse_to_claimed(work: &Path) -> (PathBuf, PathBuf) {
    let root = work.join("fixtures");
    prepare(&root).await;
    let (lower, higher) = (root.join("lower"), root.join("higher"));

    // Each side holds only its own material.
    for directory in [&lower, &higher] {
        assert_eq!(std::fs::metadata(directory).unwrap().mode() & 0o777, 0o700);
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            assert_eq!(entry.metadata().unwrap().mode() & 0o777, 0o600);
            assert!(FILES.contains(&entry.file_name().to_str().unwrap()));
        }
    }
    assert!(!lower.join(SELECTED).exists() && !higher.join(SELECTED).exists());
    assert_ne!(
        std::fs::read(lower.join(LEAF_KEY)).unwrap(),
        std::fs::read(higher.join(LEAF_KEY)).unwrap()
    );
    assert_eq!(
        std::fs::read(lower.join(PEER_LEAF)).unwrap(),
        std::fs::read(higher.join(LEAF)).unwrap()
    );
    assert_eq!(
        std::fs::read(lower.join(AUTHORITY)).unwrap(),
        std::fs::read(higher.join(AUTHORITY)).unwrap()
    );

    // Phase 1: both pledge, the claims race, the higher process converts
    // durably with its reply lost and is killed at its marker.
    let (lower_port, higher_port) = free_ports();
    let lower_child = worker(&lower, "claim", lower_port, higher_port)
        .spawn()
        .unwrap();
    let higher_child = worker(&higher, "claim", higher_port, lower_port)
        .spawn()
        .unwrap();
    let higher_text = end_at(higher_child, MARKER).await;
    let (lower_text, lower_ok) = finish(lower_child).await;
    assert!(lower_ok, "the lower worker failed");
    assert_clean_lines(&lower_text, work);
    assert_clean_lines(&higher_text, work);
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

    // The operator carries the converted store, exported by a cold higher
    // process, to the candidate as the selected frozen image.
    let mut export = worker(&higher, "export", 0, 0).spawn().unwrap();
    let (text, _) = read_until(&mut export, None).await;
    assert!(export.wait().await.unwrap().success());
    assert_clean_lines(&text, work);
    assert_eq!(events(&lab_lines(&text)), ["exported"]);
    let image = std::fs::read(higher.join(EXPORT)).unwrap();
    assert_eq!(
        std::fs::metadata(higher.join(EXPORT)).unwrap().mode() & 0o777,
        0o600
    );
    private_file(&lower.join(SELECTED), &image);
    (lower, higher)
}

/// Every phase up to the return, over loopback. Returns the lower and the
/// higher fixture directories, after the lower side published and both sides
/// reopened cold.
async fn rehearse_to_restart(work: &Path) -> (PathBuf, PathBuf) {
    let (lower, higher) = rehearse_to_claimed(work).await;

    // Phase 2: cold processes. The higher side proves the old epoch open is
    // refused and replays identically, then serves the lower side's
    // confirmation of the receipt it recorded and is ended a second time,
    // only after that; only the lower side publishes.
    let (lower_port, higher_port) = free_ports();
    let lower_child = worker(&lower, "restart", lower_port, higher_port)
        .spawn()
        .unwrap();
    let higher_child = worker(&higher, "restart", higher_port, lower_port)
        .spawn()
        .unwrap();
    let ((lower_text, lower_ok), higher_text) =
        tokio::join!(finish(lower_child), end_at(higher_child, CONFIRMED_MARKER));
    assert!(lower_ok, "the restarted lower worker failed");
    assert_clean_lines(&lower_text, work);
    assert_clean_lines(&higher_text, work);
    let lower_events = events(&lab_lines(&lower_text));
    let position = |event: &str| lower_events.iter().position(|seen| *seen == event);
    for event in [
        "old-epoch-refused",
        "replay-collected",
        "receipt-confirmed",
        "seeded",
        "lower-published-verified",
    ] {
        assert!(position(event).is_some(), "{event}");
    }
    assert!(position("replay-collected") < position("receipt-confirmed"));
    assert!(position("receipt-confirmed") < position("seeded"));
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

    // Phase 3: fresh processes on the same files after that death. Neither
    // opens a network: the surrendered store still cannot vote or help the
    // old epoch, and the winner's published store starts as the sole voter.
    let lower_child = worker(&lower, "reopen", 0, 0).spawn().unwrap();
    let higher_child = worker(&higher, "reopen", 0, 0).spawn().unwrap();
    let ((lower_text, lower_ok), (higher_text, higher_ok)) =
        tokio::join!(finish(lower_child), finish(higher_child));
    assert!(lower_ok && higher_ok, "a reopened worker failed");
    assert_clean_lines(&lower_text, work);
    assert_clean_lines(&higher_text, work);
    assert_eq!(events(&lab_lines(&lower_text)), ["winner-restarted"]);
    assert_eq!(
        events(&lab_lines(&higher_text)),
        ["reopened-surrendered", "higher-cannot-help"]
    );
    (lower, higher)
}

#[tokio::test]
async fn local_loopback_rehearsal_of_proof_eight() {
    let work = tempfile::tempdir().unwrap();
    let (lower, higher) = rehearse_to_restart(work.path()).await;
    assert!(higher.join("store.db").is_file() && !higher.join(TARGET_DIRECTORY).exists());
    assert!(lower.join(TARGET_DIRECTORY).exists());
}

#[tokio::test]
async fn local_loopback_higher_is_not_ended_on_a_receipt_it_did_not_issue() {
    let work = tempfile::tempdir().unwrap();
    let (lower, higher) = rehearse_to_claimed(work.path()).await;
    let (lower_port, higher_port) = free_ports();
    let higher_address = SocketAddr::from(([127, 0, 0, 1], higher_port));
    // Its expected failure is a panic message nobody needs in a test log.
    let higher_child = worker(&higher, "restart", higher_port, lower_port)
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    // This test plays the lower side with its real fixture, so that only the
    // confirmation differs from the genuine one.
    let fixture = Fixture::load(&lower);
    let listener = TcpListener::bind(("127.0.0.1", lower_port)).await.unwrap();
    let endpoint = fixture.endpoint(listener, higher_address);
    let pledge = endpoint.pledge(fixture.approval.clone()).await.unwrap();
    wait_for_peer(higher_address, Instant::now() + Duration::from_secs(60)).await;
    let first = endpoint.claim().await.unwrap();
    assert_eq!(first, endpoint.claim().await.unwrap());
    assert_eq!(first[0], pledge);

    // The lower side's own receipt is a valid receipt, but not the higher
    // survivor's. The higher process refuses it and must not be parked.
    let (peer, reply) = endpoint
        .exchange(&Request::Received(pledge.clone()))
        .await
        .unwrap();
    assert_eq!(peer, fixture.peer());
    assert_eq!(
        reply,
        Reply::Refused(refusal_reason(SurrenderError::ReceiptMismatch).to_owned())
    );
    let (text, ok) = finish(higher_child).await;
    assert!(!ok, "the higher worker went on after a wrong confirmation");
    assert!(!text.contains("LAB-MARKER"), "{text}");
    let seen = events(&lab_lines(&text));
    assert!(seen.contains(&"replay-identical"), "{seen:?}");
    assert!(!seen.contains(&"receipt-confirmed"), "{seen:?}");
    assert!(!seen.contains(&"higher-cannot-publish"), "{seen:?}");
}

/// The events of a worker's lines, without the handshakes a probe or a
/// refused channel makes the leader log in no fixed number.
fn steady(output: &str) -> Vec<&str> {
    events(&lab_lines(output))
        .into_iter()
        .filter(|event| *event != "handshake-refused")
        .collect()
}

#[tokio::test]
async fn local_loopback_return_of_the_converted_survivor() {
    let work = tempfile::tempdir().unwrap();
    let (lower, higher) = rehearse_to_restart(work.path()).await;

    // Cold processes again, on the same two participants and stores.
    let (lower_port, higher_port) = free_ports();
    let lower_child = worker(&lower, "return", lower_port, higher_port)
        .spawn()
        .unwrap();
    let higher_child = worker(&higher, "return", higher_port, lower_port)
        .spawn()
        .unwrap();
    let ((lower_text, lower_ok), (higher_text, higher_ok)) =
        tokio::join!(finish(lower_child), finish(higher_child));
    assert!(lower_ok && higher_ok, "a returning worker failed");
    assert_clean_lines(&lower_text, work.path());
    assert_clean_lines(&higher_text, work.path());
    for line in lab_lines(&lower_text)
        .into_iter()
        .chain(lab_lines(&higher_text))
    {
        // Nothing a log filter would take for a credential or a name.
        for word in ["key", "identity", "token", "secret", "credential", "BEGIN"] {
            assert!(
                !line.to_lowercase().contains(&word.to_lowercase()),
                "{line}"
            );
        }
    }
    assert_eq!(
        steady(&lower_text),
        [
            "endpoints",
            "start",
            "published-opened",
            "listening",
            "frame-claim-refused",
            "join-refused",
            "join-refused",
            "join-refused",
            "joined",
            "quarantine-restart-verified",
            "cleanup-refused",
            "cleanup-refused",
            "cleanup-refused",
            "promoted",
            "promotion-restart-verified",
            "report-applied",
            "return-verified",
        ]
    );
    // The old epoch's channel, the unenrolled one, the next incarnation's
    // before its join and the earlier incarnation's afterwards never reached
    // the store; the probe may have made one more.
    let handshakes = events(&lab_lines(&lower_text))
        .into_iter()
        .filter(|event| *event == "handshake-refused")
        .count();
    assert!(handshakes >= 4, "{handshakes}");
    assert_eq!(
        steady(&higher_text),
        [
            "endpoints",
            "start",
            "old-epoch-refused",
            "old-epoch-channel-refused",
            "unenrolled-channel-refused",
            "frame-claim-refused",
            "current-epoch-offer-refused",
            "later-epoch-offer-refused",
            "recorded-mesh-offer-refused",
            "early-channel-refused",
            "joined",
            "sender-cleanup-refused",
            "stale-cleanup-refused",
            "wrong-enrolment-cleanup-refused",
            "promoted",
            "earlier-channel-refused",
            "report-applied",
            "own-store-unchanged",
            "returned",
        ]
    );

    // The converted survivor checked its own store is exactly what it was, and
    // the lower survivor's published store records the next incarnation.
    let target = publication_target(lower.join(STORE)).unwrap();
    let id = Uuid::from_u128(SOURCE);
    let row = nodes(&target).remove(&id).unwrap();
    assert_eq!(row.cluster.incarnation, 2);
    assert_eq!(row.cluster.state, canaveral_domain::NodeState::Active);
    assert!(!row.cluster.roles.control && row.cluster.control_ca.is_none());

    // The return is one-shot: the node is promoted, so it is not rehearsable.
    let (lower_port, higher_port) = free_ports();
    // Its expected refusal is a panic message nobody needs in a test log.
    let again = worker(&lower, "return", lower_port, higher_port)
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (_, again_ok) = finish(again).await;
    assert!(!again_ok);
}

#[tokio::test]
async fn lab_return_materials_bind_the_committed_enrolment() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("fixtures");
    prepare(&root).await;
    let (lower, higher) = (root.join("lower"), root.join("higher"));
    let der = |directory: &Path, name: &str| {
        CertificateDer::from(std::fs::read(directory.join(name)).unwrap())
    };
    let spki = |directory: &Path, name: &str| leaf_key(&der(directory, name)).unwrap();

    // The frozen rows of both stores record the higher survivor's own leaf.
    let enrolment = base64::engine::general_purpose::STANDARD.encode(spki(&higher, LEAF));
    for directory in [&lower, &higher] {
        let row = nodes(&directory.join(STORE))
            .remove(&Uuid::from_u128(SOURCE))
            .unwrap();
        assert_eq!(
            row.cluster.identity.enrolment_public_key.as_deref(),
            Some(enrolment.as_str())
        );
    }
    assert_ne!(spki(&higher, LEAF), spki(&lower, LEAF));

    // Each key serves only the certificates of its own survivor, and the
    // spare key is none that any store enrolled.
    for name in [RETURN_JOIN, RETURN_NEXT] {
        assert_eq!(spki(&higher, name), spki(&higher, LEAF));
    }
    assert_eq!(spki(&lower, RETURN_LEAF), spki(&lower, LEAF));
    assert_ne!(spki(&higher, SPARE), spki(&higher, LEAF));
    assert_ne!(spki(&higher, SPARE), spki(&lower, LEAF));
    let keys: Vec<_> = [&lower, &higher]
        .iter()
        .flat_map(|directory| {
            [LEAF_KEY, SPARE_KEY]
                .into_iter()
                .filter_map(|name| std::fs::read(directory.join(name)).ok())
        })
        .collect();
    assert_eq!(keys.len(), 3);
    for (index, key) in keys.iter().enumerate() {
        assert!(keys[index + 1..].iter().all(|other| other != key));
    }
    assert!(!lower.join(SPARE_KEY).exists() && !lower.join(RETURN_JOIN).exists());
    assert!(!higher.join(RETURN_LEAF).exists());
}
