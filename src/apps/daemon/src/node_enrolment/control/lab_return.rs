//! The Linux daemon side of the controlled D106 return trial on the
//! disposable lab guests: a control-only `c2`, after an actual power-off,
//! returns to the surviving `c1` as the node it enrolled as, over a genuine
//! authenticated connection, while a private store test binary on `c1` runs
//! the committed `Join` and `Promote` (D32, D119, D122, D123, D124).
//!
//! Everything here compiles only into a Linux test binary built with
//! `native-host-fixture`, and both entries are `#[ignore]`. Nothing here is
//! part of a shipping build, adds a shipping wire or storage format, enables
//! recovery or opens a gate. It adds no control API and restores no role. Each
//! entry refuses to start unless all of these hold: the explicit lab value in
//! [`LAB_ENV`] for that guest, the exact Lima hostname, the root-owned, empty,
//! mode 0600 marker the operator puts on a disposable lab guest, the
//! unprivileged daemon user, the two lab addresses in [`C1_ENV`] and
//! [`C2_ENV`], and the daemon state directory's own lock, so no regular
//! daemon runs there. It reads the local provisioning and control CA in
//! place and never writes to those files or opens the installed store.
//!
//! Two entries, one per fresh guest, started by the operator:
//!
//! 1. `c1`, as the daemon user: [`c1_return_trial`]. It validates the store
//!    test's committed identity against this guest's own replica and control
//!    CA, waits for `c2` on the private TLS port [`PORT`], mediates the
//!    exchange below to the store test binary over a Unix socket, and issues
//!    the test-only certificate.
//! 2. `c2`, as the daemon user: [`c2_return_trial`]. It proves the enrolment
//!    key of its own stopped replica's provisioning on the same TLS stream,
//!    reports an empty cleanup and confirms the result.
//!
//! The authenticated connection. `c2` dials `c1` with no client certificate,
//! as a returning node must: its old certificate and mesh key are revoked or
//! from an older epoch. `c2` pins the server instead. The leaf must chain to
//! the one control CA that `c2`'s own last admitted checkpoint recorded for
//! the one other voter, and must name that voter (the join path's
//! `pinned_voter`). `c1` serves with its own control CA, loaded from the
//! installed `control-ca.json`. Every message that follows is bound to that
//! TLS stream with the same exporter the enrolment protocol uses. The claim
//! carries the node's last incarnation, epoch, enrolment key (as the CSR the
//! enrolment protocol uses) and a fresh mesh key generated in memory on `c2`.
//! The claim is signed with the enrolment key over the exporter and the claim
//! (`verify_csr`'s proof). Both the claim and cleanup also require fresh
//! mesh key confirmation on this connection. The cleanup report is signed over the exporter, the
//! challenge that `c1` issued and the report, so it answers that challenge on
//! that stream only. The confirmation is signed the same way.
//!
//! Local protocol on `c1`, newline-delimited JSON, at most [`LOCAL_LIMIT`]
//! bytes a frame, over [`SOCKET`] in the same-user mode 0700 directory
//! [`TRIAL_DIR`], one connection from the same user only:
//!
//! ```text
//! store -> c1  {"installation","epoch":2,"leader","issuer","previous","enrolment"}
//! c1 -> store  RejoinRequest, with the genuine original epoch Some(1)
//! store -> c1  {"node","ledgerRevision","revocationsThrough"}
//! c1 -> c2     the same challenge, over TLS
//! c2 -> c1     RejoinCleanup, bound to the challenge and the stream
//! c1 -> store  {"sender","cleanup","certificate"}
//! store -> c1  {"promoted":true}
//! c1 -> c2     {"promoted":true}; c2 -> c1 the signed confirmation
//! c1 -> store  {"confirmed":true}
//! ```
//!
//! Stand-ins and limits. The certificate is issued from `c1`'s own installed
//! control CA for the returning incarnation, enrolment and fresh mesh key so the
//! store's `IssuedRejoinCertificate` precondition holds. It lives only in
//! `c1`'s memory, is never sent to `c2`, any member or a Raft peer, and is
//! dropped once the store reports the promotion. `c2`'s empty report rests on
//! the operator's preflight file [`CLEAN_FILE`] for this boot, because `c2` is
//! control-only with no workload, attachment or mesh to inspect. The report's
//! watermark is `c2`'s in-memory trial watermark taken from `c1`'s challenge.
//! It refreshes no production mesh.

use super::*;
use canaveral_store::StoreMarker;
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, BufReader},
    net::{
        unix::{OwnedReadHalf, OwnedWriteHalf},
        UnixListener,
    },
    time::{timeout, timeout_at},
};

/// The explicit lab value each entry requires, per guest role.
const LAB_ENV: &str = "CVL_TEST_PHASE1_RETURN";
const VALUE_C1: &str = "disposable-c1-only";
const VALUE_C2: &str = "disposable-c2-only";
const HOST_C1: &str = "lima-cvl-lab-c1";
const HOST_C2: &str = "lima-cvl-lab-c2";
const C1_ENV: &str = "CVL_RETURN_C1";
const C2_ENV: &str = "CVL_RETURN_C2";
const MARKER: &str = "/etc/canaveral-lab-guest";
/// The private test-only TLS port `c1` listens on, on its lab address.
const PORT: u16 = 18467;
/// The installed daemon user's state directory on the lab guests. Only the
/// replica provisioning and the control CA are read, and only in memory.
const STATE: &str = "/var/lib/canaveral-core";
const TRIAL_DIR: &str = "/var/lib/canaveral-core/return-trial";
const SOCKET: &str = "/var/lib/canaveral-core/return-trial/store.sock";
/// The operator's preflight report for `c2`'s current boot.
const CLEAN_FILE: &str = "/run/cvl-return-trial/return-clean.json";
/// The epoch a recovery started, which the store test must name.
const RECOVERY_EPOCH: u64 = 2;
/// How long the test-only certificate lives. It is never delivered.
const CERTIFICATE_SECONDS: u64 = 600;
/// The most one local frame holds, without its newline.
const LOCAL_LIMIT: usize = 64 * 1024;

/// How long `c1` waits for the local store test to connect and say who
/// returns.
const STORE_WAIT: Duration = Duration::from_secs(480);
/// How long `c1` then waits for `c2`, from the store test's first frame.
const RETURN_WAIT: Duration = Duration::from_secs(300);
/// How long `c1` waits for the store's challenge after the join request.
const CHALLENGE_WAIT: Duration = Duration::from_secs(120);
/// How long `c1` waits for the store's promotion, which includes any mesh
/// drain (over 20 seconds).
const PROMOTE_WAIT: Duration = Duration::from_secs(180);
/// How long `c1` waits for one frame of `c2` once `c2` is connected.
const C2_STEP: Duration = Duration::from_secs(60);
/// How long `c1` waits for a stray connection's claim.
const CLAIM_WAIT: Duration = Duration::from_secs(20);
/// How long `c2` keeps dialing `c1`.
const DIAL_WAIT: Duration = Duration::from_secs(300);
/// How long `c2` waits for the challenge, which covers `c1`'s `Join`.
const CHALLENGE_C2_WAIT: Duration = Duration::from_secs(180);
/// How long `c2` waits for the outcome, which covers `c1`'s promotion.
const OUTCOME_C2_WAIT: Duration = Duration::from_secs(300);
const LOCAL_WRITE: Duration = Duration::from_secs(30);

const LABEL_CLAIM: &str = "canaveral-d106-return/claim/1";
const LABEL_CLEANUP: &str = "canaveral-d106-return/cleanup/1";
const LABEL_CONFIRMATION: &str = "canaveral-d106-return/confirmation/1";

/// Refuse to run anywhere but the marked, disposable, named lab guest with
/// the explicit value for its role.
fn guest(hostname: &str, value: &str) {
    assert_eq!(
        std::env::var(LAB_ENV).as_deref(),
        Ok(value),
        "the explicit lab value is not set for this guest"
    );
    assert_eq!(
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .unwrap()
            .trim(),
        hostname,
        "this is not the named lab guest"
    );
    let marker = std::fs::symlink_metadata(MARKER).expect("no lab guest marker");
    assert!(
        marker.is_file() && marker.uid() == 0 && marker.mode() & 0o7777 == 0o600,
        "the lab guest marker is not a root-owned 0600 file"
    );
    assert_eq!(marker.len(), 0, "the lab guest marker is not empty");
}

/// The two lab addresses, distinct and on the lab network.
fn addresses() -> (Ipv4Addr, Ipv4Addr) {
    let read = |name: &str| -> Ipv4Addr {
        let value = std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        let address: Ipv4Addr = value
            .parse()
            .unwrap_or_else(|_| panic!("{name} is not an IPv4 address"));
        assert!(
            matches!(address.octets(), [192, 168, 104, 1..=254]),
            "{name} is not on the lab network"
        );
        address
    };
    let (c1, c2) = (read(C1_ENV), read(C2_ENV));
    assert_ne!(c1, c2, "the two lab addresses are the same");
    (c1, c2)
}

fn local_boot() -> Uuid {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("the boot id is unreadable")
        .trim()
        .parse()
        .expect("the boot id is not a UUID")
}

// ---------------------------------------------------------------------------
// Stream-bound messages.
// ---------------------------------------------------------------------------

/// What `c2` claims, signed over the TLS exporter. The CSR carries the same
/// enrolment key, with its own signature, as in the enrolment protocol.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Claim {
    installation_id: Uuid,
    /// The epoch the node last ran in.
    epoch: u64,
    /// The incarnation the node last ran as.
    node: NodeActor,
    enrolment_public_key: String,
    mesh_public_key: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Hello {
    claim: Claim,
    csr: String,
    proof: String,
}

/// The store's answer to `Join`, for the next incarnation. `c1` hands it to
/// `c2` unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Challenge {
    node: NodeActor,
    ledger_revision: u64,
    revocations_through: u64,
}

/// This lab protocol only supports the empty control-only case. A report
/// with even one remaining resource cannot decode. The store independently
/// decodes the wire fields into its own records and checks the ledger.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EmptyCleanup {
    node: NodeActor,
    mesh_public_key: String,
    enrolment_public_key: String,
    ledger_revision: u64,
    revocations_through: u64,
    executions: [(); 0],
    ephemeral: [(); 0],
    attached: [(); 0],
    stale_copies: [(); 0],
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Report {
    mesh_tag: String,
    cleanup: EmptyCleanup,
    proof: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Outcome {
    promoted: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Confirmation {
    node: NodeActor,
    promoted: bool,
    proof: String,
}

/// The 64 bytes a signature covers: the stream's exporter and the hash of the
/// purpose and message.
fn bound_input<T: Serialize + ?Sized>(
    exporter: &[u8; 32],
    label: &str,
    message: &T,
) -> Result<[u8; 64], Failure> {
    let bytes = serde_json::to_vec(&(label, message)).map_err(|_| crypto_error())?;
    Ok(proof_input(exporter, &bytes))
}

fn sign_bound<T: Serialize + ?Sized>(
    key: &KeyPair,
    exporter: &[u8; 32],
    label: &str,
    message: &T,
) -> Result<String, Failure> {
    let signature = key
        .sign(&bound_input(exporter, label, message)?)
        .map_err(|_| crypto_error())?;
    Ok(STANDARD.encode(signature))
}

/// Check `proof` against the committed enrolment key (base64 SPKI).
fn verify_bound<T: Serialize + ?Sized>(
    enrolment: &str,
    exporter: &[u8; 32],
    label: &str,
    message: &T,
    proof: &str,
) -> Result<(), Failure> {
    use x509_parser::{prelude::FromDer, x509::SubjectPublicKeyInfo};
    let der = STANDARD.decode(enrolment).map_err(|_| crypto_error())?;
    let (tail, spki) = SubjectPublicKeyInfo::from_der(&der).map_err(|_| crypto_error())?;
    if !tail.is_empty() {
        return Err(crypto_error());
    }
    let signature = STANDARD.decode(proof).map_err(|_| crypto_error())?;
    ring::signature::UnparsedPublicKey::new(
        &ring::signature::ECDSA_P256_SHA256_ASN1,
        &spki.subject_public_key.data,
    )
    .verify(&bound_input(exporter, label, message)?, &signature)
    .map_err(|_| crypto_error())
}

// ---------------------------------------------------------------------------
// The local store protocol, `c1` only.
// ---------------------------------------------------------------------------

/// The store test's first frame: the committed identity of the return.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreHello {
    installation: Uuid,
    epoch: u64,
    leader: NodeActor,
    issuer: ControlCaIssuer,
    previous: NodeActor,
    enrolment: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JoinFrame<'a> {
    node: NodeActor,
    epoch: u64,
    enrolment_public_key: &'a str,
    mesh_public_key: &'a str,
}

#[derive(Serialize)]
struct CertificateFrame {
    issuer: ControlCaIssuer,
    fingerprint: String,
}

/// What `c1` hands the store to promote.
#[derive(Serialize)]
struct Promotion<'a> {
    sender: NodeActor,
    cleanup: &'a EmptyCleanup,
    certificate: &'a CertificateFrame,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Promoted {
    promoted: bool,
}

#[derive(Serialize)]
struct Confirmed {
    confirmed: bool,
}

/// Read one bounded, newline-terminated JSON frame.
async fn read_local<T: DeserializeOwned>(
    reader: &mut (impl AsyncBufRead + Unpin),
    deadline: Instant,
) -> Result<T, &'static str> {
    let mut line = Vec::new();
    let read = timeout_at(
        deadline,
        (&mut *reader)
            .take(LOCAL_LIMIT as u64 + 1)
            .read_until(b'\n', &mut line),
    )
    .await
    .map_err(|_| "a local frame timed out")?
    .map_err(|_| "a local frame was not read")?;
    if read == 0 {
        return Err("the local store closed the connection");
    }
    if line.pop() != Some(b'\n') || line.len() > LOCAL_LIMIT {
        return Err("a local frame is unterminated or too large");
    }
    serde_json::from_slice(&line).map_err(|_| "a local frame is not the expected object")
}

async fn get_local<T: DeserializeOwned>(
    reader: &mut (impl AsyncBufRead + Unpin),
    wait: Duration,
) -> T {
    match read_local(reader, Instant::now() + wait).await {
        Ok(frame) => frame,
        Err(reason) => panic!("{reason}"),
    }
}

async fn put_local<T: Serialize>(writer: &mut (impl AsyncWrite + Unpin), message: &T) {
    let mut bytes = serde_json::to_vec(message).expect("a local frame was not encoded");
    assert!(bytes.len() <= LOCAL_LIMIT, "a local frame is too large");
    bytes.push(b'\n');
    timeout(LOCAL_WRITE, async {
        writer.write_all(&bytes).await?;
        writer.flush().await
    })
    .await
    .expect("a local frame timed out")
    .expect("a local frame was not written");
}

/// Removes the socket this process created when the entry ends or panics.
struct SocketGuard;

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(SOCKET);
    }
}

fn bind_store_socket() -> (UnixListener, SocketGuard) {
    let euid = rustix::process::geteuid().as_raw();
    let directory =
        std::fs::symlink_metadata(TRIAL_DIR).expect("the return-trial directory is missing");
    assert!(
        directory.is_dir() && directory.uid() == euid && directory.mode() & 0o7777 == 0o700,
        "the return-trial directory is not a same-user mode 0700 directory"
    );
    assert!(
        matches!(std::fs::symlink_metadata(SOCKET),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "a store socket is already there"
    );
    let listener = UnixListener::bind(SOCKET).expect("the store socket could not be bound");
    let guard = SocketGuard;
    std::fs::set_permissions(SOCKET, std::fs::Permissions::from_mode(0o600))
        .expect("the store socket mode could not be set");
    (listener, guard)
}

/// Take the one connection of the same user.
async fn accept_store(listener: &UnixListener) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
    let euid = rustix::process::geteuid().as_raw();
    loop {
        let (stream, _) = listener.accept().await.expect("the store socket failed");
        if stream.peer_cred().is_ok_and(|peer| peer.uid() == euid) {
            let (read, write) = stream.into_split();
            return (BufReader::new(read), write);
        }
        eprintln!("return trial c1 refused a local peer of another user");
    }
}

/// The store test's identity against this guest's own replica and control CA.
fn check_hello(
    hello: &StoreHello,
    authority: &Authority,
    marker: StoreMarker,
) -> Result<(), &'static str> {
    if marker.epoch != EPOCH
        || marker.node_id != authority.node.node_id
        || marker.installation_id != authority.installation
    {
        return Err("the replica and its control CA disagree");
    }
    if hello.installation != authority.installation {
        return Err("the installation is not this lab installation");
    }
    if hello.epoch != RECOVERY_EPOCH {
        return Err("the epoch is not the recovery epoch");
    }
    if hello.leader != authority.node {
        return Err("the leader is not this guest's replica");
    }
    let issuer = ControlCaIssuer {
        node_id: authority.node.node_id,
        ca_fingerprint: authority.certificate.fingerprint().to_owned(),
    };
    if hello.issuer != issuer {
        return Err("the issuer is not this guest's control CA");
    }
    if hello.previous.node_id == authority.node.node_id || hello.previous.incarnation == 0 {
        return Err("the returning node is not another node's incarnation");
    }
    match STANDARD.decode(&hello.enrolment) {
        Ok(der) if !der.is_empty() => Ok(()),
        _ => Err("the committed enrolment key is unreadable"),
    }
}

// ---------------------------------------------------------------------------
// Explicit pair mode for the clocked four-voter rehearsal.
// ---------------------------------------------------------------------------

const PAIR_ENV: &str = "CVL_RETURN_PAIR";
const WINNER_ENV: &str = "CVL_RETURN_WINNER";
const OTHER_ENV: &str = "CVL_RETURN_OTHER";
/// The largest voting roster of the four-guest lab.
const PAIR_VOTERS: usize = 4;

/// The opted-in winner and returner: any ordered pair of the four lab slots,
/// the winner an earlier admitted control with the lower node ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Pair {
    winner_slot: u8,
    other_slot: u8,
    winner: Uuid,
    other: Uuid,
}

fn pair_slot(text: &str) -> Result<u8, &'static str> {
    match text {
        "c1" => Ok(1),
        "c2" => Ok(2),
        "c3" => Ok(3),
        "c4" => Ok(4),
        _ => Err("the pair names a slot that is not exactly c1, c2, c3 or c4"),
    }
}

fn pair_id(text: &str) -> Result<Uuid, &'static str> {
    let id = Uuid::parse_str(text).map_err(|_| "a pair node ID is not a UUID")?;
    if id.is_nil() || id.to_string() != text {
        return Err("a pair node ID is nil or not in canonical lowercase form");
    }
    Ok(id)
}

/// All three selectors or none. `None` keeps the exact two-guest defaults.
fn parse_pair(
    pair: Option<&str>,
    winner: Option<&str>,
    other: Option<&str>,
) -> Result<Option<Pair>, &'static str> {
    let (pair, winner, other) = match (pair, winner, other) {
        (None, None, None) => return Ok(None),
        (Some(pair), Some(winner), Some(other)) => (pair, winner, other),
        _ => return Err("the pair selectors must be all set or all unset"),
    };
    let (low, high) = pair
        .split_once(',')
        .ok_or("the pair is not <lower slot>,<higher slot>")?;
    let (winner_slot, other_slot) = (pair_slot(low)?, pair_slot(high)?);
    if winner_slot >= other_slot {
        return Err("the winner slot is not earlier than the returner slot");
    }
    let (winner, other) = (pair_id(winner)?, pair_id(other)?);
    if winner >= other {
        return Err("the winner ID is not lower than the returner ID");
    }
    Ok(Some(Pair {
        winner_slot,
        other_slot,
        winner,
        other,
    }))
}

fn pair_from_env() -> Option<Pair> {
    let read = |name: &str| match std::env::var(name) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(_) => Some(String::from("\u{fffd}")),
    };
    let (pair, winner, other) = (read(PAIR_ENV), read(WINNER_ENV), read(OTHER_ENV));
    parse_pair(pair.as_deref(), winner.as_deref(), other.as_deref())
        .unwrap_or_else(|reason| panic!("{reason}"))
}

/// The exact hostname and lab value of one slot.
fn slot_guest(slot: u8) -> (String, String) {
    (
        format!("lima-cvl-lab-c{slot}"),
        format!("disposable-c{slot}-only"),
    )
}

/// The guest a role requires: the original `c1` or `c2` by default, the named
/// slot in pair mode.
fn role_guest(pair: Option<Pair>, winner_role: bool) -> (String, String) {
    match (pair, winner_role) {
        (Some(pair), true) => slot_guest(pair.winner_slot),
        (Some(pair), false) => slot_guest(pair.other_slot),
        (None, true) => (HOST_C1.into(), VALUE_C1.into()),
        (None, false) => (HOST_C2.into(), VALUE_C2.into()),
    }
}

/// Pair mode on the winner: this guest is the winner and the frozen hello
/// names the returner as the returning node.
fn check_pair_hello(
    pair: Pair,
    hello: &StoreHello,
    marker: StoreMarker,
) -> Result<(), &'static str> {
    if marker.node_id != pair.winner || hello.leader.node_id != pair.winner {
        return Err("this guest is not the selected winner");
    }
    if hello.previous.node_id != pair.other {
        return Err("the frozen hello does not name the selected returner");
    }
    Ok(())
}

/// Pair mode on the returner: its one stable last admitted checkpoint names
/// the winner as a voter. It may predate the returner's own promotion and
/// later enrolments, so the roster is only bounded and known, not exact.
/// Eligibility for the four-voter cut is proven by the store test's separate
/// frozen store, not here.
fn pinned_pair_survivor(
    voter_sets: &[BTreeSet<Uuid>],
    known: &BTreeSet<Uuid>,
    local: Uuid,
    pair: Pair,
) -> Option<Uuid> {
    let [voters] = voter_sets else {
        return None;
    };
    (local == pair.other
        && voters.len() <= PAIR_VOTERS
        && voters.contains(&pair.winner)
        && voters.iter().all(|id| !id.is_nil() && known.contains(id)))
    .then_some(pair.winner)
}
// ---------------------------------------------------------------------------
// `c1`.
// ---------------------------------------------------------------------------

fn acceptor(authority: &Authority) -> tokio_rustls::TlsAcceptor {
    let key = authority
        .server_key()
        .unwrap_or_else(|_| panic!("the control CA could not make a server certificate"));
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap_or_else(|_| panic!("TLS 1.3 is unavailable"))
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(key)));
    config.send_tls13_tickets = 0;
    Arc::new(config).into()
}

/// Check what `c2` claimed against what the store committed, on this stream.
/// Returns the proven enrolment key.
fn check_claim(
    exporter: &[u8; 32],
    request: &Hello,
    hello: &StoreHello,
) -> Result<rcgen::PublicKey, &'static str> {
    let claim = &request.claim;
    if claim.installation_id != hello.installation
        || claim.epoch != EPOCH
        || claim.node != hello.previous
    {
        return Err("the claim is not the committed returning node");
    }
    let input = bound_input(exporter, LABEL_CLAIM, claim).map_err(|_| "the claim is unreadable")?;
    let key = verify_csr(&input, claim.node.node_id, &request.csr, &request.proof)
        .map_err(|_| "the claim is not proven on this stream")?;
    let enrolment = public_key(&key);
    if enrolment != hello.enrolment || claim.enrolment_public_key != hello.enrolment {
        return Err("the claim's enrolment key is not the committed one");
    }
    match STANDARD.decode(&claim.mesh_public_key) {
        Ok(mesh) if mesh.len() == 32 => Ok(key),
        _ => Err("the claim's mesh key is not a mesh key"),
    }
}

/// The trial has no WireGuard interface. Confirm possession of the fresh
/// X25519 key separately from the enrolment signature. Each peer generates
/// a one-use key in memory. Only the public parts cross the TLS connection.
struct TrialMesh(ring::agreement::EphemeralPrivateKey);

impl TrialMesh {
    fn new() -> Self {
        Self(
            ring::agreement::EphemeralPrivateKey::generate(
                &ring::agreement::X25519,
                &ring::rand::SystemRandom::new(),
            )
            .expect("cannot generate a trial mesh key"),
        )
    }

    fn public(&self) -> String {
        STANDARD.encode(
            self.0
                .compute_public_key()
                .expect("cannot read trial public key"),
        )
    }

    fn confirm(self, peer: &str, exporter: &[u8; 32]) -> Result<ring::hmac::Key, Failure> {
        use ring::{agreement, hkdf, hmac};
        let public = STANDARD.decode(peer).map_err(|_| crypto_error())?;
        let remote = agreement::UnparsedPublicKey::new(&agreement::X25519, public);
        agreement::agree_ephemeral(self.0, &remote, |shared| {
            let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, exporter);
            let prk = salt.extract(shared);
            let okm = prk
                .expand(
                    &[b"canaveral-d106-return/mesh-confirmation/1"],
                    hmac::HMAC_SHA256,
                )
                .map_err(|_| crypto_error())?;
            Ok(ring::hmac::Key::from(okm))
        })
        .map_err(|_| crypto_error())?
    }
}

fn mesh_tag<T: Serialize>(
    key: &ring::hmac::Key,
    exporter: &[u8; 32],
    purpose: &str,
    value: &T,
) -> String {
    let input =
        bound_input(exporter, purpose, value).expect("cannot encode trial mesh confirmation");
    STANDARD.encode(ring::hmac::sign(key, &input))
}

fn mesh_confirmed<T: Serialize>(
    key: &ring::hmac::Key,
    exporter: &[u8; 32],
    purpose: &str,
    value: &T,
    tag: &str,
) -> bool {
    let (Ok(input), Ok(tag)) = (bound_input(exporter, purpose, value), STANDARD.decode(tag)) else {
        return false;
    };
    ring::hmac::verify(key, &input, &tag).is_ok()
}

/// Use a single lab-only URI so this leaf cannot identify an epoch-one
/// member. Bind the promoted identity and fresh mesh key to the enrolled
/// public key. The only value forwarded to the local store is its digest
/// with the identity of the already checked issuer.
fn trial_certificate(
    authority: &Authority,
    subject: SubjectId,
    enrolment: &impl PublicKeyData,
    mesh: &str,
) -> Result<rcgen::Certificate, Failure> {
    let mut params = leaf_params(CERTIFICATE_SECONDS, now())?;
    let mesh: [u8; 32] = STANDARD
        .decode(mesh)
        .map_err(|_| crypto_error())?
        .try_into()
        .map_err(|_| crypto_error())?;
    let name = format!(
        "urn:canaveral:lab-return:{}:{}:{}:{}:{}",
        subject.installation_id,
        RECOVERY_EPOCH,
        subject.node_id,
        subject.incarnation,
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mesh)
    );
    params.subject_alt_names = vec![SanType::URI(
        name.clone().try_into().map_err(|_| crypto_error())?,
    )];
    let certificate = params
        .signed_by(enrolment, &authority.issuer()?)
        .map_err(|_| crypto_error())?;
    let (tail, parsed) =
        x509_parser::parse_x509_certificate(certificate.der()).map_err(|_| crypto_error())?;
    let san = parsed
        .subject_alternative_name()
        .map_err(|_| crypto_error())?
        .ok_or_else(crypto_error)?;
    if !tail.is_empty()
        || parsed.is_ca()
        || STANDARD.encode(parsed.public_key().raw) != public_key(enrolment)
        || !matches!(san.value.general_names.as_slice(), [x509_parser::extensions::GeneralName::URI(uri)] if *uri == name)
        || decode_claim(certificate.der()).is_ok()
    {
        return Err(crypto_error());
    }
    Ok(certificate)
}

/// Wait for the one returning node: the right address, a TLS handshake with
/// this guest's control CA and a claim proven on that stream. Strays are
/// dropped. A proven claim that is not the committed identity ends the trial.
async fn await_return(
    listener: &TcpListener,
    acceptor: &tokio_rustls::TlsAcceptor,
    c2: Ipv4Addr,
    hello: &StoreHello,
    deadline: Instant,
) -> (
    tokio_rustls::server::TlsStream<TcpStream>,
    [u8; 32],
    Claim,
    rcgen::PublicKey,
) {
    loop {
        let (tcp, peer) = timeout_at(deadline, listener.accept())
            .await
            .expect("c2 never returned")
            .expect("the return listener failed");
        if peer.ip() != IpAddr::V4(c2) {
            eprintln!("return trial c1 refused a peer at another address");
            continue;
        }
        let Ok(Ok(mut stream)) = timeout(DEADLINE, acceptor.accept(tcp)).await else {
            eprintln!("return trial c1 dropped a failed handshake");
            continue;
        };
        let Ok(exporter) = stream
            .get_ref()
            .1
            .export_keying_material([0; 32], EXPORTER, None)
        else {
            continue;
        };
        let Ok(Ok(request)) =
            timeout(CLAIM_WAIT, read_frame::<Hello>(&mut stream, REQUEST_LIMIT)).await
        else {
            eprintln!("return trial c1 dropped a connection with no claim");
            continue;
        };
        match check_claim(&exporter, &request, hello) {
            Ok(key) => return (stream, exporter, request.claim, key),
            Err(reason) => panic!("{reason}"),
        }
    }
}

/// The controller's side. Run it as the daemon user on a freshly created
/// `c1`, with no regular daemon running, after or before the store test
/// binary starts, and `c2` within the return window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable lab: a fresh c1 with the private store test binary and a returning c2"]
async fn c1_return_trial() {
    let pair = pair_from_env();
    let (host, value) = role_guest(pair, true);
    guest(&host, &value);
    crate::node_enrolment::daemon_user_guard();
    let (c1, c2) = addresses();
    let state = Path::new(STATE);
    let _daemon_lock = lock_state(state)
        .unwrap_or_else(|_| panic!("a regular daemon or another trial holds the state directory"));

    // This guest's own replica and control CA, as the installed loaders read
    // them. Nothing is written.
    let authority: Authority = load(&state.join(CA_FILE))
        .unwrap_or_else(|_| panic!("the control CA is unreadable"))
        .expect("this guest has no control CA");
    let marker = replica::lab_marker(state)
        .unwrap_or_else(|_| panic!("the replica provisioning is unreadable"))
        .expect("this guest has no replica provisioning");

    // The store test says who returns. Nothing else is accepted.
    let (listener, _socket) = bind_store_socket();
    let first = Instant::now() + STORE_WAIT;
    let (mut reader, mut writer) = timeout_at(first, accept_store(&listener))
        .await
        .expect("the local store test never connected");
    let hello: StoreHello = match read_local(&mut reader, first).await {
        Ok(frame) => frame,
        Err(reason) => panic!("{reason}"),
    };
    if let Err(reason) = check_hello(&hello, &authority, marker) {
        panic!("{reason}");
    }
    if let Some(pair) = pair {
        if let Err(reason) = check_pair_hello(pair, &hello, marker) {
            panic!("{reason}");
        }
    }
    eprintln!("return trial c1 has the committed identity of one returning node");

    // The returning node, on a genuine authenticated connection.
    let tls = TcpListener::bind(SocketAddr::new(IpAddr::V4(c1), PORT))
        .await
        .expect("the return port is not free");
    let acceptor = acceptor(&authority);
    let arrival = Instant::now() + RETURN_WAIT;
    let (mut wire, exporter, claim, key) = await_return(&tls, &acceptor, c2, &hello, arrival).await;
    let mesh = TrialMesh::new();
    timeout(C2_STEP, write_frame(&mut wire, &mesh.public(), REPLY_LIMIT))
        .await
        .expect("mesh challenge timed out")
        .unwrap_or_else(|_| panic!("cannot write mesh challenge"));
    let tag: String = timeout(C2_STEP, read_frame(&mut wire, REQUEST_LIMIT))
        .await
        .expect("mesh confirmation timed out")
        .unwrap_or_else(|_| panic!("missing mesh confirmation"));
    let confirmation = mesh
        .confirm(&claim.mesh_public_key, &exporter)
        .unwrap_or_else(|_| panic!("invalid trial mesh public key"));
    assert!(
        mesh_confirmed(&confirmation, &exporter, LABEL_CLAIM, &claim, &tag),
        "mesh key not confirmed for this claim"
    );
    eprintln!("return trial c1 proved the returning node on the stream");

    // `Join` through the store, on the node's genuine original epoch.
    put_local(
        &mut writer,
        &JoinFrame {
            node: hello.previous,
            epoch: EPOCH,
            enrolment_public_key: &hello.enrolment,
            mesh_public_key: &claim.mesh_public_key,
        },
    )
    .await;
    let challenge: Challenge = get_local(&mut reader, CHALLENGE_WAIT).await;
    assert_eq!(
        challenge.node,
        NodeActor {
            node_id: hello.previous.node_id,
            incarnation: hello.previous.incarnation + 1,
        },
        "the store named another incarnation"
    );

    // The actual challenge to the returning node, and its bound report.
    timeout(C2_STEP, write_frame(&mut wire, &challenge, REPLY_LIMIT))
        .await
        .expect("the challenge timed out")
        .unwrap_or_else(|_| panic!("the challenge was not written"));
    let report: Report = timeout(C2_STEP, read_frame(&mut wire, REQUEST_LIMIT))
        .await
        .expect("the cleanup report timed out")
        .unwrap_or_else(|_| panic!("the cleanup report was not read"));
    let cleanup = &report.cleanup;
    assert!(
        cleanup.node == challenge.node
            && cleanup.mesh_public_key == claim.mesh_public_key
            && cleanup.enrolment_public_key == hello.enrolment
            && cleanup.ledger_revision == challenge.ledger_revision
            && cleanup.revocations_through == challenge.revocations_through,
        "the cleanup report is not the exact empty report for the challenge"
    );
    verify_bound(
        &hello.enrolment,
        &exporter,
        LABEL_CLEANUP,
        &(&challenge, cleanup),
        &report.proof,
    )
    .unwrap_or_else(|_| panic!("the cleanup report is not bound to the challenge and stream"));

    assert!(
        mesh_confirmed(
            &confirmation,
            &exporter,
            LABEL_CLEANUP,
            &(&challenge, cleanup),
            &report.mesh_tag
        ),
        "cleanup does not confirm the same trial mesh key"
    );
    // The test-only certificate for this rehearsal, from this guest's own
    // control CA, for the returning incarnation and its enrolment key. It is
    // held here only. It is not sent to `c2` or anyone else.
    let subject = SubjectId {
        installation_id: hello.installation,
        node_id: challenge.node.node_id,
        incarnation: challenge.node.incarnation,
    };
    let issued = trial_certificate(&authority, subject, &key, &cleanup.mesh_public_key)
        .unwrap_or_else(|_| panic!("the test certificate could not be issued"));
    let fingerprint = ring::digest::digest(&ring::digest::SHA256, issued.der())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let certificate = CertificateFrame {
        fingerprint,
        issuer: hello.issuer.clone(),
    };

    // `Promote` through the store, then the result to `c2`.
    put_local(
        &mut writer,
        &Promotion {
            sender: challenge.node,
            cleanup,
            certificate: &certificate,
        },
    )
    .await;
    let promoted: Promoted = get_local(&mut reader, PROMOTE_WAIT).await;
    assert!(promoted.promoted, "the store did not promote the node");
    drop(certificate);
    drop(issued);
    eprintln!("return trial c1 saw the store promote the returned incarnation");

    timeout(
        C2_STEP,
        write_frame(&mut wire, &Outcome { promoted: true }, REPLY_LIMIT),
    )
    .await
    .expect("the outcome timed out")
    .unwrap_or_else(|_| panic!("the outcome was not written"));
    let confirmation: Confirmation = timeout(C2_STEP, read_frame(&mut wire, REQUEST_LIMIT))
        .await
        .expect("the confirmation timed out")
        .unwrap_or_else(|_| panic!("the confirmation was not read"));
    assert!(
        confirmation.node == challenge.node && confirmation.promoted,
        "c2 did not confirm the returned incarnation"
    );
    verify_bound(
        &hello.enrolment,
        &exporter,
        LABEL_CONFIRMATION,
        &(confirmation.node, confirmation.promoted),
        &confirmation.proof,
    )
    .unwrap_or_else(|_| panic!("the confirmation is not bound to the stream"));
    put_local(&mut writer, &Confirmed { confirmed: true }).await;
    eprintln!("return trial c1 done");
}

// ---------------------------------------------------------------------------
// `c2`.
// ---------------------------------------------------------------------------

/// The operator's preflight report: nothing but the controller is here.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Clean {
    boot_id: Uuid,
    executions: u64,
    ephemeral: u64,
    attached: u64,
    stale_copies: u64,
    mesh_absent: bool,
    core_stopped: bool,
    control_only: bool,
}

fn check_clean(bytes: &[u8], boot: Uuid) -> Result<(), &'static str> {
    let clean: Clean = serde_json::from_slice(bytes).map_err(|_| "the preflight is not exact")?;
    if clean.boot_id != boot {
        return Err("the preflight is not for this boot");
    }
    if clean.executions != 0
        || clean.ephemeral != 0
        || clean.attached != 0
        || clean.stale_copies != 0
        || !clean.mesh_absent
        || !clean.core_stopped
        || !clean.control_only
    {
        return Err("the preflight does not report an empty controller-only guest");
    }
    Ok(())
}

/// Read the preflight file, which must be a root-owned ordinary file of mode
/// 0644, in a root-owned directory no one else can write.
fn read_clean(boot: Uuid) {
    use std::io::Read;
    let directory = std::fs::symlink_metadata(Path::new(CLEAN_FILE).parent().unwrap())
        .expect("the preflight directory is missing");
    assert!(
        directory.is_dir() && directory.uid() == 0 && directory.mode() & 0o022 == 0,
        "the preflight directory is not a root-owned directory"
    );
    let named = std::fs::symlink_metadata(CLEAN_FILE).expect("the preflight file is missing");
    let acceptable = |metadata: &std::fs::Metadata| {
        metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o7777 == 0o644
    };
    assert!(
        acceptable(&named),
        "the preflight file is not a root-owned 0644 ordinary file"
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(CLEAN_FILE)
        .expect("the preflight file is unreadable by the daemon user");
    let opened = file
        .metadata()
        .expect("the preflight file is uninspectable");
    assert!(
        acceptable(&opened) && opened.dev() == named.dev() && opened.ino() == named.ino(),
        "the preflight file changed while it was opened"
    );
    let mut bytes = Vec::new();
    file.take(4097)
        .read_to_end(&mut bytes)
        .expect("the preflight file was not read");
    assert!(bytes.len() <= 4096, "the preflight file is too large");
    if let Err(reason) = check_clean(&bytes, boot) {
        panic!("{reason}");
    }
}

/// The admission checkpoint pins the other voter. It can predate our own
/// promotion from learner. The store's lost_voter check proves our voting
/// membership separately from the approved cut and frozen Raft roster.
fn pinned_survivor(voter_sets: &[BTreeSet<Uuid>], local: Uuid) -> Option<Uuid> {
    let [voters] = voter_sets else {
        return None;
    };
    let mut others = voters.iter().copied().filter(|id| *id != local);
    let peer = others.next()?;
    (!peer.is_nil() && others.next().is_none()).then_some(peer)
}

/// The returning node's side. Run it as the daemon user on a freshly created
/// `c2`, after its actual power-off and power-on, with no regular daemon
/// running and the operator's preflight file in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable lab: a powered-off and restarted control-only c2 and the c1 trial"]
async fn c2_return_trial() {
    let pair = pair_from_env();
    let (host, value) = role_guest(pair, false);
    guest(&host, &value);
    crate::node_enrolment::daemon_user_guard();
    let (c1, c2) = addresses();
    let state = Path::new(STATE);
    let _daemon_lock = lock_state(state)
        .unwrap_or_else(|_| panic!("a regular daemon or another trial holds the state directory"));
    read_clean(local_boot());

    // Its own stopped replica's provisioning: the enrolment key and the last
    // admitted checkpoint. The key stays in this process.
    let replica::LabReturning {
        marker,
        key,
        admission,
    } = replica::lab_returning(state)
        .unwrap_or_else(|_| panic!("the replica provisioning is unreadable"))
        .expect("this guest has no replica provisioning");
    let checkpoint = admission.expect("this replica was never admitted to a cluster");
    assert!(
        marker.epoch == EPOCH
            && checkpoint.installation_id == marker.installation_id
            && checkpoint.epoch == EPOCH,
        "the replica is not of the initial epoch of its installation"
    );
    let own = checkpoint
        .peers
        .get(&marker.node_id)
        .expect("the checkpoint does not name this node")
        .identity;
    assert!(
        own.installation_id == marker.installation_id
            && own.node_id == marker.node_id
            && own.epoch == EPOCH
            && own.incarnation >= 1,
        "the checkpoint names another identity for this node"
    );
    let previous = NodeActor {
        node_id: marker.node_id,
        incarnation: own.incarnation,
    };
    let survivor = match pair {
        None => pinned_survivor(&checkpoint.voter_sets, marker.node_id)
            .expect("expected one stable checkpoint with exactly one other voter"),
        Some(pair) => {
            let known: BTreeSet<Uuid> = checkpoint.peers.keys().copied().collect();
            pinned_pair_survivor(&checkpoint.voter_sets, &known, marker.node_id, pair)
                .expect("the checkpoint does not pin the selected winner as a bounded known voter")
        }
    };

    // Dial `c1`, pinned to the CA the checkpoint recorded for that survivor.
    let endpoint = SocketAddr::new(IpAddr::V4(c1), PORT);
    let (_, authorities) = checkpoint.enrolment_material();
    let mut stream = timeout(DIAL_WAIT, async {
        loop {
            match member::connect(&[endpoint], &authorities, None).await {
                Ok(stream) => return stream,
                Err(error)
                    if member::control_contact_condition(&error)
                        == Some("control_authentication_failed") =>
                {
                    panic!("the far end is not authenticated by the pinned authority");
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    })
    .await
    .expect("c1 never accepted the return");
    assert_eq!(
        stream.get_ref().0.peer_addr().map(|peer| peer.ip()).ok(),
        Some(IpAddr::V4(c1)),
        "connected to another address"
    );
    let voter = member::lab_pinned_voter(&stream, marker.installation_id, &checkpoint)
        .unwrap_or_else(|_| panic!("the far end is not the pinned surviving control node"));
    assert_eq!(voter.node_id, survivor, "the far end is not the survivor");
    let exporter = stream
        .get_ref()
        .1
        .export_keying_material([0; 32], EXPORTER, None)
        .unwrap_or_else(|_| panic!("the stream has no exporter"));
    assert_eq!(
        stream.get_ref().0.local_addr().map(|local| local.ip()).ok(),
        Some(IpAddr::V4(c2)),
        "connected from another address"
    );

    // Prove the enrolment key on this stream, with a fresh mesh key made
    // here. The mesh key's private half never leaves this process.
    let mesh = TrialMesh::new();
    let enrolment = public_key(&key);
    let claim = Claim {
        installation_id: marker.installation_id,
        epoch: EPOCH,
        node: previous,
        enrolment_public_key: enrolment.clone(),
        mesh_public_key: mesh.public(),
    };
    let request = Hello {
        csr: STANDARD.encode(
            csr(&key, marker.node_id).unwrap_or_else(|_| panic!("no certificate request was made")),
        ),
        proof: sign_bound(&key, &exporter, LABEL_CLAIM, &claim)
            .unwrap_or_else(|_| panic!("the claim was not signed")),
        claim,
    };
    timeout(C2_STEP, write_frame(&mut stream, &request, REQUEST_LIMIT))
        .await
        .expect("the claim timed out")
        .unwrap_or_else(|_| panic!("the claim was not written"));

    let peer: String = timeout(C2_STEP, read_frame(&mut stream, REPLY_LIMIT))
        .await
        .expect("no mesh challenge")
        .unwrap_or_else(|_| panic!("cannot read mesh challenge"));
    let confirmation = mesh
        .confirm(&peer, &exporter)
        .unwrap_or_else(|_| panic!("invalid trial mesh challenge"));
    let tag = mesh_tag(&confirmation, &exporter, LABEL_CLAIM, &request.claim);
    timeout(C2_STEP, write_frame(&mut stream, &tag, REQUEST_LIMIT))
        .await
        .expect("mesh confirmation timed out")
        .unwrap_or_else(|_| panic!("cannot write mesh confirmation"));

    // The challenge names the next incarnation and the watermark the report
    // must answer.
    let challenge: Challenge = timeout(CHALLENGE_C2_WAIT, read_frame(&mut stream, REPLY_LIMIT))
        .await
        .expect("c1 sent no challenge")
        .unwrap_or_else(|_| panic!("the challenge was not read"));
    assert_eq!(
        challenge.node,
        NodeActor {
            node_id: previous.node_id,
            incarnation: previous.incarnation + 1,
        },
        "the challenge names another incarnation"
    );
    // The trial watermark: this process's memory only, taken from `c1`'s
    // challenge. No production mesh is refreshed.
    let (trial_ledger, trial_revocations) =
        (challenge.ledger_revision, challenge.revocations_through);

    // Controller-only and empty, by the operator's preflight for this boot.
    let cleanup = EmptyCleanup {
        node: challenge.node,
        mesh_public_key: request.claim.mesh_public_key,
        enrolment_public_key: enrolment,
        ledger_revision: trial_ledger,
        revocations_through: trial_revocations,
        executions: [],
        ephemeral: [],
        attached: [],
        stale_copies: [],
    };
    let report = Report {
        mesh_tag: mesh_tag(
            &confirmation,
            &exporter,
            LABEL_CLEANUP,
            &(&challenge, &cleanup),
        ),
        proof: sign_bound(&key, &exporter, LABEL_CLEANUP, &(&challenge, &cleanup))
            .unwrap_or_else(|_| panic!("the cleanup report was not signed")),
        cleanup,
    };
    timeout(C2_STEP, write_frame(&mut stream, &report, REQUEST_LIMIT))
        .await
        .expect("the cleanup report timed out")
        .unwrap_or_else(|_| panic!("the cleanup report was not written"));

    // Wait for the store's promotion, then confirm it on this stream.
    let outcome: Outcome = timeout(OUTCOME_C2_WAIT, read_frame(&mut stream, REPLY_LIMIT))
        .await
        .expect("c1 reported no outcome")
        .unwrap_or_else(|_| panic!("the outcome was not read"));
    assert!(outcome.promoted, "c1 did not report a promotion");
    let confirmation = Confirmation {
        node: challenge.node,
        promoted: true,
        proof: sign_bound(&key, &exporter, LABEL_CONFIRMATION, &(challenge.node, true))
            .unwrap_or_else(|_| panic!("the confirmation was not signed")),
    };
    timeout(
        C2_STEP,
        write_frame(&mut stream, &confirmation, REQUEST_LIMIT),
    )
    .await
    .expect("the confirmation timed out")
    .unwrap_or_else(|_| panic!("the confirmation was not written"));
    eprintln!("return trial c2 confirmed the promoted incarnation");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello_for(authority: &Authority, previous: NodeActor) -> StoreHello {
        StoreHello {
            installation: authority.installation,
            epoch: RECOVERY_EPOCH,
            leader: authority.node,
            issuer: ControlCaIssuer {
                node_id: authority.node.node_id,
                ca_fingerprint: authority.certificate.fingerprint().to_owned(),
            },
            previous,
            enrolment: STANDARD.encode(b"spki"),
        }
    }

    fn lab_authority() -> (Authority, StoreMarker) {
        let installation = Uuid::new_v4();
        let node = NodeActor {
            node_id: Uuid::new_v4(),
            incarnation: 1,
        };
        let authority = Authority::generate(node, installation).unwrap();
        let marker = StoreMarker {
            installation_id: installation,
            node_id: node.node_id,
            epoch: EPOCH,
        };
        (authority, marker)
    }

    #[test]
    fn the_committed_identity_must_be_this_guests_own() {
        let (authority, marker) = lab_authority();
        let previous = NodeActor {
            node_id: Uuid::new_v4(),
            incarnation: 1,
        };
        let good = hello_for(&authority, previous);
        assert_eq!(check_hello(&good, &authority, marker), Ok(()));

        let mut other = good.clone();
        other.epoch = 1;
        assert!(check_hello(&other, &authority, marker).is_err());
        let mut other = good.clone();
        other.installation = Uuid::new_v4();
        assert!(check_hello(&other, &authority, marker).is_err());
        let mut other = good.clone();
        other.leader.incarnation += 1;
        assert!(check_hello(&other, &authority, marker).is_err());
        let mut other = good.clone();
        other.issuer.ca_fingerprint = "0".repeat(64);
        assert!(check_hello(&other, &authority, marker).is_err());
        let mut other = good.clone();
        other.previous = authority.node;
        assert!(check_hello(&other, &authority, marker).is_err());
        let mut disagreeing = marker;
        disagreeing.node_id = Uuid::new_v4();
        assert!(check_hello(&good, &authority, disagreeing).is_err());
    }

    #[test]
    fn a_proof_binds_the_stream_the_label_and_the_message() {
        let key = key().unwrap();
        let enrolment = public_key(&key);
        let exporter = [7; 32];
        let message = ("challenge", 3u64);
        let proof = sign_bound(&key, &exporter, LABEL_CLEANUP, &message).unwrap();
        assert!(verify_bound(&enrolment, &exporter, LABEL_CLEANUP, &message, &proof).is_ok());
        assert!(verify_bound(&enrolment, &[8; 32], LABEL_CLEANUP, &message, &proof).is_err());
        assert!(verify_bound(&enrolment, &exporter, LABEL_CONFIRMATION, &message, &proof).is_err());
        assert!(verify_bound(
            &enrolment,
            &exporter,
            LABEL_CLEANUP,
            &("challenge", 4u64),
            &proof
        )
        .is_err());
        let other = public_key(&self::key().unwrap());
        assert!(verify_bound(&other, &exporter, LABEL_CLEANUP, &message, &proof).is_err());
    }

    #[test]
    fn a_claim_is_proven_on_its_stream_for_the_committed_identity_only() {
        let (authority, _) = lab_authority();
        let previous = NodeActor {
            node_id: Uuid::new_v4(),
            incarnation: 2,
        };
        let enrolling = key().unwrap();
        let hello = StoreHello {
            enrolment: public_key(&enrolling),
            ..hello_for(&authority, previous)
        };
        let mesh = STANDARD.encode([9u8; 32]);
        let claim = Claim {
            installation_id: authority.installation,
            epoch: EPOCH,
            node: previous,
            enrolment_public_key: hello.enrolment.clone(),
            mesh_public_key: mesh,
        };
        let exporter = [5; 32];
        let request = Hello {
            csr: STANDARD.encode(csr(&enrolling, previous.node_id).unwrap()),
            proof: sign_bound(&enrolling, &exporter, LABEL_CLAIM, &claim).unwrap(),
            claim: claim.clone(),
        };
        assert!(check_claim(&exporter, &request, &hello).is_ok());
        assert!(check_claim(&[6; 32], &request, &hello).is_err());

        let mut other = claim.clone();
        other.epoch = 2;
        let moved = Hello {
            proof: sign_bound(&enrolling, &exporter, LABEL_CLAIM, &other).unwrap(),
            claim: other,
            csr: request.csr.clone(),
        };
        assert!(check_claim(&exporter, &moved, &hello).is_err());

        // Another node's key cannot stand in for the committed one.
        let thief = key().unwrap();
        let stolen = Hello {
            csr: STANDARD.encode(csr(&thief, previous.node_id).unwrap()),
            proof: sign_bound(&thief, &exporter, LABEL_CLAIM, &claim).unwrap(),
            claim,
        };
        assert!(check_claim(&exporter, &stolen, &hello).is_err());
    }

    #[test]
    fn the_mesh_confirmation_is_bound_to_both_keys_the_session_and_the_report() {
        let exporter = [14; 32];
        let client = TrialMesh::new();
        let server = TrialMesh::new();
        let client_public = client.public();
        let server_public = server.public();
        let sender = client.confirm(&server_public, &exporter).unwrap();
        let receiver = server.confirm(&client_public, &exporter).unwrap();
        let body = (23, 8);
        let tag = mesh_tag(&sender, &exporter, LABEL_CLEANUP, &body);
        assert!(mesh_confirmed(
            &receiver,
            &exporter,
            LABEL_CLEANUP,
            &body,
            &tag
        ));
        assert!(!mesh_confirmed(
            &receiver,
            &exporter,
            LABEL_CLAIM,
            &body,
            &tag
        ));
        assert!(!mesh_confirmed(
            &receiver,
            &[3; 32],
            LABEL_CLEANUP,
            &body,
            &tag
        ));
        assert!(!mesh_confirmed(
            &receiver,
            &exporter,
            LABEL_CLEANUP,
            &(23, 7),
            &tag
        ));
        let other = TrialMesh::new().confirm(&client_public, &exporter).unwrap();
        assert!(!mesh_confirmed(
            &other,
            &exporter,
            LABEL_CLEANUP,
            &body,
            &tag
        ));
    }

    #[test]
    fn a_trial_leaf_names_the_recovered_incarnation_and_mesh_without_member_authority() {
        let (authority, _) = lab_authority();
        let subject = SubjectId {
            installation_id: authority.installation,
            node_id: Uuid::new_v4(),
            incarnation: 5,
        };
        let enrolment = key().unwrap();
        let mesh = TrialMesh::new().public();
        let leaf = trial_certificate(&authority, subject, &enrolment, &mesh).unwrap();
        assert!(decode_claim(leaf.der()).is_err());
        let (_, cert) = x509_parser::parse_x509_certificate(leaf.der()).unwrap();
        let san = cert.subject_alternative_name().unwrap().unwrap();
        let [x509_parser::extensions::GeneralName::URI(uri)] = san.value.general_names.as_slice()
        else {
            panic!("missing trial subject");
        };
        let expected = format!(
            "urn:canaveral:lab-return:{}:2:{}:5:",
            authority.installation, subject.node_id
        );
        let payload = uri.strip_prefix(&expected).unwrap();
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload)
                .unwrap(),
            STANDARD.decode(mesh).unwrap()
        );
    }

    #[test]
    fn the_guest_return_frames_match_the_shared_example() {
        let value: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../core/cluster/store/src/recovery/guest_return_wire.json"
        ))
        .unwrap();
        let node_id = Uuid::from_u128(0x4000_8000_0000_0000_0002);
        let join = JoinFrame {
            node: NodeActor {
                node_id,
                incarnation: 4,
            },
            epoch: 1,
            enrolment_public_key: "enrolled",
            mesh_public_key: "fresh",
        };
        assert_eq!(serde_json::to_value(join).unwrap(), value["join"]);
        let cleanup = EmptyCleanup {
            node: NodeActor {
                node_id,
                incarnation: 5,
            },
            mesh_public_key: "fresh".into(),
            enrolment_public_key: "enrolled".into(),
            ledger_revision: 7,
            revocations_through: 23,
            executions: [],
            ephemeral: [],
            attached: [],
            stale_copies: [],
        };
        let certificate = CertificateFrame {
            issuer: ControlCaIssuer {
                node_id: Uuid::from_u128(0x4000_8000_0000_0000_0001),
                ca_fingerprint: "issuer".into(),
            },
            fingerprint: "leaf".into(),
        };
        let frame = Promotion {
            sender: cleanup.node,
            cleanup: &cleanup,
            certificate: &certificate,
        };
        assert_eq!(serde_json::to_value(frame).unwrap(), value["promotion"]);
    }

    #[test]
    fn the_return_pins_one_other_voter_before_or_after_local_promotion() {
        let local = Uuid::from_u128(1);
        let peer = Uuid::from_u128(2);
        let third = Uuid::from_u128(3);
        let pin = |sets: &[BTreeSet<Uuid>]| pinned_survivor(sets, local);
        assert_eq!(pin(&[[peer].into()]), Some(peer));
        assert_eq!(pin(&[[local, peer].into()]), Some(peer));
        assert_eq!(pin(&[]), None);
        assert_eq!(pin(&[[local].into()]), None);
        assert_eq!(pin(&[[Uuid::nil()].into()]), None);
        assert_eq!(pin(&[[peer, third].into()]), None);
        assert_eq!(pin(&[[peer].into(), [peer, local].into()]), None);
    }

    // Both IDs need letters so changing case really changes the input.
    const WINNER_ID: &str = "00000000-0000-4000-8000-0000000000a2";
    const OTHER_ID: &str = "00000000-0000-4000-8000-0000000000b3";

    fn selected(pair: &str) -> Result<Option<Pair>, &'static str> {
        parse_pair(Some(pair), Some(WINNER_ID), Some(OTHER_ID))
    }

    fn the_pair() -> Pair {
        selected("c1,c3").unwrap().unwrap()
    }

    #[test]
    fn no_pair_selector_keeps_the_two_guest_defaults() {
        assert_eq!(parse_pair(None, None, None), Ok(None));
        assert_eq!(
            role_guest(None, true),
            (HOST_C1.to_string(), VALUE_C1.to_string())
        );
        assert_eq!(
            role_guest(None, false),
            (HOST_C2.to_string(), VALUE_C2.to_string())
        );
    }

    #[test]
    fn a_pair_names_any_ordered_slots_and_their_exact_guests() {
        let pair = the_pair();
        assert_eq!((pair.winner_slot, pair.other_slot), (1, 3));
        assert_eq!(pair.winner, Uuid::parse_str(WINNER_ID).unwrap());
        assert_eq!(pair.other, Uuid::parse_str(OTHER_ID).unwrap());
        assert_eq!(
            role_guest(Some(pair), true),
            (
                "lima-cvl-lab-c1".to_string(),
                "disposable-c1-only".to_string()
            )
        );
        assert_eq!(
            role_guest(Some(pair), false),
            (
                "lima-cvl-lab-c3".to_string(),
                "disposable-c3-only".to_string()
            )
        );
        for (text, low, high) in [("c1,c2", 1, 2), ("c2,c4", 2, 4), ("c3,c4", 3, 4)] {
            let pair = selected(text).unwrap().unwrap();
            assert_eq!((pair.winner_slot, pair.other_slot), (low, high));
        }
    }

    #[test]
    fn partial_pair_selectors_are_refused() {
        assert!(parse_pair(Some("c1,c3"), None, None).is_err());
        assert!(parse_pair(None, Some(WINNER_ID), Some(OTHER_ID)).is_err());
        assert!(parse_pair(Some("c1,c3"), Some(WINNER_ID), None).is_err());
        assert!(parse_pair(Some("c1,c3"), None, Some(OTHER_ID)).is_err());
        assert!(parse_pair(None, Some(WINNER_ID), None).is_err());
        assert!(parse_pair(None, None, Some(OTHER_ID)).is_err());
    }

    #[test]
    fn wrong_pair_slots_are_refused() {
        for text in [
            "",
            "c1",
            "c1,",
            ",c3",
            "c1,c1",
            "c3,c1",
            "c4,c2",
            "c0,c2",
            "c1,c5",
            "C1,C3",
            "c1, c3",
            " c1,c3",
            "c1,c3 ",
            "c1,c3,c4",
            "c01,c3",
            "c1;c3",
            "1,3",
            "lima-cvl-lab-c1,c3",
        ] {
            assert!(selected(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn wrong_pair_node_ids_are_refused() {
        let with = |winner: &str, other: &str| parse_pair(Some("c1,c3"), Some(winner), Some(other));
        let nil = Uuid::nil().to_string();
        assert!(with(&nil, OTHER_ID).is_err());
        assert!(with(WINNER_ID, &nil).is_err());
        assert!(with(WINNER_ID, WINNER_ID).is_err());
        assert!(with(OTHER_ID, WINNER_ID).is_err());
        assert!(with("not-a-uuid", OTHER_ID).is_err());
        assert!(with(WINNER_ID, "").is_err());
        assert!(with(WINNER_ID, OTHER_ID).is_ok());
        assert!(with(&WINNER_ID.to_uppercase(), OTHER_ID).is_err());
        assert!(with(WINNER_ID, &OTHER_ID.to_uppercase()).is_err());
        assert!(with(&WINNER_ID.replace('-', ""), OTHER_ID).is_err());
        assert!(with(&format!("{{{WINNER_ID}}}"), OTHER_ID).is_err());
        assert!(with(&format!("urn:uuid:{WINNER_ID}"), OTHER_ID).is_err());
        assert!(with(&format!(" {WINNER_ID}"), OTHER_ID).is_err());
    }

    #[test]
    fn the_winner_binds_the_marker_and_the_frozen_hello() {
        let pair = the_pair();
        let (mut authority, mut marker) = lab_authority();
        authority.node.node_id = pair.winner;
        marker.node_id = pair.winner;
        let returning = NodeActor {
            node_id: pair.other,
            incarnation: 1,
        };
        let hello = hello_for(&authority, returning);
        assert_eq!(check_pair_hello(pair, &hello, marker), Ok(()));

        let mut elsewhere = marker;
        elsewhere.node_id = Uuid::from_u128(9);
        assert!(check_pair_hello(pair, &hello, elsewhere).is_err());
        let mut other_leader = hello.clone();
        other_leader.leader.node_id = Uuid::from_u128(9);
        assert!(check_pair_hello(pair, &other_leader, marker).is_err());
        let mut other_returner = hello.clone();
        other_returner.previous.node_id = Uuid::from_u128(9);
        assert!(check_pair_hello(pair, &other_returner, marker).is_err());
        let mut swapped = hello;
        swapped.previous.node_id = pair.winner;
        assert!(check_pair_hello(pair, &swapped, marker).is_err());
    }

    #[test]
    fn the_returner_pins_the_selected_winner_in_one_bounded_known_roster() {
        let pair = the_pair();
        let (winner, local) = (pair.winner, pair.other);
        let (third, fourth, fifth, unknown) = (
            Uuid::from_u128(4),
            Uuid::from_u128(5),
            Uuid::from_u128(6),
            Uuid::from_u128(7),
        );
        let known: BTreeSet<Uuid> = [winner, local, third, fourth, fifth].into();
        let pin = |sets: &[BTreeSet<Uuid>], local| pinned_pair_survivor(sets, &known, local, pair);
        // Before and after promotion, and with later enrolments, up to four.
        assert_eq!(pin(&[[winner].into()], local), Some(winner));
        assert_eq!(pin(&[[winner, local].into()], local), Some(winner));
        assert_eq!(pin(&[[winner, local, third].into()], local), Some(winner));
        assert_eq!(
            pin(&[[winner, local, third, fourth].into()], local),
            Some(winner)
        );
        // More than four, none, joint, nil, unknown, or without the winner.
        let five: BTreeSet<Uuid> = [winner, local, third, fourth, fifth].into();
        assert_eq!(pin(&[five], local), None);
        assert_eq!(pin(&[], local), None);
        assert_eq!(pin(&[[winner].into(), [winner, local].into()], local), None);
        assert_eq!(pin(&[[winner, Uuid::nil()].into()], local), None);
        assert_eq!(pin(&[[winner, unknown].into()], local), None);
        assert_eq!(pin(&[[local, third].into()], local), None);
        assert_eq!(pin(&[BTreeSet::new()], local), None);
        // A mismatched local node is not the selected returner.
        assert_eq!(pin(&[[winner, local].into()], third), None);
        assert_eq!(pin(&[[winner, local].into()], winner), None);
        // A winner the checkpoint does not know is refused.
        let without: BTreeSet<Uuid> = [local, third].into();
        assert_eq!(
            pinned_pair_survivor(&[[winner, local].into()], &without, local, pair),
            None
        );
    }

    #[test]
    fn a_control_only_return_rejects_all_remaining_resources() {
        let empty = EmptyCleanup {
            node: NodeActor {
                node_id: Uuid::new_v4(),
                incarnation: 2,
            },
            mesh_public_key: "mesh".into(),
            enrolment_public_key: "enrolled".into(),
            ledger_revision: 3,
            revocations_through: 4,
            executions: [],
            ephemeral: [],
            attached: [],
            stale_copies: [],
        };
        let value = serde_json::to_value(empty).unwrap();
        serde_json::from_value::<EmptyCleanup>(value.clone()).unwrap();
        for field in ["executions", "ephemeral", "attached", "staleCopies"] {
            let mut changed = value.clone();
            changed[field] = serde_json::json!([Uuid::new_v4()]);
            assert!(serde_json::from_value::<EmptyCleanup>(changed).is_err());
        }
    }

    #[test]
    fn the_preflight_is_exact_for_this_boot() {
        let boot = Uuid::new_v4();
        let text = |boot: Uuid, executions: u64, control_only: bool| {
            format!(
                "{{\"bootId\":\"{boot}\",\"executions\":{executions},\"ephemeral\":0,\"attached\":0,\"staleCopies\":0,\"meshAbsent\":true,\"coreStopped\":true,\"controlOnly\":{control_only}}}"
            )
        };
        assert_eq!(check_clean(text(boot, 0, true).as_bytes(), boot), Ok(()));
        assert!(check_clean(text(Uuid::new_v4(), 0, true).as_bytes(), boot).is_err());
        assert!(check_clean(text(boot, 1, true).as_bytes(), boot).is_err());
        assert!(check_clean(text(boot, 0, false).as_bytes(), boot).is_err());
        let extra = text(boot, 0, true).replace('}', ",\"more\":1}");
        assert!(check_clean(extra.as_bytes(), boot).is_err());
    }

    #[tokio::test]
    async fn a_local_frame_is_one_bounded_line() {
        let wait = || Instant::now() + Duration::from_secs(5);
        let mut one = BufReader::new(&b"{\"promoted\":true}\n{\"promoted\":false}\n"[..]);
        let first: Promoted = read_local(&mut one, wait()).await.unwrap();
        let second: Promoted = read_local(&mut one, wait()).await.unwrap();
        assert!(first.promoted && !second.promoted);
        assert!(read_local::<Promoted>(&mut one, wait()).await.is_err());

        let mut open = BufReader::new(&b"{\"promoted\":true}"[..]);
        assert!(read_local::<Promoted>(&mut open, wait()).await.is_err());

        let mut unknown = BufReader::new(&b"{\"promoted\":true,\"more\":1}\n"[..]);
        assert!(read_local::<Promoted>(&mut unknown, wait()).await.is_err());

        // Exactly the limit passes; one more byte does not.
        let padded = |size: usize| {
            let mut frame = b"{\"promoted\":true}".to_vec();
            frame.resize(size, b' ');
            frame.push(b'\n');
            frame
        };
        let accepted = padded(LOCAL_LIMIT);
        let mut limit = BufReader::new(accepted.as_slice());
        assert!(read_local::<Promoted>(&mut limit, wait()).await.is_ok());
        let rejected = padded(LOCAL_LIMIT + 1);
        let mut beyond = BufReader::new(rejected.as_slice());
        assert!(read_local::<Promoted>(&mut beyond, wait()).await.is_err());
    }
}
