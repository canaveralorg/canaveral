//! The `held-grant` stage of the offline rehearsal driver. It is test code
//! only, opted in like every other stage, and changes no production path,
//! format or gate.
//!
//! The ordinary stages skip publication when any survivor carries any hold.
//! This stage attempts it only when every hold left on two survivors of
//! four is a keyed protected renewal confirmation (D123), the selected log
//! has no unapplied entry, and the selected source holds at least one such
//! confirmation. It reads each survivor's confirmations
//! before intake: its execution key, filed position, grant content, old
//! epoch, and the store's own validity and restore checks of its renewal
//! history. It then runs the `crash` flow (competition and a lost reply),
//! seeds under the test renewal gate, lets the store's own publication
//! decide, and requires every confirmation exactly as read, and nothing
//! else, in the read-back and in both isolated starts. A confirmation that
//! is missing, changed, filed elsewhere, or names the new epoch is a
//! refusal. The nonwinner's old epoch must still be refused.
//!
//! It exercises store mechanics under a test clock and a memory transport
//! only. It neither qualifies timing nor makes any store eligible to run.

use super::super::super::grant::{
    committing_term, execution_epoch, keyed_grants, renewal, save_grant, Survivor as GrantSurvivor,
};
use super::*;

/// The keyed renewal confirmations of one store, read through its own
/// codecs and checks. Never reported: the grants hold identifiers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HeldGrants {
    /// By execution key: the position the row is filed at and the grant.
    pub(super) grants: BTreeMap<Uuid, (u64, serde_json::Value)>,
    /// The store's own validity check of its renewal history.
    valid: bool,
    /// The store's own restore check of every keyed protected grant.
    restorable: bool,
}

/// Read every confirmation and require each to be a keyed protected
/// renewal of `old_epoch`, filed at its own confirmation position.
fn read(
    db: &Connection,
    marker: StoreMarker,
    old_epoch: u64,
) -> StorageResult<Result<HeldGrants, Refusal>> {
    let refused = |reason: &str| Ok(Err(Refusal(reason.into())));
    let rows = {
        let mut statement = db
            .prepare("SELECT execution_id, position, grant FROM renewal_confirmations")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(sql_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?
    };
    let mut grants = BTreeMap::new();
    for (key, position, bytes) in rows {
        let (Ok(key), Ok(position), Ok(grant)) = (
            Uuid::from_slice(&key),
            u64::try_from(position),
            serde_json::from_slice::<serde_json::Value>(&bytes),
        ) else {
            return refused("a held grant is not readable");
        };
        let command =
            serde_json::from_value::<canaveral_domain::Command>(grant["command"].clone()).ok();
        let Some(renewed) = command.as_ref().and_then(renewal) else {
            return refused("a held grant is not a keyed protected renewal");
        };
        if renewed.execution.execution_generation != key {
            return refused("a held grant is not keyed by the execution it renews");
        }
        if grant["authority"]["leader"]["epoch"].as_u64() != Some(old_epoch)
            || renewed.execution.epoch != old_epoch
        {
            return refused("a held grant names an epoch other than the old one");
        }
        if grant["confirmation"]["index"].as_u64() != Some(position) {
            return refused("a held grant is filed at another position");
        }
        grants.insert(key, (position, grant));
    }
    let history = crate::replication::renewal::history(db)?;
    let control = crate::replication::control_state(db)?;
    let applied = raft::last_applied(db)?.ok_or(StoreError::Corrupt)?;
    Ok(Ok(HeldGrants {
        grants,
        valid: history.valid(marker, control.epochs(), applied),
        restorable: crate::replication::renewal::restorable(db, &history)?,
    }))
}

/// Require `held` exactly in a store of the next epoch: each confirmation
/// with its key, position and content, nothing more, and the same results
/// from the store's own checks. `place` is fixed text.
pub(super) fn compare(
    db: &Connection,
    marker: StoreMarker,
    old_epoch: u64,
    held: &HeldGrants,
    place: &str,
) -> StorageResult<Result<(), Refusal>> {
    let found = match read(db, marker, old_epoch)? {
        Ok(found) => found,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let refused = |reason: String| Ok(Err(Refusal(reason)));
    if held
        .grants
        .keys()
        .any(|key| !found.grants.contains_key(key))
    {
        return refused(format!(
            "a held grant of the selected source is missing from the {place} store"
        ));
    }
    if found.grants.len() != held.grants.len() {
        return refused(format!(
            "the {place} store holds a confirmation the selected source did not"
        ));
    }
    if found.grants != held.grants {
        return refused(format!("the {place} store changed a held grant"));
    }
    if (found.valid, found.restorable) != (held.valid, held.restorable) {
        return refused(format!(
            "a held grant's validity or restorability changed in the {place} store"
        ));
    }
    Ok(Ok(()))
}

/// The read-back's check, inside its read-only connection.
pub(super) fn carried(
    db: &Connection,
    marker: StoreMarker,
    old_epoch: u64,
    held: &HeldGrants,
) -> StorageResult<Result<(), Refusal>> {
    compare(db, marker, old_epoch, held, "published")
}

/// The same check on a started store, through its own database.
pub(super) async fn check_started(
    store: &SqliteStore,
    marker: StoreMarker,
    old_epoch: u64,
    held: &HeldGrants,
) -> Result<(), Refusal> {
    let held = held.clone();
    store
        .database
        .run(move |handle| compare(&handle.connection, marker, old_epoch, &held, "started"))
        .await
        .or_else(|_| refuse("the started store's held grants could not be read"))?
}

/// Read a survivor's confirmations before intake writes anything to its copy.
async fn frozen_grants(survivor: &Inspected, epoch: u64) -> Result<HeldGrants, Refusal> {
    let local = survivor.copy.marker;
    let db = open_copy(survivor.copy.path.clone(), local).await?;
    let result = db
        .run(move |handle| read(&handle.connection, local, epoch))
        .await;
    db.close()
        .await
        .or_else(|_| refuse("could not close a private copy"))?;
    let held = result.or_else(|_| refuse("a private copy could not be read"))??;
    if held.grants.len() as u64 != survivor.inspection.holds.renewal_confirmations {
        return refuse("a survivor's confirmations changed after inspection");
    }
    Ok(held)
}

/// Publication validates only the selected image. Check the other survivor's
/// records here so a malformed hold cannot disappear from the rehearsal.
pub(super) async fn source(cut: &Cut, report: &mut Report) -> Result<HeldGrants, Refusal> {
    let held = frozen_grants(&cut.survivors[cut.selected], cut.epoch).await?;
    let mut others = 0;
    for (index, survivor) in cut.survivors.iter().enumerate() {
        if index != cut.selected {
            let other = frozen_grants(survivor, cut.epoch).await?;
            if !other.grants.is_empty() && !(other.valid && other.restorable) {
                return refuse("the other survivor's held grants are not valid and restorable");
            }
            others += other.grants.len();
        }
    }
    report.put(
        "held_grant_scope",
        "store-mechanics-test-clock-memory-transport-only",
    );
    report.put("held_grant_source_confirmations", held.grants.len());
    report.put("held_grant_source_valid", held.valid);
    report.put("held_grant_source_restorable", held.restorable);
    // Another survivor's confirmations are not carried: only the selected
    // image is published.
    report.put("held_grant_other_survivor_confirmations", others);
    Ok(held)
}

/// Why publication must be skipped: the selected log has an unapplied
/// tail, another kind of hold is present, or the selected source holds no
/// keyed confirmation. None when it may be attempted.
pub(super) fn skip_reason(cut: &Cut, held: &HeldGrants) -> Option<&'static str> {
    let selected = &cut.survivors[cut.selected];
    if selected.inspection.tail != selected.inspection.applied {
        Some("replay-tail-not-empty")
    } else if cut.survivors.iter().any(|survivor| {
        let holds = survivor.inspection.holds;
        holds.total() != holds.renewal_confirmations
    }) {
        Some("other-holds-present")
    } else if held.grants.is_empty() {
        Some("no-held-grant")
    } else {
        None
    }
}

/// Seed and publish only when every hold on every survivor is a keyed
/// renewal confirmation and the selected source holds at least one, with
/// no unapplied tail. Otherwise stop after intake, as the other stages do.
pub(super) async fn seed_and_publish(
    cut: &Cut,
    taken: &Taken,
    held: &HeldGrants,
    report: &mut Report,
) -> Result<Option<VerifiedPublication>, Refusal> {
    if let Some(reason) = skip_reason(cut, held) {
        report.put("seed", format!("skipped:{reason}"));
        report.put("publish", "skipped");
        report.put("held_grant", format!("skipped:{reason}"));
        return Ok(None);
    }
    seed_publish_and_read_back(cut, taken, Some(held), report)
        .await
        .map(Some)
}

// ---------------------------------------------------------------------------
// Regular tests on real keyed grants in private fixture stores.

/// A real store whose leader admitted one protected execution and
/// confirmed its renewal (see the `grant` tests), as a driver fixture.
pub(super) async fn renewed(node: u128) -> Survivor {
    let (survivor, _) = GrantSurvivor::renewed_as(node, false).await;
    Survivor {
        _directory: survivor._directory,
        path: survivor.path,
        local: survivor.local,
    }
}

/// Two survivors of four, each holding one real keyed confirmation and no
/// other hold, frozen on one planted roster.
async fn held_pair() -> (Survivor, Survivor) {
    let candidate = renewed(CANDIDATE).await;
    let source = renewed(SOURCE).await;
    let activation = candidate.membership().log_id().unwrap();
    plant_roster(&[&candidate, &source], 4, activation);
    (candidate, source)
}

#[tokio::test]
async fn the_held_grant_stage_carries_keyed_confirmations_through_a_lost_reply_and_both_starts() {
    let (candidate, source) = held_pair().await;
    let originals = [frozen_bytes(&candidate), frozen_bytes(&source)];
    // The higher-ID survivor appears first.
    let root = Root::new(&[&source, &candidate]);
    let (derived, digest) = root.derive_and_sign(2).await;
    for index in 0..2 {
        for (field, value) in [
            ("tail_applied", "true"),
            ("renewal_confirmations", "1"),
            ("maintenance_offers", "0"),
            ("maintenance_activations", "0"),
            ("loss_pins", "0"),
            ("promise_reservations", "0"),
            ("renewal_roster_pinned", "true"),
        ] {
            let key = format!("survivor_{index}_{field}");
            assert_eq!(derived.get(&key), Some(value), "{key}");
        }
    }

    // The unchanged ordinary stages skip publication for the same holds.
    for stage in [Stage::Publish, Stage::Compete, Stage::Crash] {
        let skipped = root.run(stage, &digest).await.unwrap();
        assert_eq!(
            skipped.get("seed"),
            Some("skipped:holds-present"),
            "{stage:?}"
        );
        assert_eq!(skipped.get("publish"), Some("skipped"), "{stage:?}");
        assert_eq!(skipped.get("readback"), None, "{stage:?}");
        assert_eq!(skipped.get("first_start"), None, "{stage:?}");
        assert_eq!(skipped.get("held_grant"), None, "{stage:?}");
        assert_eq!(skipped.get("held_grant_scope"), None, "{stage:?}");
        if stage != Stage::Publish {
            assert_eq!(
                skipped.get("restart"),
                Some("skipped:publication-skipped"),
                "{stage:?}"
            );
        }
    }

    let held = root.run(Stage::HeldGrant, &digest).await.unwrap();
    for (field, value) in [
        ("stage", "held-grant"),
        (
            "held_grant_scope",
            "store-mechanics-test-clock-memory-transport-only",
        ),
        ("held_grant_source_confirmations", "1"),
        ("held_grant_source_valid", "true"),
        ("held_grant_source_restorable", "true"),
        ("held_grant_other_survivor_confirmations", "1"),
        ("competing_self_pledges", "2"),
        ("competing_higher_claim", "refused"),
        ("crash_child_deaths", "1"),
        ("crash_conversion_durable", "1"),
        ("crash_blocked_publications", "2"),
        ("crash_replay_identical", "1"),
        ("competing_loser_publish", "refused"),
        ("receipts_collected", "2"),
        ("old_epoch_refusals", "2"),
        ("intake_candidate", "1"),
        ("seed", "journaled"),
        ("publish", "published"),
        ("publish_confirmed_identical", "1"),
        ("sole_voter", "1"),
        ("readback", "verified"),
        ("readback_new_epoch_dispatch", "0"),
        ("readback_new_epoch_claims", "0"),
        ("readback_other_active_holds", "0"),
        ("readback_carried_confirmations", "1"),
        ("readback_carried_confirmations_unchanged", "true"),
        ("readback_new_epoch_confirmations", "0"),
        ("first_start", "verified"),
        ("restart", "verified"),
        ("held_grant_starts_carried_unchanged", "2"),
        ("held_grant_starts_new_epoch_confirmations", "0"),
        ("fenced_open_refusals", "2"),
        ("fenced_vote_refusals", "2"),
        ("fenced_append_refusals", "2"),
        ("held_grant", "verified"),
        ("inputs_unchanged", "true"),
    ] {
        assert_eq!(held.get(field), Some(value), "{field}");
    }
    // A carried confirmation is never reported as an ordinary hold.
    assert_eq!(held.get("readback_active_holds"), None);
    assert_eq!(held.get("crash_winner_restart"), None);
    root.assert_clean();
    assert_eq!([frozen_bytes(&candidate), frozen_bytes(&source)], originals);

    // Nothing printed identifies a node or execution, or carries a grant.
    let printed = format!("{:?}", held.0);
    let grants = keyed_grants(&source.db());
    for secret in [
        candidate.local.node_id.to_string(),
        source.local.node_id.to_string(),
        candidate.local.installation_id.to_string(),
    ]
    .into_iter()
    .chain(grants.keys().map(Uuid::to_string))
    {
        assert!(!printed.contains(&secret));
    }
    assert!(!printed.contains("authority") && !printed.contains("mesh-key"));
}

/// The driver's derive, intake, held publication and read-back on private
/// copies, keeping the published store, the expectation and the source's
/// original confirmations for inspection.
async fn held_publication(
    survivors: &[&Survivor],
) -> (tempfile::TempDir, Cut, usize, VerifiedPublication, Report) {
    let work = tempfile::tempdir().unwrap();
    let copies: Vec<_> = survivors
        .iter()
        .enumerate()
        .map(|(index, survivor)| {
            let directory = work.path().join(format!("survivor-{index}"));
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
            let path = directory.join(STORE);
            fs::write(&path, frozen_bytes(survivor)).unwrap();
            CopiedStore {
                index,
                path,
                marker: survivor.local,
            }
        })
        .collect();
    let mut report = Report::default();
    let cut = Cut::check(&copies, &mut report).await.unwrap();
    let held = source(&cut, &mut report).await.unwrap();
    let approvals = (0..copies.len())
        .map(|index| {
            let manifest = work.path().join(format!("manifest-{index}.json"));
            fs::write(&manifest, serde_json::to_vec(&cut.manifest(index)).unwrap()).unwrap();
            serde_json::from_slice(&sign_manifest(&manifest)).unwrap()
        })
        .collect();
    let taken = take_in(&cut, approvals, NOW, Flow::Sequential, &mut report)
        .await
        .unwrap();
    let published = seed_and_publish(&cut, &taken, &held, &mut report)
        .await
        .unwrap()
        .unwrap();
    (work, cut, taken.candidate, published, report)
}

#[tokio::test]
async fn the_held_read_back_requires_each_keyed_confirmation_exactly_as_the_source_held_it() {
    let (candidate, source) = held_pair().await;
    let (work, cut, winner, published, report) = held_publication(&[&candidate, &source]).await;
    assert_eq!(report.get("readback"), Some("verified"));
    // Compare the published keys and parsed grant values directly with
    // the selected original, independently of the driver's readback.
    let selected = [&candidate, &source][cut.selected];
    let original = keyed_grants(&selected.db());
    assert_eq!(original.len(), 1);
    let target = &published.target;
    assert_eq!(keyed_grants(&Connection::open(target).unwrap()), original);

    let held = published.held.as_ref().unwrap();
    let expected = Expected::of(&cut, winner, &published.receipt)
        .unwrap()
        .holding(Some(held));
    // Without the held expectation, the ordinary read-back still refuses.
    let ordinary = Expected::of(&cut, winner, &published.receipt).unwrap();
    let key = *original.keys().next().unwrap();
    type Tamper = fn(&Connection, Uuid);
    let cases: [(Tamper, &str); 6] = [
        (
            |db, _| {
                db.execute("DELETE FROM renewal_confirmations", []).unwrap();
            },
            "a held grant of the selected source is missing from the published store",
        ),
        (
            |db, key| {
                let mut grant = keyed_grants(db).remove(&key).unwrap();
                grant["authority"]["leader"]["epoch"] = 2.into();
                save_grant(db, key, &grant);
            },
            "a held grant names an epoch other than the old one",
        ),
        (
            |db, key| {
                let mut grant = keyed_grants(db).remove(&key).unwrap();
                *execution_epoch(&mut grant) = 2.into();
                save_grant(db, key, &grant);
            },
            "a held grant names an epoch other than the old one",
        ),
        (
            |db, key| {
                let mut grant = keyed_grants(db).remove(&key).unwrap();
                *committing_term(&mut grant) = 9.into();
                save_grant(db, key, &grant);
            },
            "the published store changed a held grant",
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
                db.execute(
                    "UPDATE renewal_confirmations SET execution_id = ?1 WHERE execution_id = ?2",
                    params![
                        Uuid::from_u128(0xBAD).as_bytes().as_slice(),
                        key.as_bytes().as_slice()
                    ],
                )
                .unwrap();
            },
            "a held grant is not keyed by the execution it renews",
        ),
    ];
    let copy = |name: &str| {
        let path = work.path().join(name);
        fs::copy(target, &path).unwrap();
        path
    };
    let untouched = copy("untouched.db");
    assert!(read_back(&untouched, &expected).is_ok());
    assert_eq!(
        read_back(&untouched, &ordinary).err(),
        Some(Refusal("the published store holds an active hold".into()))
    );
    for (index, (tamper, reason)) in cases.into_iter().enumerate() {
        let path = copy(&format!("case-{index}.db"));
        tamper(&Connection::open(&path).unwrap(), key);
        assert_eq!(
            read_back(&path, &expected).err(),
            Some(Refusal(reason.into())),
            "{reason}"
        );
    }
    // A second, well-formed confirmation the source never held, and one
    // that is not a keyed protected renewal at all.
    let extra = Uuid::from_u128(0xE7);
    for (unkeyed, reason) in [
        (
            false,
            "the published store holds a confirmation the selected source did not",
        ),
        (true, "a held grant is not a keyed protected renewal"),
    ] {
        let path = copy(&format!("extra-{unkeyed}.db"));
        let db = Connection::open(&path).unwrap();
        let mut grant = keyed_grants(&db).remove(&key).unwrap();
        *execution_generation(&mut grant) = extra.to_string().into();
        let position = grant["confirmation"]["index"].as_u64().unwrap() + 1000;
        grant["confirmation"]["index"] = position.into();
        if unkeyed {
            grant["command"] = serde_json::Value::Null;
        }
        db.execute(
            "INSERT INTO renewal_confirmations (execution_id, position, grant) VALUES (?1, ?2, ?3)",
            params![
                extra.as_bytes().as_slice(),
                sql_index(position).unwrap(),
                serde_json::to_vec(&grant).unwrap()
            ],
        )
        .unwrap();
        drop(db);
        assert_eq!(
            read_back(&path, &expected).err(),
            Some(Refusal(reason.into())),
            "{reason}"
        );
    }
}

/// The execution generation a grant's protected renewal names.
fn execution_generation(value: &mut serde_json::Value) -> &mut serde_json::Value {
    fn find(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
        match value {
            serde_json::Value::Object(map) => {
                if map.contains_key("executionGeneration") {
                    return map.get_mut("executionGeneration");
                }
                map.values_mut().find_map(find)
            }
            serde_json::Value::Array(items) => items.iter_mut().find_map(find),
            _ => None,
        }
    }
    find(value).expect("a protected renewal names its execution generation")
}

#[tokio::test]
async fn the_held_grant_stage_refuses_forged_source_grants_and_leaves_no_publication() {
    let (candidate, source) = held_pair().await;
    let (original, _) = Root::new(&[&candidate, &source]).derive_and_sign(2).await;
    let selected: usize = original.get("selected_source").unwrap().parse().unwrap();
    type Forge = fn(&Connection, Uuid);
    let cases: [(Forge, &str); 3] = [
        // Store mechanics decide: the store's own publication refuses a
        // grant no member of the new epoch could restore.
        (
            |db, key| {
                let mut grant = keyed_grants(db).remove(&key).unwrap();
                *committing_term(&mut grant) = 9.into();
                save_grant(db, key, &grant);
            },
            "publication was refused (inherited-state-invalid)",
        ),
        (
            |db, key| {
                let mut grant = keyed_grants(db).remove(&key).unwrap();
                *execution_epoch(&mut grant) = 2.into();
                save_grant(db, key, &grant);
            },
            "a held grant names an epoch other than the old one",
        ),
        (
            |db, key| {
                db.execute(
                    "UPDATE renewal_confirmations SET execution_id = ?1 WHERE execution_id = ?2",
                    params![
                        Uuid::from_u128(0xBAD).as_bytes().as_slice(),
                        key.as_bytes().as_slice()
                    ],
                )
                .unwrap();
            },
            "a held grant is not keyed by the execution it renews",
        ),
    ];
    for (forge, reason) in cases {
        let forged = [copy_survivor(&candidate), copy_survivor(&source)];
        {
            let db = forged[selected].db();
            let key = *keyed_grants(&db).keys().next().unwrap();
            forge(&db, key);
        }
        let root = Root::new(&[&forged[0], &forged[1]]);
        let (derived, digest) = root.derive_and_sign(2).await;
        assert_eq!(
            derived.get("selected_source"),
            original.get("selected_source")
        );
        assert_eq!(
            root.run(Stage::HeldGrant, &digest).await.err(),
            Some(Refusal(reason.into())),
            "{reason}"
        );
        root.assert_clean();
    }
}

#[tokio::test]
async fn the_held_grant_stage_validates_the_other_survivor_before_intake() {
    let (candidate, source) = held_pair().await;
    let (original, _) = Root::new(&[&candidate, &source]).derive_and_sign(2).await;
    let selected: usize = original.get("selected_source").unwrap().parse().unwrap();
    for (fault, reason) in [
        ("position", "a held grant is filed at another position"),
        ("command", "a held grant is not a keyed protected renewal"),
        (
            "term",
            "the other survivor's held grants are not valid and restorable",
        ),
    ] {
        let pair = [copy_survivor(&candidate), copy_survivor(&source)];
        {
            let db = pair[1 - selected].db();
            if fault == "position" {
                assert_eq!(
                    db.execute(
                        "UPDATE renewal_confirmations SET position = position + 1",
                        []
                    )
                    .unwrap(),
                    1
                );
            } else {
                let (key, mut grant) = keyed_grants(&db).into_iter().next().unwrap();
                if fault == "command" {
                    grant["command"] = serde_json::Value::Null;
                } else {
                    *committing_term(&mut grant) = 9.into();
                }
                save_grant(&db, key, &grant);
            }
        }
        let root = Root::new(&[&pair[0], &pair[1]]);
        let (derived, digest) = root.derive_and_sign(2).await;
        assert_eq!(
            derived.get("selected_source"),
            original.get("selected_source")
        );
        assert_eq!(
            root.run(Stage::HeldGrant, &digest).await.err(),
            Some(Refusal(reason.into())),
            "{fault}"
        );
    }
}

#[tokio::test]
async fn the_held_grant_stage_skips_or_refuses_what_it_cannot_rehearse() {
    // One survivor of two: the stage needs competition.
    let lone = renewed(CANDIDATE).await;
    plant_roster(&[&lone], 2, lone.membership().log_id().unwrap());
    let root = Root::new(&[&lone]);
    let (_, digest) = root.derive_and_sign(1).await;
    assert_eq!(
        root.run(Stage::HeldGrant, &digest).await.err(),
        Some(Refusal("held-grant requires two survivors of four".into()))
    );

    // No keyed confirmation at all.
    let candidate = Survivor::new(CANDIDATE).await;
    let source = Survivor::new(SOURCE).await;
    plant_roster(
        &[&candidate, &source],
        4,
        candidate.membership().log_id().unwrap(),
    );
    let root = Root::new(&[&source, &candidate]);
    let (_, digest) = root.derive_and_sign(2).await;
    let skipped = root.run(Stage::HeldGrant, &digest).await.unwrap();
    assert_eq!(skipped.get("held_grant_source_confirmations"), Some("0"));
    assert_eq!(skipped.get("seed"), Some("skipped:no-held-grant"));
    assert_eq!(skipped.get("held_grant"), Some("skipped:no-held-grant"));
    assert_eq!(skipped.get("restart"), Some("skipped:publication-skipped"));
    assert_eq!(skipped.get("readback"), None);

    // Another kind of hold beside the keyed confirmations.
    let (candidate, source) = held_pair().await;
    candidate
        .db()
        .execute(
            "INSERT INTO loss_pins (position, digest, evidence) VALUES (1, x'00', x'00')",
            [],
        )
        .unwrap();
    let root = Root::new(&[&source, &candidate]);
    let (_, digest) = root.derive_and_sign(2).await;
    let skipped = root.run(Stage::HeldGrant, &digest).await.unwrap();
    assert_eq!(skipped.get("seed"), Some("skipped:other-holds-present"));
    assert_eq!(
        skipped.get("held_grant"),
        Some("skipped:other-holds-present")
    );
    assert_eq!(skipped.get("first_start"), None);

    // An unapplied entry in the selected log.
    let (candidate, source) = held_pair().await;
    source.extend(source.applied().committed_leader_id().term + 1);
    let root = Root::new(&[&source, &candidate]);
    let (_, digest) = root.derive_and_sign(2).await;
    let skipped = root.run(Stage::HeldGrant, &digest).await.unwrap();
    assert_eq!(skipped.get("seed"), Some("skipped:replay-tail-not-empty"));
    assert_eq!(
        skipped.get("held_grant"),
        Some("skipped:replay-tail-not-empty")
    );
    assert_eq!(skipped.get("readback"), None);
}
