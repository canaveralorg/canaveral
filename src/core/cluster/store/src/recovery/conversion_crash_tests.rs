//! Phase 1 proof 8 at a real process boundary (D119, D120, D123, D124).
//!
//! Two survivors of a four-voter roster each take in their own signed
//! approval and self-pledge. The higher survivor then converts to the lower
//! candidate's pledge in a child process of its own. The parent reads the
//! durable converted receipt the child replies with and then kills that
//! one child through its `std::process::Child` handle, before the
//! candidate records the receipt. The test checks that the old voter's
//! ordinary entry refuses it, that only the lower candidate's recovery
//! proceeds and that it completes exactly once.
//!
//! Scope: the store's offline recovery path in one process tree with
//! in-memory transports. Recovery is entered through the test-only
//! [`RecoveryEntry::Enabled`] gate. The offline rehearsal driver's `crash`
//! stage reuses the same child on its own work copies.
//!
//! The child takes no path. It opens only the fixed store file of a
//! [`ChildStore`] in its working directory, which the parent set to the
//! survivor's own temporary directory. It refuses a directory outside the
//! system temporary directory or without the fresh token the parent wrote
//! there for this one child. The request and the reply travel over pipes,
//! never in arguments or the environment, and the child's error output is
//! discarded. No other process is signalled.

use super::*;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::{
    fs::{MetadataExt as _, OpenOptionsExt as _},
    process::ExitStatusExt as _,
};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

const CHILD_TEST: &str = "recovery::tests::publish::conversion_crash::conversion_crash_child";
const TOKEN: &str = "CANAVERAL_TEST_CONVERSION_TOKEN";
const TOKEN_FILE: &str = "conversion-child.token";
const REPLY: &str = "CONVERSION_CHILD ACK ";
const REQUEST_LIMIT: u64 = 64 * 1024;

/// The only stores a child opens, each by a fixed name in its own directory.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) enum ChildStore {
    /// A survivor fixture's `store.db`.
    Fixture,
    /// The rehearsal driver's private copy of one survivor.
    WorkCopy,
}

/// What the child's survivor is asked to take in, at the parent's time.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Request {
    pub(super) store: ChildStore,
    pub(super) local: StoreMarker,
    pub(super) approval: canaveral_domain::SignedRecoveryApproval,
    pub(super) candidate: StoreMarker,
    pub(super) proof: Receipt,
    pub(super) now: u64,
}

/// The one child this test spawned. Dropping it kills and reaps only it.
struct Spawned(Child);

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The child's working directory, if it is a temporary directory holding
/// the token the parent wrote for this child. Refusals name no path or token.
fn authorized_directory(token: &str) -> PathBuf {
    let temporary = fs::canonicalize(std::env::temp_dir()).expect("no temporary directory");
    let directory = std::env::current_dir()
        .and_then(fs::canonicalize)
        .expect("no working directory");
    assert!(
        directory.starts_with(&temporary) && directory != temporary,
        "the child opens only a temporary directory"
    );
    let file = directory.join(TOKEN_FILE);
    assert!(
        sole_regular_file(&file) && fs::read_to_string(&file).is_ok_and(|found| found == token),
        "the directory is not authorized for this child"
    );
    directory
}

fn sole_regular_file(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.file_type().is_file() && metadata.nlink() == 1)
}

/// The fixed store file inside the authorized directory. A work copy must
/// also sit in a private `survivor-<i>` directory of a driver work directory.
fn child_store(directory: &Path, store: ChildStore) -> PathBuf {
    let path = match store {
        ChildStore::Fixture => directory.join("store.db"),
        ChildStore::WorkCopy => {
            let named = |path: Option<&Path>, prefix: &str| {
                path.and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix))
            };
            assert!(
                named(Some(directory), "survivor-")
                    && named(directory.parent(), super::deployed_copy::WORK)
                    && directory
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.mode() & 0o777 == 0o700),
                "the directory is not a private work copy"
            );
            directory.join(super::deployed_copy::STORE)
        }
    };
    assert!(sole_regular_file(&path), "the store is not a regular file");
    path
}

#[tokio::test]
async fn conversion_crash_child() {
    let Ok(token) = std::env::var(TOKEN) else {
        return;
    };
    let directory = authorized_directory(&token);
    let mut request = Vec::new();
    std::io::stdin()
        .lock()
        .take(REQUEST_LIMIT)
        .read_to_end(&mut request)
        .expect("the request is unreadable");
    let Ok(request) = serde_json::from_slice::<Request>(&request) else {
        panic!("the request is malformed");
    };
    let path = child_store(&directory, request.store);
    // The ordinary survivor path: persist the conversion, then reply.
    let receipt = intake(
        RecoveryEntry::Enabled,
        &path,
        request.local,
        request.approval,
        Some(CandidateProof {
            authenticated_candidate: request.candidate,
            receipt: request.proof,
        }),
        request.now,
    )
    .await
    .unwrap();
    println!("{REPLY}{}", serde_json::to_string(&receipt).unwrap());
    // The parent's kill ends this process. The limit only stops an orphan.
    tokio::time::sleep(crate::STARTUP_TIMEOUT * 3).await;
}

/// Run a survivor's conversion in a child, read its durable reply and kill
/// exactly that child before anyone records the reply. Only the `Child`
/// handle spawned here is signalled and reaped, also on every failure.
pub(super) fn convert_in_child_and_kill(
    directory: &Path,
    request: &Request,
) -> Result<Receipt, &'static str> {
    let token = Uuid::new_v4().to_string();
    let token_file = directory.join(TOKEN_FILE);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&token_file)
        .and_then(|mut file| file.write_all(token.as_bytes()))
        .map_err(|_| "the child could not be authorized")?;
    let request = serde_json::to_vec(request).map_err(|_| "the request could not be encoded")?;
    let executable = std::env::current_exe().map_err(|_| "the test executable is unknown")?;
    let mut child = Spawned(
        Command::new(executable)
            .args(["--exact", CHILD_TEST, "--nocapture"])
            .current_dir(directory)
            .env(TOKEN, &token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "the child could not be spawned")?,
    );
    // Dropping the pipe after the write ends the child's request.
    child
        .0
        .stdin
        .take()
        .ok_or("the child has no input pipe")?
        .write_all(&request)
        .map_err(|_| "the child did not take its request")?;
    let stdout = child
        .0
        .stdout
        .take()
        .ok_or("the child has no output pipe")?;
    let (sender, replies) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Some((_, reply)) = line.split_once(REPLY) {
                let _ = sender.send(reply.to_owned());
            }
        }
    });
    let reply = replies
        .recv_timeout(crate::STARTUP_TIMEOUT)
        .map_err(|_| "the child did not reply with its durable receipt")?;
    // The child is still running when its reply has been read.
    if !matches!(child.0.try_wait(), Ok(None)) {
        return Err("the child ended before it was killed");
    }
    child
        .0
        .kill()
        .map_err(|_| "the child could not be killed")?;
    let status = child
        .0
        .wait()
        .map_err(|_| "the child could not be reaped")?;
    if status.signal() != Some(9) {
        return Err("the child did not die of the kill");
    }
    reader.join().map_err(|_| "the reply reader failed")?;
    if replies.try_recv().is_ok() {
        return Err("the child replied more than once");
    }
    fs::remove_file(token_file).map_err(|_| "the child's token could not be removed")?;
    serde_json::from_str(&reply).map_err(|_| "the child's reply is not a receipt")
}

/// The ordinary entry point refuses a surrendered old voter before it can
/// join or vote, and the refusal leaves the store byte-for-byte unchanged.
async fn assert_old_epoch_refused(survivor: &Survivor) {
    let before = dump(&survivor.path);
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let options = ReplicationOptions::new(
        network
            .attach(PeerIdentity::from_marker(survivor.local, 1))
            .unwrap(),
    );
    assert_eq!(
        SqliteStore::open_replicated(&survivor.path, survivor.local, options)
            .await
            .err(),
        Some(OpenError::RecoverySurrendered)
    );
    assert_eq!(
        Database::open(
            survivor.path.clone(),
            OpenMode::Existing(survivor.local.into()),
            true
        )
        .err(),
        Some(OpenError::RecoverySurrendered)
    );
    assert_eq!(dump(&survivor.path), before);
}

#[tokio::test]
async fn a_converted_survivor_killed_after_its_durable_reply_never_rejoins_the_old_epoch() {
    // Survivors 1 and 2 of four, 3 and 4 lost; 2 holds the longer log.
    let (lower, higher, chosen_intent) = pair().await;
    let mut competing_intent = chosen_intent.clone();
    competing_intent.candidate = higher.local.node_id;
    competing_intent.approval_id = Uuid::from_u128(78);
    let chosen = sign(approval(&chosen_intent));
    let competing = sign(approval(&competing_intent));

    // Simultaneous operator approvals: each survivor self-pledges (D124).
    let higher_pledge = intake(
        RecoveryEntry::Enabled,
        &higher.path,
        higher.local,
        competing.clone(),
        None,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(higher_pledge.intent.candidate, higher.local.node_id);
    let lower_pledge = intake(
        RecoveryEntry::Enabled,
        &lower.path,
        lower.local,
        chosen.clone(),
        None,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(lower_pledge.intent.candidate, lower.local.node_id);

    // D120: the higher survivor converts to the lower candidate in a child
    // process, which the parent kills once it has read the durable reply.
    let request = Request {
        store: ChildStore::Fixture,
        local: higher.local,
        approval: chosen.clone(),
        candidate: lower.local,
        proof: lower_pledge.clone(),
        now: NOW,
    };
    let converted = convert_in_child_and_kill(higher.path.parent().unwrap(), &request).unwrap();
    assert_eq!(
        converted,
        Receipt {
            intent: lower_pledge.intent.clone(),
            ..higher_pledge.clone()
        }
    );

    // Restarting either old voter through the ordinary entry is refused.
    assert_old_epoch_refused(&higher).await;
    assert_old_epoch_refused(&lower).await;

    // The competing intent never proceeds: the converted survivor refuses
    // its own approval and any fresh self-pledge, and the lower candidate
    // refuses to acknowledge the higher one.
    assert_eq!(
        intake(
            RecoveryEntry::Enabled,
            &higher.path,
            higher.local,
            competing.clone(),
            None,
            NOW,
        )
        .await,
        Err(SurrenderError::ApprovalReplayed)
    );
    let mut fresh = competing_intent.clone();
    fresh.approval_id = Uuid::from_u128(79);
    assert_eq!(
        intake(
            RecoveryEntry::Enabled,
            &higher.path,
            higher.local,
            sign(approval(&fresh)),
            None,
            NOW,
        )
        .await,
        Err(SurrenderError::AlreadySurrendered)
    );
    assert_eq!(
        intake(
            RecoveryEntry::Enabled,
            &lower.path,
            lower.local,
            competing,
            Some(CandidateProof {
                authenticated_candidate: higher.local,
                receipt: higher_pledge.clone(),
            }),
            NOW,
        )
        .await,
        Err(SurrenderError::AlreadySurrendered)
    );
    assert_eq!(
        record_receipt(&lower.path, lower.local, higher.local, higher_pledge).await,
        Err(SurrenderError::ReceiptMismatch)
    );
    // Nor can the converted survivor collect as a candidate of its own.
    assert_eq!(
        collected_receipts(&higher.path, higher.local).await,
        Err(SurrenderError::ReceiptMismatch)
    );

    // The restarted survivor replays exactly the reply the kill cut off.
    let proof = Some(CandidateProof {
        authenticated_candidate: lower.local,
        receipt: lower_pledge.clone(),
    });
    assert_eq!(
        intake(
            RecoveryEntry::Enabled,
            &higher.path,
            higher.local,
            chosen,
            proof,
            NOW,
        )
        .await,
        Ok(converted.clone())
    );

    // Candidate collection proceeds once, idempotently.
    let expected = [lower_pledge, converted.clone()];
    for _ in 0..2 {
        assert_eq!(
            record_receipt(&lower.path, lower.local, higher.local, converted.clone())
                .await
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        collected_receipts(&lower.path, lower.local).await.unwrap(),
        expected
    );

    // The candidate seeds from the higher survivor's longer frozen log,
    // publishes once and restarts as the sole voter of the new epoch (D123).
    let seed = seed(&lower, &higher).await;
    assert_eq!(seed.selected.local, higher.local);
    let published = publish_to(&lower).await.unwrap();
    assert_eq!(publish_to(&lower).await.unwrap(), published);
    assert!(!targeted(&higher));
    // The converted survivor is not its journal's candidate, so it never publishes.
    assert_eq!(
        publish(RecoveryEntry::Enabled, &higher.path, higher.local, effect()).await,
        Err(SurrenderError::ReceiptMismatch)
    );
    assert!(!targeted(&higher));
    let (_network, store) = start(&target(&lower), published.marker).await;
    assert!(store.is_sole_voter().await.unwrap());
    store.shutdown().await.unwrap();
    let (_network, store) = start(&target(&lower), published.marker).await;
    assert!(store.is_sole_voter().await.unwrap());
    store.shutdown().await.unwrap();

    // Both frozen old voters still refuse the ordinary entry.
    assert_old_epoch_refused(&higher).await;
    assert_old_epoch_refused(&lower).await;
}
