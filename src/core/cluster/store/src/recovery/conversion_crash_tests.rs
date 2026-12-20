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
//! [`RecoveryEntry::Enabled`] gate. The child opens only `store.db` inside
//! the survivor's own temporary fixture directory. It checks the directory
//! against a token the parent wrote there and refuses any path outside the
//! system temporary directory. No other process is signalled.

use super::*;
use std::io::{BufRead as _, BufReader};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

const CHILD_TEST: &str = "recovery::tests::publish::conversion_crash::conversion_crash_child";
const DIRECTORY: &str = "CANAVERAL_TEST_CONVERSION_DIRECTORY";
const TOKEN: &str = "CANAVERAL_TEST_CONVERSION_TOKEN";
const REQUEST: &str = "CANAVERAL_TEST_CONVERSION_REQUEST";
const TOKEN_FILE: &str = "conversion-child.token";
const REPLY: &str = "CONVERSION_CHILD ACK ";

/// What the child's survivor is asked to take in.
#[derive(serde::Serialize, serde::Deserialize)]
struct Request {
    local: StoreMarker,
    approval: canaveral_domain::SignedRecoveryApproval,
    candidate: StoreMarker,
    proof: Receipt,
}

/// The one child this test spawned. Dropping it kills and reaps only it.
struct Spawned(Child);

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The survivor's store, but only inside its own fixture directory: the
/// directory must lie in the system temporary directory and hold the token
/// the parent wrote for this child.
fn fixture_store(directory: &Path, token: &str) -> PathBuf {
    let temporary = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let directory = std::fs::canonicalize(directory).unwrap();
    assert!(
        directory.starts_with(&temporary) && directory != temporary,
        "the child opens only a fixture directory"
    );
    assert_eq!(
        std::fs::read_to_string(directory.join(TOKEN_FILE)).unwrap(),
        token,
        "the directory is not this test's fixture"
    );
    directory.join("store.db")
}

#[tokio::test]
async fn conversion_crash_child() {
    let Some(directory) = std::env::var_os(DIRECTORY) else {
        return;
    };
    let path = fixture_store(Path::new(&directory), &std::env::var(TOKEN).unwrap());
    let request: Request = serde_json::from_str(&std::env::var(REQUEST).unwrap()).unwrap();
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
        NOW,
    )
    .await
    .unwrap();
    println!("{REPLY}{}", serde_json::to_string(&receipt).unwrap());
    // Only the parent's kill ends this process.
    std::future::pending::<()>().await;
}

/// Run the higher survivor's conversion in a child, read its durable reply
/// and kill exactly that child before anyone records the reply.
fn convert_in_child_and_kill(survivor: &Survivor, request: &Request) -> Receipt {
    let directory = survivor.path.parent().unwrap();
    let token = Uuid::new_v4().to_string();
    std::fs::write(directory.join(TOKEN_FILE), &token).unwrap();
    let mut child = Spawned(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--nocapture"])
            .env(DIRECTORY, directory)
            .env(TOKEN, &token)
            .env(REQUEST, serde_json::to_string(request).unwrap())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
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
        .expect("the survivor child did not reply with its durable receipt");
    // The child is still running when its reply has been read.
    assert!(child.0.try_wait().unwrap().is_none());
    child.0.kill().unwrap();
    assert_eq!(child.0.wait().unwrap().signal(), Some(9));
    reader.join().unwrap();
    assert!(replies.try_recv().is_err(), "one reply only");
    std::fs::remove_file(directory.join(TOKEN_FILE)).unwrap();
    serde_json::from_str(&reply).unwrap()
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
        local: higher.local,
        approval: chosen.clone(),
        candidate: lower.local,
        proof: lower_pledge.clone(),
    };
    let converted = convert_in_child_and_kill(&higher, &request);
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
