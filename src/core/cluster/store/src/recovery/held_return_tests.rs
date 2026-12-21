//! The `held-return` stage of the offline rehearsal driver, for one survivor
//! of two whose only holds are keyed protected renewal confirmations (D123).
//! It is test code only, opted in like every other stage, and changes no
//! production path, format or gate. It is the one-of-two `return-lost` stage
//! (proofs 7 and 8) run on the `held-grant` publication, and it leaves both
//! of those stages as they were.
//!
//! Before intake it reads the selected survivor's frozen copy twice over:
//! the keyed confirmations through the `held-grant` checks (key, filed
//! position, grant content, old epoch, the store's own validity and restore
//! checks), and the durable execution records themselves, the admission
//! and permit rows of the lease ledger in the store's records. Every held
//! confirmation must name an execution whose admission row is there. When
//! it does not, or a lease row cannot be read, the stage cannot bind the
//! confirmations to a durable execution and skips publication with a fixed
//! reason. It skips every other hold or unapplied tail as `held-grant` does.
//!
//! It then runs the `held-grant` publication, read-back and both starts,
//! and the exact `return-lost` rehearsal on the published image: the same
//! old-epoch and cleanup refusals, the quarantine, the promotion and the
//! old-incarnation negatives and new-incarnation controls. At five
//! checkpoints of that return (before the join, after the quarantine
//! restart, after the promotion, after the promoted node's restart and at
//! the end) it reads the running store's file again and requires, on top of
//! the store's own checks of the keyed confirmations:
//!
//! - every confirmation as the source held it, with nothing more,
//! - every admission and permit row of the source's lease ledger byte for
//!   byte, and no admission or permit the source did not hold, so that no
//!   further execution has been assigned.
//!
//! A difference, or a check that cannot be completed after publication, is a
//! refusal. If the return itself is skipped, the held check is reported as
//! skipped with that reason.
//!
//! It exercises store mechanics under a test clock and a memory transport
//! only. It claims no virtual machine liveness and no recovery of a live
//! cluster, and it makes no store eligible to run. Nothing printed names a
//! node, an execution, a key or a grant.

use super::super::super::grant::{committing_term, keyed_grants, save_grant};
use super::*;
use super::{held_grant::HeldGrants, rejoin_stage};
use rusqlite::OpenFlags;

/// The durable execution records of one store: what the lease ledger
/// admitted, the lease permits, and the keyed confirmations filed for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Executions {
    /// By execution generation: the admission record's stored bytes.
    admissions: BTreeMap<Uuid, Vec<u8>>,
    /// The other lease records (permits), by stored key.
    permits: BTreeMap<Vec<u8>, Vec<u8>>,
    /// By execution key: the filed position and the stored grant bytes.
    confirmations: BTreeMap<Uuid, (i64, Vec<u8>)>,
}

/// Read the lease ledger and the confirmations of a store, or the fixed
/// reason a record could not be read as one.
fn read(db: &Connection) -> StorageResult<Result<Executions, &'static str>> {
    // The pinned JSON key format puts both lease_admission and lease_permit
    // in this byte range.
    let rows = {
        let mut statement = db
            .prepare("SELECT key, data FROM records WHERE key >= ?1 AND key < ?2")
            .map_err(sql_error)?;
        let rows = statement
            .query_map(
                [
                    br#"{"kind":"lease_"#.as_slice(),
                    br#"{"kind":"lease`"#.as_slice(),
                ],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .map_err(sql_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?
    };
    let mut admissions = BTreeMap::new();
    let mut permits = BTreeMap::new();
    for (key, data) in rows {
        let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&key) else {
            return Ok(Err("lease-record-unreadable"));
        };
        match parsed["kind"].as_str() {
            Some("lease_admission") => {
                let Some(id) = parsed["value"]
                    .as_str()
                    .and_then(|value| Uuid::parse_str(value).ok())
                else {
                    return Ok(Err("lease-admission-unreadable"));
                };
                admissions.insert(id, data);
            }
            Some("lease_permit") => {
                permits.insert(key, data);
            }
            _ => return Ok(Err("lease-record-unknown")),
        }
    }
    let mut statement = db
        .prepare("SELECT execution_id, position, grant FROM renewal_confirmations")
        .map_err(sql_error)?;
    let filed = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Vec<u8>>(2)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let mut confirmations = BTreeMap::new();
    for (key, position, grant) in filed {
        let Ok(key) = Uuid::from_slice(&key) else {
            return Ok(Err("confirmation-unreadable"));
        };
        confirmations.insert(key, (position, grant));
    }
    Ok(Ok(Executions {
        admissions,
        permits,
        confirmations,
    }))
}

impl Executions {
    /// Bind every held confirmation to a durable execution: the same keys
    /// and filed positions in the raw rows, and an admission row for each.
    fn bind(&self, held: &HeldGrants) -> Result<(), &'static str> {
        let filed: BTreeMap<_, _> = self
            .confirmations
            .iter()
            .map(|(key, (position, _))| (*key, *position))
            .collect();
        let read: BTreeMap<_, _> = held
            .grants
            .iter()
            .map(|(key, (position, _))| (*key, i64::try_from(*position).ok()))
            .collect();
        if filed.len() != read.len()
            || filed
                .iter()
                .any(|(key, position)| read.get(key) != Some(&Some(*position)))
        {
            return Err("held-confirmations-unbound");
        }
        if held
            .grants
            .keys()
            .any(|key| !self.admissions.contains_key(key))
        {
            return Err("held-execution-without-admission");
        }
        Ok(())
    }

    /// Require `source`'s durable executions exactly, with a fixed text
    /// naming `place`.
    fn same_as(&self, source: &Self, place: &str) -> Result<(), Refusal> {
        let refused = |reason: String| Err(Refusal(reason));
        if source
            .admissions
            .keys()
            .any(|key| !self.admissions.contains_key(key))
        {
            return refused(format!(
                "a durable execution of the selected source is missing from the {place} store"
            ));
        }
        if self.admissions.len() != source.admissions.len() {
            return refused(format!(
                "the {place} store admitted an execution the selected source did not"
            ));
        }
        if self.admissions != source.admissions {
            return refused(format!("the {place} store changed a durable admission"));
        }
        if self.permits.len() > source.permits.len()
            || self
                .permits
                .keys()
                .any(|key| !source.permits.contains_key(key))
        {
            return refused(format!(
                "the {place} store holds a permit the selected source did not"
            ));
        }
        if self.permits != source.permits {
            return refused(format!(
                "the {place} store lost or changed a permit of the selected source"
            ));
        }
        if self.confirmations != source.confirmations {
            return refused(format!(
                "the {place} store changed a held confirmation or its filing"
            ));
        }
        Ok(())
    }
}

/// What the return must leave exactly as the selected source held it.
pub(super) struct Watch<'a> {
    pub(super) held: &'a HeldGrants,
    pub(super) executions: &'a Executions,
    /// The old epoch, which every held grant still names.
    pub(super) old_epoch: u64,
}

impl Watch<'_> {
    /// Compare the store file at `path`, which may be running, with the
    /// source. The store's own checks run first, on the keyed grants; then
    /// the raw rows of the lease ledger and the confirmations.
    pub(super) fn unchanged(
        &self,
        path: &Path,
        marker: StoreMarker,
        place: &str,
    ) -> Result<(), Refusal> {
        let unreadable = || Refusal(format!("the {place} store's executions could not be read"));
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| unreadable())?;
        db.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| unreadable())?;
        held_grant::compare(&db, marker, self.old_epoch, self.held, place)
            .map_err(|_| unreadable())??;
        match read(&db).map_err(|_| unreadable())? {
            Ok(found) => found.same_as(self.executions, place),
            Err(_) => Err(unreadable()),
        }
    }
}

/// The selected survivor's durable executions, read from its frozen copy
/// before intake writes anything to it, bound to the held confirmations.
/// An execution record that cannot be bound is a fixed skip, not a pass.
pub(super) async fn bind(
    cut: &Cut,
    held: &HeldGrants,
    report: &mut Report,
) -> Result<Result<Executions, &'static str>, Refusal> {
    let selected = &cut.survivors[cut.selected];
    let db = open_copy(selected.copy.path.clone(), selected.copy.marker).await?;
    let result = db.run(|handle| read(&handle.connection)).await;
    db.close()
        .await
        .or_else(|_| refuse("could not close a private copy"))?;
    let found = result.or_else(|_| refuse("a private copy could not be read"))?;
    let found = match found {
        Ok(found) => found,
        Err(reason) => return Ok(Err(reason)),
    };
    if let Err(reason) = found.bind(held) {
        return Ok(Err(reason));
    }
    report.put(
        "held_return_scope",
        "store-mechanics-test-clock-memory-transport-only",
    );
    report.put("held_return_source_executions", found.admissions.len());
    report.put("held_return_source_permits", found.permits.len());
    Ok(Ok(found))
}

/// Seed and publish under the `held-grant` rules, and also only when the
/// confirmations bind to durable executions. Otherwise stop after intake.
pub(super) async fn seed_and_publish(
    cut: &Cut,
    taken: &Taken,
    held: &HeldGrants,
    bound: &Result<Executions, &'static str>,
    report: &mut Report,
) -> Result<Option<VerifiedPublication>, Refusal> {
    let skip = held_grant::skip_reason(cut, held).or(bound.as_ref().err().copied());
    if let Some(reason) = skip {
        report.put("seed", format!("skipped:{reason}"));
        report.put("publish", "skipped");
        report.put("held_return", format!("skipped:{reason}"));
        return Ok(None);
    }
    seed_publish_and_read_back(cut, taken, Some(held), report)
        .await
        .map(Some)
}

/// The `return-lost` rehearsal on the held publication, watched at each
/// checkpoint.
pub(super) async fn rehearse(
    published: &VerifiedPublication,
    cut: &Cut,
    expected: &Expected<'_>,
    executions: &Executions,
    commands: ReturnCommands,
    report: &mut Report,
) -> Result<(), Refusal> {
    let Some(held) = published.held.as_ref() else {
        return refuse("the held-return stage published no held grants");
    };
    let watch = Watch {
        held,
        executions,
        old_epoch: expected.epoch,
    };
    rejoin_stage::return_lost::rehearse(published, cut, expected, Some(&watch), commands, report)
        .await?;
    match report.get("return_lost") {
        Some(returned) if returned.starts_with("returned:") => {
            report.put("held_return_executions_unchanged", true);
            report.put("held_return_new_executions", 0);
            report.put("held_return_changed_confirmations", 0);
            report.put("held_return", "verified");
        }
        Some(other) => {
            let reason = other.strip_prefix("skipped:").unwrap_or("not-returned");
            let reason = format!("skipped:return-{reason}");
            report.put("held_return", reason);
        }
        None => return refuse("the return-lost rehearsal reported nothing"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Regular tests on real keyed grants in private fixture stores.

use super::rejoin_stage::return_lost::{enroll, enrolled_lone, Frozen};

/// One survivor of two, holding one real keyed confirmation and its
/// admission and no other hold, frozen on a planted roster whose lost
/// voter's row records an enrolment key.
pub(super) async fn held_lone(frozen: Frozen) -> Survivor {
    let lone = held_grant::renewed(CANDIDATE).await;
    plant_roster(&[&lone], 2, lone.membership().log_id().unwrap());
    enroll(&lone, frozen);
    lone
}

async fn held_return_run(survivors: &[&Survivor]) -> Result<Report, Refusal> {
    let root = Root::new(survivors);
    let (_, digest) = root.derive_and_sign(survivors.len()).await;
    root.run(Stage::HeldReturn, &digest).await
}

/// The driver's derive, intake, held publication and read-back on a private
/// copy of one survivor of two, keeping the source's executions.
pub(super) async fn held_publication(
    lone: &Survivor,
) -> (
    tempfile::TempDir,
    Cut,
    usize,
    VerifiedPublication,
    Executions,
) {
    let work = tempfile::tempdir().unwrap();
    let directory = work.path().join("survivor-0");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let path = directory.join(STORE);
    fs::write(&path, frozen_bytes(lone)).unwrap();
    let copies = [CopiedStore {
        index: 0,
        path,
        marker: lone.local,
    }];
    let mut report = Report::default();
    let cut = Cut::check(&copies, &mut report).await.unwrap();
    let held = held_grant::source(&cut, &mut report).await.unwrap();
    let bound = bind(&cut, &held, &mut report).await.unwrap();
    let manifest = work.path().join("manifest-0.json");
    fs::write(&manifest, serde_json::to_vec(&cut.manifest(0)).unwrap()).unwrap();
    let approvals = vec![serde_json::from_slice(&sign_manifest(&manifest)).unwrap()];
    let taken = take_in(&cut, approvals, NOW, Flow::Sequential, &mut report)
        .await
        .unwrap();
    let published = seed_and_publish(&cut, &taken, &held, &bound, &mut report)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.get("readback"), Some("verified"));
    (work, cut, taken.candidate, published, bound.unwrap())
}

/// The source's lease rows and keyed grants, read directly with SQL, apart
/// from this module's own reader.
fn lease_rows(db: &Connection) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut statement = db
        .prepare(
            "SELECT key, data FROM records
             WHERE json_extract(CAST(key AS TEXT), '$.kind') IN ('lease_admission', 'lease_permit')
             ORDER BY key",
        )
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// What a held return must report, in addition to the returned fields.
const HELD_RETURNED: [(&str, &str); 22] = [
    ("stage", "held-return"),
    ("survivors", "1"),
    ("voters", "2"),
    ("lost_voters", "1"),
    (
        "held_grant_scope",
        "store-mechanics-test-clock-memory-transport-only",
    ),
    ("held_grant_source_confirmations", "1"),
    ("held_grant_source_valid", "true"),
    ("held_grant_source_restorable", "true"),
    ("held_grant_other_survivor_confirmations", "0"),
    (
        "held_return_scope",
        "store-mechanics-test-clock-memory-transport-only",
    ),
    ("held_return_source_executions", "1"),
    ("seed", "journaled"),
    ("publish", "published"),
    ("readback", "verified"),
    ("readback_carried_confirmations", "1"),
    ("readback_carried_confirmations_unchanged", "true"),
    ("readback_new_epoch_confirmations", "0"),
    ("held_grant_starts_carried_unchanged", "2"),
    ("held_grant_starts_new_epoch_confirmations", "0"),
    ("held_return_checkpoints", "5"),
    ("held_return_executions_unchanged", "true"),
    ("held_return_new_executions", "0"),
];

#[tokio::test]
async fn the_held_return_stage_returns_the_lost_voter_with_every_held_execution_unchanged() {
    let lone = held_lone(Frozen::default()).await;
    let original = frozen_bytes(&lone);
    let root = Root::new(&[&lone]);
    let (derived, digest) = root.derive_and_sign(1).await;
    for (field, value) in [
        ("tail_applied", "true"),
        ("renewal_confirmations", "1"),
        ("maintenance_offers", "0"),
        ("loss_pins", "0"),
        ("promise_reservations", "0"),
    ] {
        let key = format!("survivor_0_{field}");
        assert_eq!(derived.get(&key), Some(value), "{key}");
    }

    // The unchanged ordinary one-of-two stages skip the same holds, and
    // neither of the stages this one combines accepts the image.
    for stage in [Stage::Publish, Stage::Restart, Stage::ReturnLost] {
        let skipped = root.run(stage, &digest).await.unwrap();
        assert_eq!(
            skipped.get("seed"),
            Some("skipped:holds-present"),
            "{stage:?}"
        );
        assert_eq!(skipped.get("readback"), None, "{stage:?}");
        assert_eq!(skipped.get("held_return"), None, "{stage:?}");
        assert_eq!(skipped.get("held_return_scope"), None, "{stage:?}");
    }
    assert_eq!(
        root.run(Stage::HeldGrant, &digest).await.err(),
        Some(Refusal("held-grant requires two survivors of four".into()))
    );

    let result = root.run(Stage::HeldReturn, &digest).await.unwrap();
    for (field, value) in HELD_RETURNED {
        assert_eq!(result.get(field), Some(value), "{field}");
    }
    for (key, value) in return_lost_fields() {
        assert_eq!(result.get(key), Some(value), "{key}");
    }
    assert_eq!(result.get("held_return_changed_confirmations"), Some("0"));
    assert_eq!(result.get("held_return"), Some("verified"));
    assert_eq!(
        result.get("return_lost"),
        Some("returned:control-role-not-restored")
    );
    assert_eq!(result.get("first_start"), Some("verified"));
    assert_eq!(result.get("restart"), Some("verified"));
    assert_eq!(result.get("inputs_unchanged"), Some("true"));
    // A carried confirmation is never an ordinary hold, no other survivor
    // is fenced, and `held-grant` and `rejoin` report nothing here.
    for absent in [
        "readback_active_holds",
        "held_grant",
        "rejoin",
        "fenced_open_refusals",
        "crash_child_deaths",
    ] {
        assert_eq!(result.get(absent), None, "{absent}");
    }
    root.assert_clean();
    assert_eq!(frozen_bytes(&lone), original);

    // Nothing printed names a node, an execution, a key or a grant.
    let printed = format!("{:?}", result.0);
    let grants = keyed_grants(&lone.db());
    for secret in [
        lone.local.node_id.to_string(),
        Uuid::from_u128(2).to_string(),
        lone.local.installation_id.to_string(),
        "offline-rehearsal-rejoined-mesh-key".to_owned(),
        "mesh-key-2".to_owned(),
    ]
    .into_iter()
    .chain(grants.keys().map(Uuid::to_string))
    {
        assert!(!printed.contains(&secret));
    }
    assert!(!printed.contains("mesh-key") && !printed.contains("lease_"));
}

/// The `return-lost` fields the held stage must keep exactly.
fn return_lost_fields() -> [(&'static str, &'static str); 18] {
    [
        ("return_lost_old_epoch_refusals", "2"),
        ("return_lost_current_epoch_offer", "refused"),
        ("return_lost_wrong_enrolment", "refused"),
        ("return_lost_revoked_mesh_key", "refused"),
        ("return_lost_early_admission", "refused"),
        ("return_lost_join", "quarantined"),
        ("return_lost_quarantine_restart", "verified"),
        ("return_lost_quarantine_admission", "refused"),
        ("return_lost_wrong_cleanup_refusals", "4"),
        ("return_lost_promotion", "promoted"),
        ("return_lost_other_revocations", "unchanged"),
        ("return_lost_unrelated_records", "unchanged"),
        ("return_lost_authority", "none-restored"),
        ("return_lost_voter_claim", "none"),
        ("return_lost_earlier_incarnation_refusals", "6"),
        ("return_lost_new_incarnation_controls", "6"),
        ("held_return_checkpoints", "5"),
        ("held_return", "verified"),
    ]
}

#[tokio::test]
async fn the_held_executions_after_the_return_equal_the_sources_by_independent_comparison() {
    let lone = held_lone(Frozen::default()).await;
    let (_work, cut, winner, published, executions) = held_publication(&lone).await;
    let expected = Expected::of(&cut, winner, &published.receipt)
        .unwrap()
        .holding(published.held.as_ref());
    let mut report = Report::default();
    rehearse(
        &published,
        &cut,
        &expected,
        &executions,
        ReturnCommands::Nodes,
        &mut report,
    )
    .await
    .unwrap();
    assert_eq!(report.get("held_return"), Some("verified"));
    assert_eq!(report.get("held_return_checkpoints"), Some("5"));

    // After the whole return, with the store stopped, the published image's
    // durable execution and confirmation are the source's, by direct SQL
    // and the grant helpers, not by the stage's own reader.
    let source = lone.db();
    let after = Connection::open(&published.target).unwrap();
    let admitted = lease_rows(&source);
    assert!(!admitted.is_empty());
    assert_eq!(lease_rows(&after), admitted);
    let held = keyed_grants(&source);
    assert_eq!(held.len(), 1);
    assert_eq!(keyed_grants(&after), held);
    // The one execution the source admitted is the one it confirmed, and
    // it is the only admission: the return assigned no other.
    let admissions: Vec<_> = lease_rows(&after)
        .into_iter()
        .filter(|(key, _)| String::from_utf8_lossy(key).contains("lease_admission"))
        .collect();
    assert_eq!(admissions.len(), 1);
    let key = held.keys().next().unwrap().to_string();
    assert!(String::from_utf8_lossy(&admissions[0].0).contains(&key));
    // The returned node is promoted and holds no control authority.
    let row = nodes(&published.target)
        .remove(&Uuid::from_u128(2))
        .unwrap();
    assert_eq!(row.cluster.state, canaveral_domain::NodeState::Active);
    assert_eq!(row.cluster.incarnation, 2);
    assert!(!row.cluster.roles.control);
}

#[tokio::test]
async fn the_watch_refuses_an_execution_or_confirmation_that_differs_from_the_source() {
    let lone = held_lone(Frozen::default()).await;
    let (work, cut, winner, published, executions) = held_publication(&lone).await;
    let held = published.held.as_ref().unwrap();
    let expected = Expected::of(&cut, winner, &published.receipt)
        .unwrap()
        .holding(Some(held));
    let watch = Watch {
        held,
        executions: &executions,
        old_epoch: expected.epoch,
    };
    let key = *held.grants.keys().next().unwrap();
    let marker = expected.marker;
    let copy = |name: &str| {
        let path = work.path().join(name);
        fs::copy(&published.target, &path).unwrap();
        path
    };
    let untouched = copy("untouched.db");
    assert_eq!(watch.unchanged(&untouched, marker, "returned"), Ok(()));

    type Tamper = fn(&Connection, Uuid);
    let cases: [(Tamper, &str); 6] = [
        (
            |db, key| {
                let key = serde_json::to_vec(
                    &serde_json::json!({ "kind": "lease_admission", "value": key.to_string() }),
                )
                .unwrap();
                db.execute("DELETE FROM records WHERE key = ?1", [key])
                    .unwrap();
            },
            "a held grant's validity or restorability changed in the returned store",
        ),
        (
            |db, _| {
                let data: Vec<u8> = db
                    .query_row(
                        "SELECT data FROM records WHERE json_extract(CAST(key AS TEXT), '$.kind') \
                         = 'lease_admission'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                let mut changed = data.clone();
                *changed.last_mut().unwrap() ^= 1;
                db.execute(
                    "UPDATE records SET data = ?1 WHERE data = ?2",
                    rusqlite::params![changed, data],
                )
                .unwrap();
            },
            "a held grant's validity or restorability changed in the returned store",
        ),
        (
            |db, _| {
                db.execute("DELETE FROM renewal_confirmations", []).unwrap();
            },
            "a held grant of the selected source is missing from the returned store",
        ),
        (
            |db, key| {
                db.execute(
                    "UPDATE renewal_confirmations SET position = position + 1000
                     WHERE execution_id = ?1",
                    [key.as_bytes().as_slice()],
                )
                .unwrap();
            },
            "a held grant is filed at another position",
        ),
        (
            |db, key| {
                let mut grant = keyed_grants(db).remove(&key).unwrap();
                *committing_term(&mut grant) = 9.into();
                save_grant(db, key, &grant);
            },
            "the returned store changed a held grant",
        ),
        (
            |db, _| {
                let admission: Vec<u8> = db
                    .query_row(
                        "SELECT data FROM records WHERE json_extract(CAST(key AS TEXT), '$.kind') \
                         = 'lease_admission'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                // A second execution the source never admitted.
                db.execute(
                    "INSERT INTO records (key, data) VALUES (?1, ?2)",
                    rusqlite::params![
                        serde_json::to_vec(&serde_json::json!({
                            "kind": "lease_admission",
                            "value": Uuid::from_u128(0xE7).to_string()
                        }))
                        .unwrap(),
                        admission
                    ],
                )
                .unwrap();
            },
            "the returned store admitted an execution the selected source did not",
        ),
    ];
    for (index, (tamper, reason)) in cases.into_iter().enumerate() {
        let path = copy(&format!("case-{index}.db"));
        tamper(&Connection::open(&path).unwrap(), key);
        assert_eq!(
            watch.unchanged(&path, marker, "returned").err(),
            Some(Refusal(reason.into())),
            "{reason}"
        );
    }
    // A permit the source never held.
    let path = copy("permit.db");
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO records (key, data) VALUES (?1, x'00')",
            [
                serde_json::to_vec(&serde_json::json!({ "kind": "lease_permit", "value": 9999 }))
                    .unwrap(),
            ],
        )
        .unwrap();
    assert_eq!(
        watch.unchanged(&path, marker, "returned").err(),
        Some(Refusal(
            "the returned store holds a permit the selected source did not".into()
        ))
    );
}

#[tokio::test]
async fn the_execution_comparison_names_each_way_the_return_could_differ() {
    let lone = held_lone(Frozen::default()).await;
    let (_work, _cut, _winner, _published, source) = held_publication(&lone).await;
    assert_eq!(source.same_as(&source, "returned"), Ok(()));
    let key = *source.admissions.keys().next().unwrap();
    let refusal = |changed: &Executions| changed.same_as(&source, "returned").err().unwrap().0;

    let mut changed = source.clone();
    changed.admissions.remove(&key);
    assert_eq!(
        refusal(&changed),
        "a durable execution of the selected source is missing from the returned store"
    );
    let mut changed = source.clone();
    changed.admissions.insert(Uuid::from_u128(0xE7), vec![1]);
    assert_eq!(
        refusal(&changed),
        "the returned store admitted an execution the selected source did not"
    );
    let mut changed = source.clone();
    changed.admissions.get_mut(&key).unwrap().push(0);
    assert_eq!(
        refusal(&changed),
        "the returned store changed a durable admission"
    );
    let mut changed = source.clone();
    changed.permits.insert(b"p".to_vec(), vec![1]);
    assert_eq!(
        refusal(&changed),
        "the returned store holds a permit the selected source did not"
    );
    let mut changed = source.clone();
    changed.confirmations.get_mut(&key).unwrap().0 += 1;
    assert_eq!(
        refusal(&changed),
        "the returned store changed a held confirmation or its filing"
    );
    // Binding: an admission for each held confirmation, at its own position.
    let held = {
        let (_, _, _, published, _) = held_publication(&lone).await;
        published.held.unwrap()
    };
    assert_eq!(source.bind(&held), Ok(()));
    let mut changed = source.clone();
    changed.admissions.clear();
    assert_eq!(changed.bind(&held), Err("held-execution-without-admission"));
    let mut changed = source.clone();
    changed.confirmations.clear();
    assert_eq!(changed.bind(&held), Err("held-confirmations-unbound"));
}

#[tokio::test]
async fn the_return_refuses_when_the_executions_it_must_keep_differ_at_its_first_checkpoint() {
    let lone = held_lone(Frozen::default()).await;
    let (_work, cut, winner, published, executions) = held_publication(&lone).await;
    let expected = Expected::of(&cut, winner, &published.receipt)
        .unwrap()
        .holding(published.held.as_ref());
    // The source claims one more execution than the published image holds.
    let mut claimed = executions.clone();
    claimed
        .admissions
        .insert(Uuid::from_u128(0xE7), b"extra".to_vec());
    let mut report = Report::default();
    assert_eq!(
        rehearse(
            &published,
            &cut,
            &expected,
            &claimed,
            ReturnCommands::Nodes,
            &mut report
        )
        .await
        .err(),
        Some(Refusal(
            "a durable execution of the selected source is missing from the returning store".into()
        ))
    );
    assert_eq!(report.get("held_return"), None);
    // Or one fewer: the published image holds an execution it did not.
    let mut fewer = executions.clone();
    fewer.admissions.clear();
    assert_eq!(
        rehearse(
            &published,
            &cut,
            &expected,
            &fewer,
            ReturnCommands::Nodes,
            &mut report
        )
        .await
        .err(),
        Some(Refusal(
            "the returning store admitted an execution the selected source did not".into()
        ))
    );
}

#[tokio::test]
async fn the_held_return_stage_skips_what_it_cannot_bind_or_rehearse() {
    // A confirmation whose execution has no admission row cannot be bound.
    let lone = held_lone(Frozen::default()).await;
    let removed = lone
        .db()
        .execute(
            "DELETE FROM records
             WHERE json_extract(CAST(key AS TEXT), '$.kind') = 'lease_admission'",
            [],
        )
        .unwrap();
    assert_eq!(removed, 1);
    let skipped = held_return_run(&[&lone]).await.unwrap();
    assert_eq!(
        skipped.get("seed"),
        Some("skipped:held-execution-without-admission")
    );
    assert_eq!(
        skipped.get("held_return"),
        Some("skipped:held-execution-without-admission")
    );
    assert_eq!(skipped.get("publish"), Some("skipped"));
    assert_eq!(skipped.get("restart"), Some("skipped:publication-skipped"));
    assert_eq!(
        skipped.get("return_lost"),
        Some("skipped:publication-skipped")
    );
    assert_eq!(skipped.get("readback"), None);
    assert_eq!(skipped.get("first_start"), None);
    assert_eq!(skipped.get("held_return_scope"), None);

    // A lease record that is not an admission or permit cannot be read.
    let lone = held_lone(Frozen::default()).await;
    lone.db()
        .execute(
            "INSERT INTO records (key, data) VALUES (?1, x'00')",
            [br#"{"kind":"lease_zzz"}"#.as_slice()],
        )
        .unwrap();
    let skipped = held_return_run(&[&lone]).await.unwrap();
    assert_eq!(
        skipped.get("held_return"),
        Some("skipped:lease-record-unknown")
    );
    assert_eq!(skipped.get("readback"), None);

    // No keyed confirmation at all: the plain one-of-two fixture.
    let plain = enrolled_lone(Frozen::default()).await;
    let skipped = held_return_run(&[&plain]).await.unwrap();
    assert_eq!(skipped.get("held_grant_source_confirmations"), Some("0"));
    assert_eq!(skipped.get("seed"), Some("skipped:no-held-grant"));
    assert_eq!(skipped.get("held_return"), Some("skipped:no-held-grant"));
    assert_eq!(skipped.get("restart"), Some("skipped:publication-skipped"));
    assert_eq!(skipped.get("readback"), None);

    // Another kind of hold beside the keyed confirmation.
    let lone = held_lone(Frozen::default()).await;
    lone.db()
        .execute(
            "INSERT INTO loss_pins (position, digest, evidence) VALUES (1, x'00', x'00')",
            [],
        )
        .unwrap();
    let skipped = held_return_run(&[&lone]).await.unwrap();
    assert_eq!(skipped.get("seed"), Some("skipped:other-holds-present"));
    assert_eq!(
        skipped.get("held_return"),
        Some("skipped:other-holds-present")
    );
    assert_eq!(skipped.get("first_start"), None);

    // An unapplied entry in the selected log.
    let lone = held_lone(Frozen::default()).await;
    lone.extend(lone.applied().committed_leader_id().term + 1);
    let skipped = held_return_run(&[&lone]).await.unwrap();
    assert_eq!(skipped.get("seed"), Some("skipped:replay-tail-not-empty"));
    assert_eq!(
        skipped.get("held_return"),
        Some("skipped:replay-tail-not-empty")
    );
    assert_eq!(skipped.get("readback"), None);
}

#[tokio::test]
async fn the_held_return_stage_skips_the_return_but_still_carries_the_held_executions() {
    // The frozen row records no enrolment key to rejoin under.
    let lone = held_lone(Frozen {
        no_enrolment: true,
        ..Frozen::default()
    })
    .await;
    let skipped = held_return_run(&[&lone]).await.unwrap();
    assert_eq!(skipped.get("readback"), Some("verified"));
    assert_eq!(
        skipped.get("held_grant_starts_carried_unchanged"),
        Some("2")
    );
    assert_eq!(skipped.get("restart"), Some("verified"));
    assert_eq!(
        skipped.get("return_lost"),
        Some("skipped:no-frozen-enrolment")
    );
    assert_eq!(
        skipped.get("held_return"),
        Some("skipped:return-no-frozen-enrolment")
    );
    assert_eq!(skipped.get("return_lost_join"), None);
    assert_eq!(skipped.get("held_return_executions_unchanged"), None);

    // A volume copy whose presence the driver cannot report.
    let lone = held_lone(Frozen {
        lost_copy: true,
        ..Frozen::default()
    })
    .await;
    let skipped = held_return_run(&[&lone]).await.unwrap();
    assert_eq!(
        skipped.get("held_return"),
        Some("skipped:return-node-has-volume-copies")
    );
    assert_eq!(skipped.get("return_lost_join"), None);
}

#[tokio::test]
async fn the_held_return_stage_refuses_unless_one_of_two_survived_and_validates_the_source() {
    // Two survivors of four are the `held-grant` stage, not this one.
    let (candidate, source) = {
        let candidate = held_grant::renewed(CANDIDATE).await;
        let source = held_grant::renewed(SOURCE).await;
        plant_roster(
            &[&candidate, &source],
            4,
            candidate.membership().log_id().unwrap(),
        );
        (candidate, source)
    };
    assert_eq!(
        held_return_run(&[&source, &candidate]).await.err(),
        Some(Refusal("held-return requires one survivor of two".into()))
    );

    // The shared source checks refuse a forged confirmation, as in
    // `held-grant`, before anything is taken in.
    type Forge = fn(&Connection);
    let cases: [(Forge, &str); 2] = [
        (
            |db| {
                assert_eq!(
                    db.execute(
                        "UPDATE renewal_confirmations SET position = position + 1",
                        []
                    )
                    .unwrap(),
                    1
                );
            },
            "a held grant is filed at another position",
        ),
        (
            |db| {
                let (key, mut grant) = keyed_grants(db).into_iter().next().unwrap();
                grant["command"] = serde_json::Value::Null;
                save_grant(db, key, &grant);
            },
            "a held grant is not a keyed protected renewal",
        ),
    ];
    for (forge, reason) in cases {
        let lone = held_lone(Frozen::default()).await;
        forge(&lone.db());
        assert_eq!(
            held_return_run(&[&lone]).await.err(),
            Some(Refusal(reason.into())),
            "{reason}"
        );
    }
}
