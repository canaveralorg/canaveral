//! Compare the cold exports of the two Linux workers with the original
//! cut. Only copies of the workers' stores are allowed into prepare_seed.
//! Evidence of timing, TLS and process death comes from the workers and
//! their observers, not this offline comparison.

use super::*;

const EXPORT_SUMS: &str = "CANAVERAL_OFFLINE_WORKERS_SUMS_SHA256";

#[tokio::test]
#[ignore = "requires two surrendered Linux worker exports and two original private copies"]
async fn installed_survivor_returns_after_the_two_worker_crashes() {
    let root = std::env::temp_dir();
    let owner = guard(&root).expect("refused competing guest trial");
    let exports = root.join("workers");
    private_directory(&exports, Some(owner)).expect("refused worker directory");
    let digest = std::env::var(EXPORT_SUMS).expect("missing worker input digest");
    let workers = Inputs::open(&exports, owner, &digest).expect("invalid worker inputs");
    let (root, work) = work_copy(&root).expect("missing private work directory");
    let result = run_guest(&root, work.path(), owner, Some(&workers)).await;
    work.close().expect("could not remove private work");
    match result {
        Ok(report) => report.print(),
        Err(Refusal(reason)) => panic!("GUEST refused: {reason}"),
    }
}

fn check_image(frozen: &CopiedStore, exported: &CopiedStore) -> Result<(), Refusal> {
    if frozen.marker != exported.marker
        || frozen.index != exported.index
        || frozen.path == exported.path
    {
        return refuse("a worker export does not belong to this survivor");
    }
    check_formats(&exported.path)?;
    // VACUUM INTO can change the physical representation. Compare every
    // table as rows. Independent retries add refusal audit entries at
    // different times. Never exclude the consumed approvals or the actual
    // surrender journal, including the peer receipt and seeded flag.
    let mut reference = dump(&frozen.path);
    let mut actual = dump(&exported.path);
    if reference.remove("recovery_approval_refusal").is_none()
        || actual.remove("recovery_approval_refusal").is_none()
        || actual != reference
    {
        return refuse("a cold worker export differs from the independently replayed cut");
    }
    Ok(())
}

/// Replay on throwaway reference copies with the store's approval verifier.
/// The reference never seeds or publishes. Require the exact same durable
/// winner, frontier and converted receipt in the two real cold exports.
pub(super) async fn accept_exports(
    cut: &mut Cut,
    approvals: Vec<SignedRecoveryApproval>,
    now: u64,
    copies: Vec<CopiedStore>,
    report: &mut Report,
) -> Result<Taken, Refusal> {
    let [lower, higher] = copies.as_slice() else {
        return refuse("the worker trial needs both cold exports");
    };
    if cut.voters.len() != 4
        || cut.survivors.len() != 2
        || cut.lost.len() != 2
        || approvals.len() != 2
        || lower.marker.node_id >= higher.marker.node_id
    {
        return refuse("worker inputs must name the two survivors of four in candidate order");
    }
    let reference = take_in(cut, approvals, now, Flow::Compete, &mut Report::default()).await?;
    if reference.candidate != 0 {
        return refuse("the lower worker is not the reference winner");
    }
    for (survivor, exported) in cut.survivors.iter().zip(&copies) {
        check_image(&survivor.copy, exported)?;
    }
    let receipts = collected_receipts(&lower.path, lower.marker)
        .await
        .map_err(|_| Refusal("the lower worker did not collect both receipts".into()))?;
    if receipts != reference.receipts || receipts.len() != 2 {
        return refuse("the cold receipts differ from the approved cut");
    }
    check_blocked_candidate(cut, higher, SurrenderError::ReceiptMismatch).await?;
    for (survivor, exported) in cut.survivors.iter_mut().zip(copies) {
        survivor.copy = exported;
    }
    report.put("worker_exports_matched", 2);
    report.put("worker_higher_publish", "refused");
    report.put("worker_receipts_collected", receipts.len());
    Ok(Taken {
        candidate: 0,
        receipts,
    })
}

pub(super) fn returning_survivor(
    published: &VerifiedPublication,
    cut: &Cut,
    candidate: usize,
) -> Result<ReturningVoter, Refusal> {
    let other = FencedSurvivor::of(cut, candidate)?
        .ok_or_else(|| Refusal("there is no surrendered survivor".into()))?;
    frozen_voter(published, cut, other.marker.node_id, Some(other))?
        .map_err(|reason| Refusal(reason.into()))
}

/// Keep both sets of files alive. The cold export stands in for the
/// workers only in these portable regressions.
struct Pair {
    _work: tempfile::TempDir,
    cut: Cut,
    approvals: Vec<SignedRecoveryApproval>,
    exports: Vec<CopiedStore>,
}

async fn pair() -> Pair {
    let (first, second) = enrolled_pair(false).await;
    let root = Root::new(&[&first, &second]);
    let (_, digest) = root.derive_and_sign(2).await;
    let owner = fs::metadata(root.path()).unwrap().uid();
    let inputs = Inputs::open(&fs::canonicalize(root.path()).unwrap(), owner, &digest).unwrap();
    let work = tempfile::tempdir().unwrap();
    let frozen = work.path().join("frozen");
    let workers = work.path().join("workers");
    for path in [&frozen, &workers] {
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let original = inputs.copy_survivors(&frozen).await.unwrap();
    let mut report = Report::default();
    let cut = Cut::check(&original, &mut report).await.unwrap();
    let approvals = inputs.approvals(&cut).unwrap();
    let exports = inputs.copy_survivors(&workers).await.unwrap();
    let workers = Cut::check(&exports, &mut report).await.unwrap();
    take_in(&workers, approvals.clone(), NOW, Flow::Compete, &mut report)
        .await
        .unwrap();
    Pair {
        _work: work,
        cut,
        approvals,
        exports,
    }
}

#[tokio::test]
async fn only_the_cold_worker_exports_seed_and_return_the_other_survivor() {
    let Pair {
        _work,
        mut cut,
        approvals,
        exports,
    } = pair().await;
    let paths = exports
        .iter()
        .map(|copy| copy.path.clone())
        .collect::<Vec<_>>();
    let originals = cut
        .survivors
        .iter()
        .map(|s| s.copy.path.clone())
        .collect::<Vec<_>>();
    let mut report = Report::default();
    let taken = accept_exports(&mut cut, approvals, NOW, exports, &mut report)
        .await
        .unwrap();
    for (expected, actual) in paths.iter().zip(&cut.survivors) {
        assert_eq!(*expected, actual.copy.path);
    }
    let published = publish_after_wait(&cut, &taken, None, &mut report, SeedWait::Fixture)
        .await
        .unwrap();
    assert_eq!(published.target, publication_target(&paths[0]).unwrap());
    assert!(originals
        .iter()
        .all(|path| !publication_target(path).unwrap().exists()));
    let expected = Expected::of(&cut, taken.candidate, &published.receipt).unwrap();
    let survivor = returning_survivor(&published, &cut, taken.candidate).unwrap();
    assert!(!cut.lost.contains(&survivor.node.previous.node_id));
    let mut session = Session::open(&published, &cut, &expected).await.unwrap();
    let result = session
        .returned(&survivor, None, ReturnCommands::Nodes, &mut report, None)
        .await;
    session.close().await.unwrap();
    result.unwrap();
    assert_eq!(report.get("worker_exports_matched"), Some("2"));
    assert_eq!(report.get("worker_higher_publish"), Some("refused"));
    assert_eq!(report.get("survivor_old_mesh_key"), Some("refused"));
    assert_eq!(report.get("survivor_fenced_starts"), Some("3"));
    assert_eq!(
        report.get("return_lost_other_revocations"),
        Some("unchanged")
    );
    assert_eq!(
        report.get("return_lost_earlier_incarnation_refusals"),
        Some("4")
    );
    assert_eq!(
        report.get("return_lost_new_incarnation_controls"),
        Some("4")
    );
}

#[tokio::test]
async fn a_missing_swapped_or_changed_worker_export_never_reaches_publication() {
    let Pair {
        _work,
        mut cut,
        approvals,
        mut exports,
    } = pair().await;
    let mut report = Report::default();
    assert!(accept_exports(
        &mut cut,
        approvals.clone(),
        NOW,
        vec![exports[0].clone()],
        &mut report
    )
    .await
    .is_err());
    exports.reverse();
    assert!(accept_exports(
        &mut cut,
        approvals.clone(),
        NOW,
        exports.clone(),
        &mut report
    )
    .await
    .is_err());
    exports.reverse();
    let old = cut.survivors[0].copy.path.clone();
    let db = Connection::open(&exports[1].path).unwrap();
    assert_eq!(db.execute("DELETE FROM recovery_approval", []).unwrap(), 2);
    drop(db);
    let result = accept_exports(&mut cut, approvals, NOW, exports, &mut report).await;
    assert!(
        matches!(result, Err(Refusal(ref message)) if message.contains("cold worker export differs"))
    );
    assert_eq!(cut.survivors[0].copy.path, old);
    assert_eq!(report.get("worker_exports_matched"), None);
}
