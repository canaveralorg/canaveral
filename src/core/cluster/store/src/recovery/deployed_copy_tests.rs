//! A guarded offline driver for a disposable Linux rehearsal of recovery by
//! approval (D119, D120, D123, D124) on detached copies of stopped phase 1
//! stores. It is test code only: nothing here changes a production path,
//! format or gate, and [`RECOVERY_ENTRY`] stays disabled. The driver reaches
//! intake, seed and publish through the test-only [`RecoveryEntry::Enabled`]
//! gate on private copies it made itself.
//!
//! The ignored entry `offline_rehearsal_on_detached_copies` reads only the
//! fixed input directory [`INPUT`], a direct child of the OS temporary
//! directory, and runs one stage per invocation:
//!
//! - `derive` checks every survivor copy and writes one minimal manifest per
//!   surviving candidate, in the CLI's `recovery_approval.rs` format, into
//!   the fresh directory [`OUTPUT`].
//! - `intake` takes in the CLI-signed approvals the operator placed in the
//!   input directory; with two survivors it also converts the higher
//!   survivor to the lower candidate (D120) and collects both receipts.
//! - `publish` does what `intake` does and then, only when the selected log
//!   has no unapplied tail and no survivor carries an active hold, seeds and
//!   publishes under a test clock and a stand-in domain effect. It then
//!   reads the published store back read-only, without starting it, and
//!   checks the recovered identities, authority and retained history (see
//!   [`read_back`]).
//! - `restart` repeats `publish`, then starts and shuts down the verified
//!   publication twice with a fresh, single-node memory transport each time.
//!   If publication was skipped, no store is started.
//! - `compete` starts two independent intake tasks on two of four survivor
//!   copies. Both self-pledge before the driver delivers either claim. Only
//!   the lower-ID candidate can collect both receipts and proceed through
//!   the same publication, readback and starts as `restart`.
//! - `crash` runs `compete`, but the higher survivor converts in a child
//!   test process. The driver kills that child after it replies and before
//!   the candidate records the receipt, checks that nothing can publish,
//!   and replays the conversion for an identical receipt (see
//!   [`crash_before_receipt`]).
//! - `rejoin` runs as `restart`, then takes the losing survivor back on the
//!   published work image up to the learner admission it cannot reach (see
//!   the `rejoin_stage` module).
//! - `return-lost` runs as `restart` on one survivor of two, then takes the
//!   lost listed voter back as its next incarnation on the published work
//!   image, naming it from the approved cut and the survivor's frozen row
//!   (see the `return_lost` module). With two of four it refuses.
//! - `held-return` runs `return-lost` on one survivor of two whose only holds
//!   are keyed protected renewal confirmations, and requires each held
//!   execution and confirmation unchanged, and no further execution, across
//!   publication, read-back, both starts and the return (see the
//!   `held_return` module). It skips as `held-grant` does.
//! - `held-grant` runs `crash` on two of four survivors whose only holds are
//!   keyed protected renewal confirmations, and carries the selected
//!   source's confirmations through publication, read-back and both starts
//!   unchanged (see the `held_grant` module). Every other stage still skips
//!   publication for any hold.
//!
//! Each invocation copies the inputs again into a fresh private work
//! directory, works only on those copies and removes them before it
//! reports. It prints counters and outcomes only: no identifier, key,
//! signature, receipt, record body or hash.
//!
//! The regular tests below run the same driver on private fixture stores in
//! a private temporary root, and check the main refusals for unsafe input.

use super::conversion_crash::{convert_in_child_and_kill, ChildStore, Request};
use super::*;
use crate::replication::renewal::origin_bound_cutoff;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use canaveral_domain::{
    persistence::recovery_key, RecoveryApproval, RecoveryLogPosition, SignedRecoveryApproval,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read as _, Write as _},
    os::unix::fs::{
        DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
    },
};

/// The input directory, a direct child of the OS temporary directory.
const INPUT: &str = "canaveral-offline-rehearsal";
/// Where `derive` writes the manifests. It must not exist beforehand.
const OUTPUT: &str = "canaveral-offline-rehearsal-manifests";
/// The prefix of each invocation's private work directory.
pub(super) const WORK: &str = "canaveral-offline-rehearsal-work-";
/// The marker file and its exact contents.
const MARKER: &str = "REHEARSAL";
const MARKER_TEXT: &str = "canaveral disposable offline rehearsal copies v1\n";
/// The list of SHA-256 digests of every other input file.
const SUMS: &str = "SHA256SUMS";
/// The opt-in, the stage and the digest of [`SUMS`], all required.
const OPT_IN: &str = "CANAVERAL_OFFLINE_REHEARSAL";
const OPT_IN_VALUE: &str = "disposable-copies-only";
const STAGE: &str = "CANAVERAL_OFFLINE_REHEARSAL_STAGE";
const SUMS_DIGEST: &str = "CANAVERAL_OFFLINE_REHEARSAL_SUMS_SHA256";
/// The daemon's store file name inside a work copy.
pub(super) const STORE: &str = "state.sqlite3";
const STORE_LIMIT: u64 = 1 << 30;
const SMALL_LIMIT: u64 = 64 * 1024;
const SURVIVORS: usize = 2;

/// Why the driver stopped. Each reason is a fixed text with no input data.
#[derive(Debug, PartialEq, Eq)]
struct Refusal(String);

fn refuse<T>(reason: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(reason.into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Derive,
    Intake,
    Publish,
    Restart,
    Compete,
    Crash,
    Rejoin,
    ReturnLost,
    HeldGrant,
    HeldReturn,
}

impl Stage {
    fn name(self) -> String {
        match self {
            Self::HeldGrant => "held-grant".to_owned(),
            Self::ReturnLost => "return-lost".to_owned(),
            Self::HeldReturn => "held-return".to_owned(),
            other => format!("{other:?}").to_lowercase(),
        }
    }
}

/// The sanitised result of one invocation, in order.
#[derive(Debug, Default)]
struct Report(Vec<(String, String)>);

impl Report {
    fn put(&mut self, key: impl Into<String>, value: impl ToString) {
        self.0.push((key.into(), value.to_string()));
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn print(&self) {
        for (key, value) in &self.0 {
            println!("REHEARSAL {key}={value}");
        }
    }
}

/// The disposable rehearsal entry. The input directory is
/// `canaveral-offline-rehearsal`, mode 0700, directly inside a fresh private
/// `TMPDIR`. It holds, all mode 0600:
///
/// - `REHEARSAL`: the line `canaveral disposable offline rehearsal copies v1`;
/// - `survivor-N.identity.json` and `survivor-N.state.sqlite3`: a cleanly
///   stopped survivor's `identity.json` and `store/state.sqlite3`, N from 0;
/// - `approval-N.json` for every stage but `derive`: the output of
///   `canaveral recovery-key approve` for the manifest with that number;
/// - `SHA256SUMS`, in `sha256sum` format, for every other file.
///
/// ```sh
/// CANAVERAL_OFFLINE_REHEARSAL=disposable-copies-only \
/// CANAVERAL_OFFLINE_REHEARSAL_STAGE=derive \
/// CANAVERAL_OFFLINE_REHEARSAL_SUMS_SHA256="$(sha256sum "$TMPDIR/canaveral-offline-rehearsal/SHA256SUMS" | cut -d' ' -f1)" \
/// cargo test --locked --offline -p canaveral-store --lib -- --exact --ignored --nocapture \
///   recovery::tests::publish::deployed_copy::offline_rehearsal_on_detached_copies
/// ```
#[tokio::test]
#[ignore = "disposable offline rehearsal on detached copies; needs an explicit opt-in"]
async fn offline_rehearsal_on_detached_copies() {
    if std::env::var(OPT_IN).as_deref() != Ok(OPT_IN_VALUE) {
        assert!(
            std::env::var_os(STAGE).is_none() && std::env::var_os(SUMS_DIGEST).is_none(),
            "REHEARSAL refused: {OPT_IN} must be {OPT_IN_VALUE} when a stage is set"
        );
        println!("REHEARSAL skipped: no disposable opt-in");
        return;
    }
    let stage = match std::env::var(STAGE).as_deref() {
        Ok("derive") => Stage::Derive,
        Ok("intake") => Stage::Intake,
        Ok("publish") => Stage::Publish,
        Ok("restart") => Stage::Restart,
        Ok("compete") => Stage::Compete,
        Ok("crash") => Stage::Crash,
        Ok("rejoin") => Stage::Rejoin,
        Ok("return-lost") => Stage::ReturnLost,
        Ok("held-grant") => Stage::HeldGrant,
        Ok("held-return") => Stage::HeldReturn,
        _ => panic!(
            "REHEARSAL refused: {STAGE} must be derive, intake, publish, restart, compete, crash, \
             rejoin, return-lost, held-grant or held-return"
        ),
    };
    let digest = std::env::var(SUMS_DIGEST)
        .unwrap_or_else(|_| panic!("REHEARSAL refused: {SUMS_DIGEST} is required"));
    // Intake checks the approval window against this machine's wall clock,
    // as a survivor would.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    match run(&std::env::temp_dir(), stage, &digest, now).await {
        Ok(report) => report.print(),
        Err(Refusal(reason)) => panic!("REHEARSAL refused: {reason}"),
    }
}

/// Only a synthetic store has the test suite's signed-in operator. A real
/// copy must never supply an operator session to the rehearsal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReturnCommands {
    Nodes,
    WithFixtureOperator,
}

/// One invocation under `root`, which stands for the OS temporary directory.
async fn run(root: &Path, stage: Stage, digest: &str, now: u64) -> Result<Report, Refusal> {
    run_with_commands(root, stage, digest, now, ReturnCommands::Nodes).await
}

async fn run_with_commands(
    root: &Path,
    stage: Stage,
    digest: &str,
    now: u64,
    commands: ReturnCommands,
) -> Result<Report, Refusal> {
    let (root, work) = work_copy(root)?;
    let result = run_in(&root, work.path(), stage, digest, now, commands).await;
    // The copies may hold credentials: they never outlive the invocation.
    work.close()
        .or_else(|_| refuse("could not remove the private work directory"))?;
    result
}

fn work_copy(root: &Path) -> Result<(PathBuf, tempfile::TempDir), Refusal> {
    let root =
        fs::canonicalize(root).or_else(|_| refuse("the temporary directory is unreadable"))?;
    for name in ["identity.json", STORE, "store"] {
        if root.join(name).symlink_metadata().is_ok() {
            return refuse("the temporary directory looks like a daemon state directory");
        }
    }
    let work = tempfile::Builder::new()
        .prefix(WORK)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&root)
        .or_else(|_| refuse("could not create the private work directory"))?;
    Ok((root, work))
}

async fn run_in(
    root: &Path,
    work: &Path,
    stage: Stage,
    digest: &str,
    now: u64,
    commands: ReturnCommands,
) -> Result<Report, Refusal> {
    let own = private_directory(work, None)?;
    let inputs = Inputs::open(root, own, digest)?;
    let mut report = Report::default();
    report.put("stage", stage.name());
    let survivors = inputs.copy_survivors(work).await?;
    report.put("survivors", survivors.len());
    let cut = Cut::check(&survivors, &mut report).await?;
    match stage {
        Stage::Derive => {
            write_manifests(&root.join(OUTPUT), &cut)?;
            report.put("manifests_written", cut.survivors.len());
        }
        Stage::Intake
        | Stage::Publish
        | Stage::Restart
        | Stage::Compete
        | Stage::Crash
        | Stage::Rejoin
        | Stage::ReturnLost
        | Stage::HeldGrant
        | Stage::HeldReturn => {
            let flow = match stage {
                Stage::Compete => Flow::Compete,
                Stage::Crash | Stage::HeldGrant => Flow::Crash,
                _ => Flow::Sequential,
            };
            if flow != Flow::Sequential && cut.survivors.len() != 2 {
                let name = stage.name();
                return refuse(format!("{name} requires two survivors of four"));
            }
            if stage == Stage::ReturnLost && cut.survivors.len() != 1 {
                return refuse("return-lost requires one survivor of two");
            }
            if stage == Stage::HeldReturn && cut.survivors.len() != 1 {
                return refuse("held-return requires one survivor of two");
            }
            // Validate both frozen copies before intake and keep the selected grants.
            let held = if matches!(stage, Stage::HeldGrant | Stage::HeldReturn) {
                Some(held_grant::source(&cut, &mut report).await?)
            } else {
                None
            };
            // Bind them to the durable executions they renew, also before intake.
            let bound = match (&held, stage) {
                (Some(held), Stage::HeldReturn) => {
                    Some(held_return::bind(&cut, held, &mut report).await?)
                }
                _ => None,
            };
            let approvals = inputs.approvals(&cut)?;
            let receipts = take_in(&cut, approvals, now, flow, &mut report).await?;
            if stage != Stage::Intake {
                let published = match (&held, &bound) {
                    (Some(held), Some(bound)) => {
                        held_return::seed_and_publish(&cut, &receipts, held, bound, &mut report)
                            .await?
                    }
                    (Some(held), None) => {
                        held_grant::seed_and_publish(&cut, &receipts, held, &mut report).await?
                    }
                    _ => seed_and_publish(&cut, &receipts, &mut report).await?,
                };
                match (stage, published) {
                    (
                        Stage::Restart
                        | Stage::Compete
                        | Stage::Crash
                        | Stage::Rejoin
                        | Stage::ReturnLost
                        | Stage::HeldGrant
                        | Stage::HeldReturn,
                        Some(published),
                    ) => {
                        let expected = Expected::of(&cut, receipts.candidate, &published.receipt)?
                            .holding(published.held.as_ref());
                        let fenced = FencedSurvivor::of(&cut, receipts.candidate)?;
                        restart_published(&published, &expected, fenced.as_ref(), &mut report)
                            .await?;
                        if stage == Stage::Crash {
                            report.put("crash_winner_restart", "verified");
                        }
                        if stage == Stage::HeldGrant {
                            report.put("held_grant", "verified");
                        }
                        if stage == Stage::ReturnLost {
                            rejoin_stage::return_lost::rehearse(
                                &published,
                                &cut,
                                &expected,
                                None,
                                commands,
                                &mut report,
                            )
                            .await?;
                        }
                        if let (Stage::HeldReturn, Some(Ok(executions))) = (stage, &bound) {
                            held_return::rehearse(
                                &published,
                                &cut,
                                &expected,
                                executions,
                                commands,
                                &mut report,
                            )
                            .await?;
                        }
                        if stage == Stage::Rejoin {
                            match &fenced {
                                Some(survivor) => {
                                    rejoin_stage::rehearse(
                                        &published,
                                        &cut,
                                        &expected,
                                        survivor,
                                        &mut report,
                                    )
                                    .await?;
                                }
                                None => report.put("rejoin", "skipped:no-other-survivor"),
                            }
                        }
                    }
                    (
                        Stage::Restart
                        | Stage::Compete
                        | Stage::Crash
                        | Stage::Rejoin
                        | Stage::ReturnLost
                        | Stage::HeldGrant
                        | Stage::HeldReturn,
                        None,
                    ) => {
                        report.put("restart", "skipped:publication-skipped");
                        if stage == Stage::Rejoin {
                            report.put("rejoin", "skipped:publication-skipped");
                        }
                        if matches!(stage, Stage::ReturnLost | Stage::HeldReturn) {
                            report.put("return_lost", "skipped:publication-skipped");
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    inputs.unchanged()?;
    report.put("inputs_unchanged", true);
    Ok(report)
}

/// Check that `path` is a real directory owned by `owner` (or by whoever
/// owns it, when `owner` is none) with mode 0700, and return its owner.
fn private_directory(path: &Path, owner: Option<u32>) -> Result<u32, Refusal> {
    let metadata = path
        .symlink_metadata()
        .or_else(|_| refuse("a private directory is missing"))?;
    if !metadata.file_type().is_dir() {
        return refuse("a private directory is a link or not a directory");
    }
    if owner.is_some_and(|owner| owner != metadata.uid()) {
        return refuse("a private directory has another owner");
    }
    if metadata.mode() & 0o777 != 0o700 {
        return refuse("a private directory is not mode 0700");
    }
    Ok(metadata.uid())
}

/// The file identity checked before a read and again at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
}

impl Identity {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            size: metadata.size(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }
}

/// The verified, immutable input directory.
struct Inputs {
    directory: PathBuf,
    owner: u32,
    digests: BTreeMap<String, [u8; 32]>,
    seen: BTreeMap<String, Identity>,
    survivors: usize,
}

fn survivor_files(index: usize) -> [String; 2] {
    [
        format!("survivor-{index}.identity.json"),
        format!("survivor-{index}.{STORE}"),
    ]
}

fn approval_file(index: usize) -> String {
    format!("approval-{index}.json")
}

fn allowed(name: &str) -> bool {
    name == MARKER
        || name == SUMS
        || (0..SURVIVORS).any(|index| {
            survivor_files(index).iter().any(|file| file == name) || approval_file(index) == name
        })
}

impl Inputs {
    fn open(root: &Path, owner: u32, digest: &str) -> Result<Self, Refusal> {
        let expected = parse_digest(digest).ok_or_else(|| {
            Refusal("the digest of SHA256SUMS must be 64 lowercase hex characters".into())
        })?;
        let directory = root.join(INPUT);
        if directory.symlink_metadata().is_err() {
            return refuse("the input directory is missing from the temporary directory");
        }
        private_directory(&directory, Some(owner))?;
        if fs::canonicalize(&directory).ok().as_deref() != Some(directory.as_path()) {
            return refuse("the input directory is not a direct child of the temporary directory");
        }
        let mut seen = BTreeMap::new();
        for entry in
            fs::read_dir(&directory).or_else(|_| refuse("the input directory is unreadable"))?
        {
            let entry = entry.or_else(|_| refuse("the input directory is unreadable"))?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return refuse("an input file name is not text");
            };
            if ["-wal", "-shm", "-journal", "-lock"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
            {
                return refuse(
                    "an SQLite sidecar is present: stop the store cleanly and copy only its database",
                );
            }
            if !allowed(&name) {
                return refuse("the input directory holds a file outside the allowlist");
            }
            let metadata = entry
                .path()
                .symlink_metadata()
                .or_else(|_| refuse("an input file is unreadable"))?;
            if !metadata.file_type().is_file() {
                return refuse("an input is a link or not a regular file");
            }
            if metadata.nlink() != 1 {
                return refuse("an input file has another hard link");
            }
            if metadata.uid() != owner {
                return refuse("an input file has another owner");
            }
            if metadata.mode() & 0o077 != 0 {
                return refuse("an input file is readable by others: use mode 0600");
            }
            seen.insert(name, Identity::of(&metadata));
        }
        let mut inputs = Self {
            directory,
            owner,
            digests: BTreeMap::new(),
            seen,
            survivors: 0,
        };
        if inputs.read_small(MARKER, None)? != MARKER_TEXT.as_bytes() {
            return refuse("the marker file does not hold the disposable rehearsal text");
        }
        let sums = inputs.read_small(SUMS, Some(expected))?;
        let sums = std::str::from_utf8(&sums).or_else(|_| refuse("SHA256SUMS is not text"))?;
        for line in sums.lines() {
            let Some((hex, name)) = line.split_once("  ") else {
                return refuse("SHA256SUMS has a malformed line");
            };
            let Some(digest) = parse_digest(hex) else {
                return refuse("SHA256SUMS has a malformed digest");
            };
            if !allowed(name) || name == SUMS {
                return refuse("SHA256SUMS names a file outside the allowlist");
            }
            if inputs.digests.insert(name.to_owned(), digest).is_some() {
                return refuse("SHA256SUMS names a file twice");
            }
        }
        let listed: BTreeSet<_> = inputs.digests.keys().cloned().collect();
        let present: BTreeSet<_> = inputs
            .seen
            .keys()
            .filter(|name| *name != SUMS)
            .cloned()
            .collect();
        if listed != present {
            return refuse("SHA256SUMS does not list exactly the files present");
        }
        inputs.survivors = (0..SURVIVORS)
            .take_while(|index| {
                survivor_files(*index)
                    .iter()
                    .all(|file| present.contains(file))
            })
            .count();
        let paired = (0..SURVIVORS).all(|index| {
            let files = survivor_files(index);
            present.contains(&files[0]) == present.contains(&files[1])
                && (index < inputs.survivors || !present.contains(&files[0]))
        });
        if inputs.survivors == 0 || !paired {
            return refuse("survivor files must come in pairs, numbered from 0");
        }
        Ok(inputs)
    }

    /// Open an input read-only and check it is still the file listed.
    fn open_input(&self, name: &str) -> Result<(fs::File, Identity), Refusal> {
        let Some(seen) = self.seen.get(name).copied() else {
            return refuse("a required input file is missing");
        };
        let file = fs::OpenOptions::new()
            .read(true)
            .open(self.directory.join(name))
            .or_else(|_| refuse("an input file is unreadable"))?;
        let opened = file
            .metadata()
            .or_else(|_| refuse("an input file is unreadable"))?;
        if !opened.file_type().is_file()
            || Identity::of(&opened) != seen
            || opened.uid() != self.owner
        {
            return refuse("an input file changed while it was read");
        }
        Ok((file, seen))
    }

    /// Read a small input, checking `expected` or its listed digest.
    fn read_small(&self, name: &str, expected: Option<[u8; 32]>) -> Result<Vec<u8>, Refusal> {
        let (file, _) = self.open_input(name)?;
        let mut bytes = Vec::new();
        file.take(SMALL_LIMIT + 1)
            .read_to_end(&mut bytes)
            .or_else(|_| refuse("an input file is unreadable"))?;
        if bytes.len() as u64 > SMALL_LIMIT {
            return refuse("a small input file is too large");
        }
        let expected = match expected {
            Some(digest) => Some(digest),
            None if name == MARKER => self.digests.get(name).copied(),
            None => Some(
                *self
                    .digests
                    .get(name)
                    .ok_or_else(|| Refusal("an input file is not listed".into()))?,
            ),
        };
        // The marker is read before SHA256SUMS; the listing is checked later.
        if expected.is_some_and(|digest| Sha256::digest(&bytes).as_slice() != digest) {
            return refuse("an input file does not match its SHA-256 digest");
        }
        Ok(bytes)
    }

    /// Copy every survivor's store into a private directory of its own under
    /// `work`, mode 0700 with a 0600 file, verifying its digest as it copies.
    async fn copy_survivors(&self, work: &Path) -> Result<Vec<CopiedStore>, Refusal> {
        // The marker's digest is known only now; check it against the list.
        self.read_small(MARKER, None)?;
        let mut copies = Vec::new();
        for index in 0..self.survivors {
            let [identity, store] = survivor_files(index);
            let identity: ReplicaMarker =
                serde_json::from_slice(&self.read_small(&identity, None)?)
                    .or_else(|_| refuse("a survivor identity is not a daemon replica marker"))?;
            if !identity.replicated {
                return refuse("a survivor identity is not for a replicated store");
            }
            let marker = StoreMarker {
                installation_id: identity.installation_id,
                node_id: identity.node_id,
                epoch: identity.epoch,
            };
            let directory = work.join(format!("survivor-{index}"));
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .or_else(|_| refuse("could not create a private copy directory"))?;
            private_directory(&directory, Some(self.owner))?;
            let path = directory.join(STORE);
            self.copy_store(&store, &path)?;
            copies.push(CopiedStore {
                index,
                path,
                marker,
            });
        }
        Ok(copies)
    }

    fn copy_store(&self, name: &str, destination: &Path) -> Result<(), Refusal> {
        let (mut source, seen) = self.open_input(name)?;
        if seen.size > STORE_LIMIT {
            return refuse("a survivor store is too large");
        }
        let mut copy = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(destination)
            .or_else(|_| refuse("could not create a private copy"))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 1 << 20];
        let mut copied = 0u64;
        loop {
            let read = source
                .read(&mut buffer)
                .or_else(|_| refuse("a survivor store is unreadable"))?;
            if read == 0 {
                break;
            }
            copied += read as u64;
            if copied > seen.size {
                return refuse("an input file changed while it was read");
            }
            hasher.update(&buffer[..read]);
            copy.write_all(&buffer[..read])
                .or_else(|_| refuse("could not write a private copy"))?;
        }
        copy.sync_all()
            .or_else(|_| refuse("could not write a private copy"))?;
        if copied != seen.size || Some(&hasher.finalize().into()) != self.digests.get(name) {
            return refuse("a survivor store does not match its SHA-256 digest");
        }
        let after = source
            .metadata()
            .or_else(|_| refuse("a survivor store is unreadable"))?;
        if Identity::of(&after) != seen {
            return refuse("an input file changed while it was read");
        }
        let mode = fs::metadata(destination)
            .or_else(|_| refuse("could not inspect a private copy"))?
            .permissions()
            .mode();
        if mode & 0o777 != 0o600 {
            return refuse("a private copy is not mode 0600");
        }
        Ok(())
    }

    /// Each survivor's own signed approval: `approval-<i>.json` names
    /// survivor `i` as its candidate.
    fn approvals(
        &self,
        cut: &Cut,
    ) -> Result<Vec<canaveral_domain::SignedRecoveryApproval>, Refusal> {
        cut.survivors
            .iter()
            .map(|survivor| {
                let bytes = self.read_small(&approval_file(survivor.copy.index), None)?;
                let signed: canaveral_domain::SignedRecoveryApproval =
                    serde_json::from_slice(&bytes)
                        .or_else(|_| refuse("an approval is not a signed recovery approval"))?;
                if signed.approval.candidate != survivor.copy.marker.node_id {
                    return refuse("approval-<i>.json must name survivor <i> as its candidate");
                }
                Ok(signed)
            })
            .collect()
    }

    /// Every input file is still the one first listed, and no file appeared.
    fn unchanged(&self) -> Result<(), Refusal> {
        let mut names = BTreeSet::new();
        for entry in fs::read_dir(&self.directory)
            .or_else(|_| refuse("the input directory is unreadable"))?
        {
            let entry = entry.or_else(|_| refuse("the input directory is unreadable"))?;
            names.insert(entry.file_name().to_string_lossy().into_owned());
            let metadata = entry
                .path()
                .symlink_metadata()
                .or_else(|_| refuse("an input file is unreadable"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if self.seen.get(&name) != Some(&Identity::of(&metadata)) {
                return refuse("an input file changed during the invocation");
            }
        }
        if names.len() != self.seen.len() {
            return refuse("an input file changed during the invocation");
        }
        Ok(())
    }
}

fn parse_digest(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(digest)
}

/// Only the daemon's replicated identity.json is an input. Its three identity
/// fields must also match the identity read from the database on open.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplicaMarker {
    installation_id: Uuid,
    node_id: Uuid,
    epoch: u64,
    replicated: bool,
}

/// One survivor's private copy.
#[derive(Clone, Debug)]
struct CopiedStore {
    index: usize,
    path: PathBuf,
    marker: StoreMarker,
}

/// The holds a frozen store carries, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Holds {
    maintenance_offers: u64,
    maintenance_activations: u64,
    renewal_confirmations: u64,
    loss_pins: u64,
    promise_reservations: u64,
}

impl Holds {
    fn total(self) -> u64 {
        self.maintenance_offers
            + self.maintenance_activations
            + self.renewal_confirmations
            + self.loss_pins
            + self.promise_reservations
    }
}

/// What one survivor's copy shows once checked.
#[derive(Clone, Debug)]
struct Inspection {
    membership: Membership,
    applied: LogId,
    tail: LogId,
    snapshot_base: bool,
    key: LocalRecoveryKey,
    holds: Holds,
    retained_renewals: usize,
    renewal_floor: bool,
    dispatch_recorded: bool,
    /// The frozen state the read-back of a publication compares against.
    /// Never reported: it holds identifiers and keys.
    frozen: Frozen,
    trusted_voters: usize,
    mismatched_roster_rows: usize,
    learners: usize,
    nodes: usize,
    host_only_nodes: usize,
    domain_effect: Option<String>,
}

/// The parts of a survivor's applied state a publication must carry
/// unchanged, read before intake.
#[derive(Clone, Debug)]
struct Frozen {
    /// The retained renewal history, as JSON (null when absent).
    renewal_history: serde_json::Value,
    /// The local renewal floor, as JSON (null when absent).
    renewal_floor: serde_json::Value,
    /// The roster pinned at the old installation, if any.
    renewal_pin: serde_json::Value,
    /// The initial epoch's dispatch capability, as JSON (null when absent).
    vm_dispatch: serde_json::Value,
    mesh_fences: canaveral_domain::MeshFences,
    /// Each node row's incarnation and mesh key.
    node_keys: BTreeMap<Uuid, (u64, String)>,
}

#[derive(Clone, Debug)]
struct Inspected {
    copy: CopiedStore,
    inspection: Inspection,
}

/// The cut every survivor froze, checked across survivors.
struct Cut {
    survivors: Vec<Inspected>,
    installation_id: Uuid,
    epoch: u64,
    activation: LogPosition,
    voters: BTreeSet<Uuid>,
    lost: BTreeSet<Uuid>,
    /// The survivor whose frozen log [`select_frozen_log`] would choose.
    selected: usize,
}

impl Cut {
    async fn check(copies: &[CopiedStore], report: &mut Report) -> Result<Self, Refusal> {
        let mut survivors = Vec::new();
        for copy in copies {
            let marker = copy.marker;
            if marker.installation_id.is_nil()
                || marker.node_id.is_nil()
                || marker.epoch != canaveral_domain::INITIAL_EPOCH
            {
                return refuse("a survivor identity is not a phase 1 store of the initial epoch");
            }
            let inspection = inspect(&copy.path, marker).await?;
            survivors.push(Inspected {
                copy: copy.clone(),
                inspection,
            });
        }
        let first = &survivors[0];
        let activation = first
            .inspection
            .membership
            .log_id()
            .as_ref()
            .map(LogPosition::from_log_id)
            .ok_or_else(|| Refusal("a survivor has no activated roster".into()))?;
        let voters = first.inspection.membership.get_joint_config()[0].clone();
        for survivor in &survivors {
            let marker = survivor.copy.marker;
            let membership = &survivor.inspection.membership;
            if marker.installation_id != first.copy.marker.installation_id
                || marker.epoch != first.copy.marker.epoch
            {
                return refuse("the survivors are not of one installation and epoch");
            }
            if membership.log_id().as_ref().map(LogPosition::from_log_id) != Some(activation)
                || membership.get_joint_config().as_slice() != std::slice::from_ref(&voters)
            {
                return refuse("the survivors froze different rosters");
            }
            if survivor.inspection.key != first.inspection.key {
                return refuse("the survivors mirror different recovery keys");
            }
            if !voters.contains(&marker.node_id) {
                return refuse("a survivor is not a voter of the frozen roster");
            }
        }
        let surviving: BTreeSet<_> = survivors.iter().map(|s| s.copy.marker.node_id).collect();
        if surviving.len() != survivors.len() {
            return refuse("two survivor copies are of the same node");
        }
        let lost: BTreeSet<_> = voters.difference(&surviving).copied().collect();
        match (voters.len(), lost.len()) {
            (2, 1) | (4, 2) => {}
            (3, 2) => return refuse("recovery after losing two of three voters is refused"),
            _ => return refuse("the copies are not one survivor of two or two of four"),
        }
        // Every survivor's own frozen state must admit the approval each
        // candidate would sign, as intake checks it.
        let mut cut = Self {
            installation_id: first.copy.marker.installation_id,
            epoch: first.copy.marker.epoch,
            activation,
            voters,
            lost,
            selected: 0,
            survivors,
        };
        for candidate in 0..cut.survivors.len() {
            let intent = cut.intent(candidate, Uuid::from_u128(1));
            validate_cut(&intent)
                .or_else(|_| refuse("the derived manifest is not an eligible cut"))?;
            for survivor in &cut.survivors {
                eligible(&survivor.copy, intent.clone()).await?;
            }
        }
        cut.selected = cut
            .survivors
            .iter()
            .enumerate()
            .max_by_key(|(_, survivor)| {
                (
                    log_key(LogPosition::from_log_id(&survivor.inspection.tail)),
                    std::cmp::Reverse(survivor.copy.marker.node_id),
                )
            })
            .map(|(index, _)| index)
            .unwrap_or_default();
        cut.describe(report);
        Ok(cut)
    }

    fn intent(&self, candidate: usize, approval_id: Uuid) -> Intent {
        Intent {
            approval_id,
            installation_id: self.installation_id,
            epoch: self.epoch,
            candidate: self.survivors[candidate].copy.marker.node_id,
            activation: self.activation,
            voters: self.voters.clone(),
            fenced: self.lost.clone(),
            fenced_hosts: BTreeSet::new(),
        }
    }

    fn describe(&self, report: &mut Report) {
        report.put("voters", self.voters.len());
        report.put("lost_voters", self.lost.len());
        report.put("selected_source", self.selected);
        for survivor in &self.survivors {
            let at = |field: &str| format!("survivor_{}_{field}", survivor.copy.index);
            let inspection = &survivor.inspection;
            let unapplied = inspection.tail.index - inspection.applied.index;
            report.put(at("tail_applied"), unapplied == 0);
            report.put(at("unapplied_entries"), unapplied);
            report.put(at("snapshot_base"), inspection.snapshot_base);
            report.put(at("recovery_key_mirrored"), true);
            report.put(at("recovery_key_revision"), inspection.key.revision);
            report.put(at("trusted_voters"), inspection.trusted_voters);
            report.put(
                at("mismatched_roster_rows"),
                inspection.mismatched_roster_rows,
            );
            report.put(at("learners"), inspection.learners);
            report.put(at("node_rows"), inspection.nodes);
            report.put(at("host_only_nodes"), inspection.host_only_nodes);
            report.put(
                at("domain_effect_recorded"),
                inspection.domain_effect.is_some(),
            );
            report.put(at("retained_renewals"), inspection.retained_renewals);
            report.put(at("renewal_floor"), inspection.renewal_floor);
            report.put(
                at("renewal_roster_pinned"),
                !inspection.frozen.renewal_pin.is_null(),
            );
            report.put(at("dispatch_recorded"), inspection.dispatch_recorded);
            let holds = inspection.holds;
            report.put(at("maintenance_offers"), holds.maintenance_offers);
            report.put(at("maintenance_activations"), holds.maintenance_activations);
            report.put(at("renewal_confirmations"), holds.renewal_confirmations);
            report.put(at("loss_pins"), holds.loss_pins);
            report.put(at("promise_reservations"), holds.promise_reservations);
        }
    }

    fn manifest(&self, candidate: usize) -> serde_json::Value {
        let intent = self.intent(candidate, Uuid::nil());
        serde_json::json!({
            "installationId": intent.installation_id,
            "epoch": intent.epoch,
            "candidate": intent.candidate,
            "activation": {
                "term": intent.activation.term,
                "leader": intent.activation.leader,
                "index": intent.activation.index,
            },
            "voters": intent.voters,
            "lost": intent.fenced,
            "lostHosts": intent.fenced_hosts,
        })
    }
}

/// The survivor's own frozen state admits `intent`, checked on its copy
/// without writing a surrender.
async fn eligible(copy: &CopiedStore, intent: Intent) -> Result<(), Refusal> {
    let local = copy.marker;
    let db = open_copy(copy.path.clone(), local).await?;
    let result = db
        .run(move |handle| eligible_frontier(&handle.connection, local, &intent))
        .await;
    db.close()
        .await
        .or_else(|_| refuse("could not close a private copy"))?;
    match result {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => refuse(format!(
            "a survivor's frozen state does not admit the derived manifest ({})",
            refusal_reason(error)
        )),
        Err(_) => refuse("a private copy could not be read"),
    }
}

async fn open_copy(path: PathBuf, local: StoreMarker) -> Result<Database, Refusal> {
    let opened =
        tokio::task::spawn_blocking(move || Database::open(path, OpenMode::Recovery(local), true))
            .await
            .or_else(|_| refuse("could not open a private copy"))?;
    opened.or_else(|error| {
        refuse(format!(
            "the store refused a private copy ({})",
            open_error_name(error)
        ))
    })
}

/// The variant name of an open error, without the identifiers it carries.
fn open_error_name(error: OpenError) -> String {
    let text = format!("{error:?}");
    text.split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Check one copy: exact formats first, read without SQLite writing, then
/// the store's own recovery open and read-only checks inside it.
async fn inspect(path: &Path, local: StoreMarker) -> Result<Inspection, Refusal> {
    check_formats(path)?;
    let db = open_copy(path.to_owned(), local).await?;
    let result = db
        .run(move |handle| read_inspection(&handle.connection, local))
        .await;
    db.close()
        .await
        .or_else(|_| refuse("could not close a private copy"))?;
    result.or_else(|_| refuse("a private copy could not be read"))?
}

/// The schema and Raft format must be exactly this build's, so opening the
/// copy migrates nothing.
fn check_formats(path: &Path) -> Result<(), Refusal> {
    use std::fmt::Write as _;
    let mut uri = String::from("file:");
    for byte in path.as_os_str().as_encoded_bytes() {
        write!(uri, "%{byte:02X}").unwrap();
    }
    uri.push_str("?immutable=1");
    let db = Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .or_else(|_| refuse("a survivor store is not an SQLite database"))?;
    let version: u32 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .or_else(|_| refuse("a survivor store is not an SQLite database"))?;
    if version != crate::format::SCHEMA_VERSION {
        return refuse("a survivor store's schema is not this build's");
    }
    let format: u32 = db
        .query_row(
            "SELECT raft_format FROM identity WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .or_else(|_| refuse("a survivor store has no identity"))?;
    if format != crate::format::RAFT_FORMAT {
        return refuse("a survivor store's Raft format is not this build's");
    }
    Ok(())
}

fn count(db: &Connection, sql: &str) -> StorageResult<u64> {
    let count: i64 = db.query_row(sql, [], |row| row.get(0)).map_err(sql_error)?;
    u64::try_from(count).map_err(|_| StoreError::Corrupt)
}

fn read_inspection(
    db: &Connection,
    local: StoreMarker,
) -> StorageResult<Result<Inspection, Refusal>> {
    let refused = |reason: &str| Ok(Err(Refusal(reason.into())));
    if has_surrendered(db)?
        || count(db, "SELECT count(*) FROM recovery_approval")? != 0
        || count(db, "SELECT count(*) FROM recovery_approval_refusal")? != 0
        || count(db, "SELECT count(*) FROM recovery_seed_chunks")? != 0
    {
        return refused("a survivor copy already holds recovery state");
    }
    let pending: i64 = db
        .query_row(
            "SELECT bootstrap_pending FROM identity WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if pending != 0 {
        return refused("a survivor copy is still bootstrapping");
    }
    let rows = crate::records::Rows::new(db, None);
    if canaveral_domain::persistence::installation_row(&rows)?
        .is_none_or(|row| row.id != local.installation_id)
        || canaveral_domain::persistence::installation_epoch(&rows)? != local.epoch
    {
        return refused("a survivor copy's installation record does not match its identity");
    }
    let Some(membership) = raft_state::<Membership>(db, raft::MEMBERSHIP)? else {
        return refused("a survivor copy has no applied roster");
    };
    if membership.get_joint_config().len() != 1 || membership.log_id().is_none() {
        return refused("a survivor copy's roster is joint or not activated");
    }
    let committed = crate::replication::control_state(db)?;
    let control = serde_json::to_value(&committed).map_err(|_| StoreError::Corrupt)?;
    if !control["pending"].is_null()
        || control["seal_required"].as_bool().unwrap_or(false)
        || crate::replication::pending(db)?.is_some()
    {
        return refused(
            "a survivor copy has a membership change, seal or leader command in flight",
        );
    }
    let trust = crate::replication::applied_trust(db, local)?;
    if trust.pending_learner.is_some() {
        return refused("a survivor copy has a learner admission in flight");
    }
    let voters = &membership.get_joint_config()[0];
    // Publication requires the candidate's own row to carry exactly the
    // trust the roster gives it; another member's row may have moved on.
    let mut mismatched_roster_rows = 0;
    for (id, (identity, ca)) in &trust.issuers {
        let row = canaveral_domain::persistence::node_row(&rows, *id)?;
        if !row.is_some_and(|node| {
            node.cluster.roles.control
                && node.cluster.control_ca.as_ref() == Some(ca)
                && node.cluster.incarnation == identity.incarnation
        }) {
            if *id == local.node_id {
                return refused(
                    "a survivor's own node row does not carry the control role and CA its roster trusts",
                );
            }
            mismatched_roster_rows += 1;
        }
    }
    let Some(key) = local_public_key(db)? else {
        return refused("a survivor copy has no mirrored recovery key");
    };
    if recovery_key(&rows)?
        .is_none_or(|record| record.public_key != key.public_key || record.revision != key.revision)
    {
        return refused(
            "a survivor copy's mirrored recovery key does not match its applied record",
        );
    }
    let applied = raft::last_applied(db)?.ok_or(StoreError::Corrupt)?;
    let Some(tail) = raft::durable_tail(db)? else {
        return refused("a survivor copy has no durable log position");
    };
    if tail.index < applied.index {
        return refused("a survivor's applied position exceeds its log tail");
    }
    let promises = raft_state::<serde_json::Value>(db, "promise_reservations")?;
    let reservations = match promises {
        None => 0,
        Some(journal) => journal["reservations"]
            .as_array()
            .ok_or(StoreError::Corrupt)?
            .len() as u64,
    };
    // A grant can still be in the replicated history after its active
    // confirmation is gone. Distinguish that history and the local floor
    // from a hold that prevents this driver from attempting publication.
    let retained_renewals = raft_state::<Vec<serde_json::Value>>(db, "renewal_history")?
        .map_or(0, |history| history.len());
    let renewal = raft_state::<serde_json::Value>(db, "renewal")?.unwrap_or_default();
    let floor = renewal["floor"].clone();
    let renewal_floor = !floor.is_null();
    let dispatch_recorded = !control["vm_dispatch"].is_null();
    let holds = Holds {
        maintenance_offers: committed.prior_maintenance_offers.len() as u64
            + u64::from(committed.maintenance_offer.is_some()),
        maintenance_activations: committed.maintenance_activations.len() as u64,
        renewal_confirmations: count(db, "SELECT count(*) FROM renewal_confirmations")?,
        loss_pins: count(db, "SELECT count(*) FROM loss_pins")?,
        promise_reservations: reservations,
    };
    let mut nodes = 0;
    let mut host_only_nodes = 0;
    let mut node_keys = BTreeMap::new();
    let mut after = None;
    loop {
        let page = rows.objects(canaveral_domain::Collection::Nodes, after, 128)?;
        let Some((last, _)) = page.last() else {
            break;
        };
        after = Some(last.id);
        for (_, record) in page {
            if let Record::Resource(canaveral_domain::Resource::Node(node)) = record {
                nodes += 1;
                if !node.cluster.roles.control && !voters.contains(&node.id) {
                    host_only_nodes += 1;
                }
                node_keys.insert(
                    node.id,
                    (
                        node.cluster.incarnation,
                        node.cluster.identity.mesh_public_key.clone(),
                    ),
                );
            }
        }
    }
    Ok(Ok(Inspection {
        mismatched_roster_rows,
        learners: membership.membership().non_write_voter_ids().count(),
        trusted_voters: trust
            .issuers
            .keys()
            .filter(|id| voters.contains(id))
            .count(),
        snapshot_base: raft_state::<snapshot::Meta>(db, snapshot::SNAPSHOT_META)?
            .and_then(|meta| meta.last_log_id)
            .is_some(),
        domain_effect: recorded_domain_effect(db)?,
        retained_renewals,
        renewal_floor,
        dispatch_recorded,
        frozen: Frozen {
            renewal_history: raft_state::<serde_json::Value>(db, "renewal_history")?
                .unwrap_or_default(),
            renewal_floor: floor,
            renewal_pin: renewal["pinned"].clone(),
            vm_dispatch: control["vm_dispatch"].clone(),
            mesh_fences: canaveral_domain::persistence::mesh_fences(&rows)?,
            node_keys,
        },
        membership,
        applied,
        tail,
        key,
        holds,
        nodes,
        host_only_nodes,
    }))
}

/// The domain effect version the last control membership entry the log
/// retains names, as publication reads it.
fn recorded_domain_effect(db: &Connection) -> StorageResult<Option<String>> {
    let mut statement = db
        .prepare("SELECT entry FROM raft_log ORDER BY position DESC")
        .map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let bytes: Vec<u8> = row.get(0).map_err(sql_error)?;
        if let Payload::Control(_, effect) = decode::<Entry>(&bytes)?.payload {
            return Ok(effect.domain_effect);
        }
    }
    Ok(None)
}

/// Write one manifest per surviving candidate into a fresh private
/// directory. The CLI signs each with `canaveral recovery-key approve`.
fn write_manifests(directory: &Path, cut: &Cut) -> Result<(), Refusal> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(directory)
        .or_else(|_| refuse("the manifest directory already exists or cannot be created"))?;
    private_directory(directory, None)?;
    for (candidate, survivor) in cut.survivors.iter().enumerate() {
        let bytes = serde_json::to_vec_pretty(&cut.manifest(candidate)).unwrap();
        let path = directory.join(format!("manifest-{}.json", survivor.copy.index));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .or_else(|_| refuse("could not write a manifest"))?;
        file.write_all(&bytes)
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.sync_all())
            .or_else(|_| refuse("could not write a manifest"))?;
    }
    Ok(())
}

/// The receipts intake produced, by survivor position in the cut, and the
/// candidate the recovery proceeds with.
struct Taken {
    candidate: usize,
    receipts: Vec<Receipt>,
}

async fn take_approval(
    copy: &CopiedStore,
    signed: SignedRecoveryApproval,
    proof: Option<CandidateProof>,
    now: u64,
) -> Result<Receipt, SurrenderError> {
    intake(
        RecoveryEntry::Enabled,
        &copy.path,
        copy.marker,
        signed,
        proof,
        now,
    )
    .await
}

/// Only the self-pledges run concurrently. Wait for both tasks to finish
/// before any peer claim is delivered or either work directory is removed.
async fn competing_pledges(
    cut: &Cut,
    approvals: &[SignedRecoveryApproval],
    now: u64,
) -> Result<[Receipt; 2], Refusal> {
    use tokio::{sync::Barrier, time::timeout};

    let ready = Arc::new(Barrier::new(2));
    let spawn = |index: usize| {
        let copy = cut.survivors[index].copy.clone();
        let signed = approvals[index].clone();
        let ready = Arc::clone(&ready);
        tokio::spawn(async move {
            timeout(std::time::Duration::from_secs(10), ready.wait())
                .await
                .or_else(|_| refuse("the competing intake rendezvous timed out"))?;
            let intent = approval_intent(&signed.approval);
            let receipt = take_approval(&copy, signed, None, now)
                .await
                .map_err(|error| {
                    Refusal(format!(
                        "competing self-intake was refused ({})",
                        refusal_reason(error)
                    ))
                })?;
            if receipt.local != copy.marker || receipt.intent != intent {
                return refuse("a competing self-pledge did not name its own approved intent");
            }
            Ok(receipt)
        })
    };
    let (first, second) = tokio::join!(spawn(0), spawn(1));
    let finished = |result: Result<Result<Receipt, Refusal>, tokio::task::JoinError>| {
        result.or_else(|_| refuse("a competing intake task failed"))?
    };
    Ok([finished(first)?, finished(second)?])
}

async fn check_blocked_candidate(
    cut: &Cut,
    copy: &CopiedStore,
    expected: SurrenderError,
) -> Result<(), Refusal> {
    // Collection is also the first gate of seed preparation.
    if collected_receipts(&copy.path, copy.marker).await.err() != Some(expected) {
        return refuse("a competing candidate did not have the expected receipt refusal");
    }
    if publish(
        RecoveryEntry::Enabled,
        &copy.path,
        copy.marker,
        publication_effect(cut),
    )
    .await
    .err()
        != Some(expected)
    {
        return refuse("a competing candidate did not have the expected publication refusal");
    }
    let target = publication_target(&copy.path)
        .or_else(|_| refuse("the competing publication target could not be derived"))?;
    if !matches!(
        target.symlink_metadata(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    ) {
        return refuse("absence of a competing publication could not be verified");
    }
    Ok(())
}

/// How [`take_in`] delivers the approvals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    /// One intake at a time.
    Sequential,
    /// Two self-pledges from concurrent tasks, then both claims.
    Compete,
    /// As `Compete`, with the conversion's process killed before the
    /// candidate records its receipt.
    Crash,
}

/// Convert the higher survivor in a child test process, and kill that child
/// after it replies with its receipt and before the candidate records it.
/// Require the conversion to be durable already, the candidate to hold only
/// its own receipt and neither survivor to publish. Then replay the same
/// claim against the reopened copy and require the identical receipt. The
/// reply read before the kill is used only for these comparisons.
async fn crash_before_receipt(
    cut: &Cut,
    candidate: usize,
    signed: &SignedRecoveryApproval,
    proof: CandidateProof,
    now: u64,
    report: &mut Report,
) -> Result<Receipt, Refusal> {
    let winner = &cut.survivors[candidate].copy;
    let converting = &cut.survivors[1 - candidate].copy;
    let directory = converting
        .path
        .parent()
        .ok_or_else(|| Refusal("a private copy has no directory".into()))?;
    let request = Request {
        store: ChildStore::WorkCopy,
        local: converting.marker,
        approval: signed.clone(),
        candidate: proof.authenticated_candidate,
        proof: proof.receipt.clone(),
        now,
    };
    let lost = convert_in_child_and_kill(directory, &request)
        .await
        .map_err(|reason| Refusal(format!("the conversion crash failed: {reason}")))?;
    report.put("crash_child_deaths", 1);

    // Read before any replay, which would otherwise convert a survivor the
    // child had left unconverted and return the same receipt.
    let local = converting.marker;
    let db = open_copy(converting.path.clone(), local).await?;
    let journal = db
        .run(move |handle| read_journal(&handle.connection, local))
        .await;
    db.close()
        .await
        .or_else(|_| refuse("could not close a private copy"))?;
    let durable = journal
        .or_else(|_| refuse("a private copy could not be read"))?
        .is_some_and(|journal| journal.receipt == lost && journal.peer.is_none());
    if !durable || lost.intent != proof.receipt.intent {
        return refuse("the killed child's conversion was not durable");
    }
    report.put("crash_conversion_durable", 1);
    check_blocked_candidate(cut, winner, SurrenderError::IncompleteSurrenders).await?;
    check_blocked_candidate(cut, converting, SurrenderError::ReceiptMismatch).await?;
    report.put("crash_blocked_publications", 2);

    let replayed = take_approval(converting, signed.clone(), Some(proof), now)
        .await
        .map_err(|error| {
            Refusal(format!(
                "the replayed conversion was refused ({})",
                refusal_reason(error)
            ))
        })?;
    if replayed != lost {
        return refuse("the replayed conversion returned another receipt");
    }
    report.put("crash_replay_identical", 1);
    Ok(replayed)
}

/// Take in each survivor's own approval, and with two survivors convert
/// the higher to the lower candidate (D120); then collect the candidate's
/// complete set and show that every survivor refuses the old epoch.
async fn take_in(
    cut: &Cut,
    approvals: Vec<SignedRecoveryApproval>,
    now: u64,
    flow: Flow,
    report: &mut Report,
) -> Result<Taken, Refusal> {
    let compete = flow != Flow::Sequential;
    let survivor = |index: usize| &cut.survivors[index].copy;
    let take = |index, signed, proof| take_approval(survivor(index), signed, proof, now);
    let refused = |what: &str, error: SurrenderError| {
        Refusal(format!("{what} was refused ({})", refusal_reason(error)))
    };
    // The lower node ID is the candidate a conversion can move to (D120).
    let candidate = (0..cut.survivors.len())
        .min_by_key(|index| survivor(*index).marker.node_id)
        .unwrap_or_default();
    let pledges = if compete {
        let pledges = competing_pledges(cut, &approvals, now).await?;
        for survivor in &cut.survivors {
            check_blocked_candidate(cut, &survivor.copy, SurrenderError::IncompleteSurrenders)
                .await?;
        }
        let other = 1 - candidate;
        // As with the conversion below, the driver asserts peer identity
        // from the detached copy that durably issued the receipt.
        let higher_claim = CandidateProof {
            authenticated_candidate: survivor(other).marker,
            receipt: pledges[other].clone(),
        };
        if take(candidate, approvals[other].clone(), Some(higher_claim))
            .await
            .err()
            != Some(SurrenderError::AlreadySurrendered)
        {
            return refuse("the lower candidate did not refuse the higher survivor's claim");
        }
        report.put("competing_self_pledges", pledges.len());
        report.put("competing_incomplete_sets", pledges.len());
        report.put("competing_higher_claim", "refused");
        Some(pledges)
    } else {
        None
    };
    let own = match &pledges {
        Some(pledges) => pledges[candidate].clone(),
        None => take(candidate, approvals[candidate].clone(), None)
            .await
            .map_err(|error| refused("the candidate's intake", error))?,
    };
    let again = take(candidate, approvals[candidate].clone(), None)
        .await
        .map_err(|error| refused("the candidate's repeated intake", error))?;
    if again != own {
        return refuse("a repeated intake returned another receipt");
    }
    report.put("intake_candidate", survivor(candidate).index);
    report.put("intake_repeats_identical", 1);
    let mut receipts = vec![own.clone()];
    if cut.survivors.len() == 2 {
        let other = 1 - candidate;
        let self_pledge = match pledges {
            Some(pledges) => pledges[other].clone(),
            None => take(other, approvals[other].clone(), None)
                .await
                .map_err(|error| refused("the other survivor's own intake", error))?,
        };
        let proof = || CandidateProof {
            authenticated_candidate: survivor(candidate).marker,
            receipt: own.clone(),
        };
        let converted = if flow == Flow::Crash {
            let signed = &approvals[candidate];
            crash_before_receipt(cut, candidate, signed, proof(), now, report).await?
        } else {
            take(other, approvals[candidate].clone(), Some(proof()))
                .await
                .map_err(|error| refused("the conversion", error))?
        };
        if converted.intent != own.intent
            || converted.last_log != self_pledge.last_log
            || converted.snapshot_base != self_pledge.snapshot_base
        {
            return refuse("the conversion changed the frozen frontier or another field");
        }
        let repeated = take(other, approvals[candidate].clone(), Some(proof()))
            .await
            .map_err(|error| refused("the repeated conversion", error))?;
        if repeated != converted {
            return refuse("a repeated conversion returned another receipt");
        }
        // The survivor's own approval no longer names its journal's intent.
        match take(other, approvals[other].clone(), None).await {
            Err(SurrenderError::ApprovalReplayed) => {}
            _ => {
                return refuse("the converted survivor's own approval was not refused as a replay");
            }
        }
        let local = survivor(candidate).marker;
        let peer = survivor(other).marker;
        let path = survivor(candidate).path.clone();
        let set = record_receipt(&path, local, peer, converted.clone())
            .await
            .map_err(|error| refused("recording the converted receipt", error))?;
        let set_again = record_receipt(&path, local, peer, converted.clone())
            .await
            .map_err(|error| refused("recording the receipt again", error))?;
        if set != set_again {
            return refuse("recording the same receipt again returned another set");
        }
        if compete {
            check_blocked_candidate(cut, survivor(other), SurrenderError::ReceiptMismatch).await?;
            report.put("competing_loser_publish", "refused");
        }
        let refusals = approval_refusals(&survivor(other).path, peer)
            .await
            .map_err(|error| refused("reading the refusals", error))?;
        report.put("conversion", "converted");
        report.put("conversion_repeats_identical", 1);
        report.put("receipt_records_identical", 1);
        report.put("own_approval_after_conversion", "replayed");
        report.put("recorded_refusals", refusals.len());
        receipts.push(converted);
    }
    let collected = collected_receipts(&survivor(candidate).path, survivor(candidate).marker)
        .await
        .map_err(|error| refused("collecting the receipts", error))?;
    if collected != receipts {
        return refuse("the collected receipts differ from those taken in");
    }
    let selected = select_frozen_log(&own.intent, &collected)
        .map_err(|error| refused("selecting the frozen log", error))?;
    let selected = cut
        .survivors
        .iter()
        .position(|survivor| survivor.copy.marker == selected.local)
        .ok_or_else(|| Refusal("the selected log is of no survivor copy".into()))?;
    if selected != cut.selected {
        return refuse("the selected log is not the one the derived cut predicted");
    }
    report.put("receipts_collected", collected.len());
    report.put("intake_selected_source", cut.survivors[selected].copy.index);
    for survivor in &cut.survivors {
        let path = survivor.copy.path.clone();
        let local = survivor.copy.marker;
        let opened = tokio::task::spawn_blocking(move || {
            Database::open(path, OpenMode::Existing(local.into()), true).err()
        })
        .await
        .or_else(|_| refuse("could not reopen a private copy"))?;
        if opened != Some(OpenError::RecoverySurrendered) {
            return refuse("a surrendered survivor did not refuse its old epoch");
        }
    }
    report.put("old_epoch_refusals", cut.survivors.len());
    Ok(Taken {
        candidate,
        receipts: collected,
    })
}

/// The control-role effect under the version the frozen log recorded. Its
/// rule is the domain's own, the one the daemon's effect delegates to.
struct StandInEffect(String);

impl crate::replication::MembershipDomainEffect for StandInEffect {
    fn version(&self) -> &str {
        &self.0
    }

    fn eligible_learner(
        &self,
        _: Option<&canaveral_domain::Node>,
        _: &crate::replication::Peer,
        _: &canaveral_domain::PublicControlCa,
        _: Option<&[u8]>,
    ) -> bool {
        false
    }

    fn remove_control_authority(
        &self,
        rows: &mut dyn canaveral_domain::persistence::Transaction,
        identity: PeerIdentity,
        _: LogPosition,
    ) -> StorageResult<()> {
        canaveral_domain::remove_control_authority(
            rows,
            canaveral_domain::NodeActor {
                node_id: identity.node_id,
                incarnation: identity.incarnation,
            },
        )
    }
}

/// The version publication uses when no retained entry records one.
const STAND_IN_EFFECT: &str = "offline-rehearsal-stand-in";

fn publication_effect(cut: &Cut) -> Arc<dyn crate::replication::MembershipDomainEffect> {
    let version = cut.survivors[cut.selected]
        .inspection
        .domain_effect
        .clone()
        .unwrap_or_else(|| STAND_IN_EFFECT.to_owned());
    Arc::new(StandInEffect(version))
}

/// A target in the private work directory, after independent read-back.
struct VerifiedPublication {
    target: PathBuf,
    receipt: PublishReceipt,
    copied_renewal_samples: usize,
    /// The held grants the publication carried, in the `held-grant` stage.
    held: Option<held_grant::HeldGrants>,
}

/// Seed and publish only from an empty replay tail with no active holds,
/// under a test clock and the stand-in domain effect, then read the
/// published store back. Otherwise stop after intake.
async fn seed_and_publish(
    cut: &Cut,
    taken: &Taken,
    report: &mut Report,
) -> Result<Option<VerifiedPublication>, Refusal> {
    let selected = &cut.survivors[cut.selected];
    let skip = if selected.inspection.tail != selected.inspection.applied {
        Some("replay-tail-not-empty")
    } else if cut
        .survivors
        .iter()
        .any(|survivor| survivor.inspection.holds.total() != 0)
    {
        Some("holds-present")
    } else {
        None
    };
    if let Some(reason) = skip {
        report.put("seed", format!("skipped:{reason}"));
        report.put("publish", "skipped");
        return Ok(None);
    }
    seed_publish_and_read_back(cut, taken, None, report)
        .await
        .map(Some)
}

/// Seed, publish twice and read back, once the caller has decided the
/// selected image may be attempted. With `held`, the selected source's
/// keyed renewal confirmations are the only holds, replayed under the
/// renewal policy and required unchanged in the publication.
async fn seed_publish_and_read_back(
    cut: &Cut,
    taken: &Taken,
    held: Option<&held_grant::HeldGrants>,
    report: &mut Report,
) -> Result<VerifiedPublication, Refusal> {
    publish_after_wait(cut, taken, held, report, SeedWait::Fixture).await
}

enum SeedWait {
    Fixture,
    // Only the two-guest rehearsal elects a real wait. It refuses any
    // maintenance hold before this point and certifies no stop allowance.
    Guest(fn() -> Option<crate::replication::RenewalInstant>),
}

impl SeedWait {
    fn first(&self) -> Result<crate::replication::RenewalInstant, Refusal> {
        match self {
            Self::Fixture => clock_sample(1, 0),
            Self::Guest(sample) => sample(),
        }
        .filter(|value| !value.origin.is_nil())
        .ok_or_else(|| Refusal("missing initial recovery clock".into()))
    }

    async fn last(
        &self,
        start: crate::replication::RenewalInstant,
        ordinary_wait_ns: u64,
        report: &mut Report,
    ) -> Result<crate::replication::RenewalInstant, Refusal> {
        match self {
            Self::Fixture => Ok(clock_sample(1, ordinary_wait_ns).unwrap()),
            Self::Guest(sample) => {
                // Add two ticks beyond the required interval for the
                // centisecond resolution of the guest's uptime.
                tokio::time::sleep(std::time::Duration::from_nanos(
                    ordinary_wait_ns + 20_000_000,
                ))
                .await;
                let end = sample().ok_or_else(|| Refusal("missing final recovery clock".into()))?;
                if end.origin != start.origin
                    || !matches!(end.elapsed_nanos.checked_sub(start.elapsed_nanos), Some(n) if n >= ordinary_wait_ns)
                {
                    return refuse("the recovery clock changed boot or the drain was too short");
                }
                report.put("guest_seed_start_ns", start.elapsed_nanos);
                report.put("guest_seed_end_ns", end.elapsed_nanos);
                Ok(end)
            }
        }
    }
}

async fn publish_after_wait(
    cut: &Cut,
    taken: &Taken,
    held: Option<&held_grant::HeldGrants>,
    report: &mut Report,
    wait: SeedWait,
) -> Result<VerifiedPublication, Refusal> {
    let selected = &cut.survivors[cut.selected];
    let candidate = &cut.survivors[taken.candidate].copy;
    let source = &selected.copy;
    // A keyed grant replays only under the daemon's renewal policy.
    let policy: Arc<dyn crate::replication::ConsensusGate> = match held {
        Some(_) => Arc::new(super::super::grant::RenewalGate),
        None => Arc::new(ReplayPolicy),
    };
    let incarnation = selected
        .inspection
        .membership
        .get_node(&source.marker.node_id)
        .map_or(1, raft::Member::incarnation);
    let refused = |what: &str, error: SurrenderError| {
        Refusal(format!("{what} was refused ({})", refusal_reason(error)))
    };
    let (ordinary_wait_ns, certified_hold_ns, maintenance_stop_tail_ns) = match wait {
        SeedWait::Fixture => (10, 20, 2),
        SeedWait::Guest(_) => (125_000_000_000, 0, 0),
    };
    let mut prepared = prepare_seed(
        &candidate.path,
        candidate.marker,
        &source.path,
        ReplayGate {
            selected: PeerIdentity::from_marker(source.marker, incarnation),
            policy,
        },
        RecoveryTiming {
            ordinary_wait_ns,
            certified_hold_ns,
            slow_host_ppm: 1_000_000,
            fast_controller_ppm: 1_000_000,
            maintenance_stop_tail_ns,
        },
        0,
    )
    .await
    .map_err(|error| refused("preparing the seed", error))?;
    let start = wait.first()?;
    if prepared
        .journal(Some(start))
        .await
        .map_err(|error| refused("the seed journal", error))?
        .is_some()
    {
        return refuse("the seed was written before the drain");
    }
    let end = wait.last(start, ordinary_wait_ns, report).await?;
    let seed = prepared
        .journal(Some(end))
        .await
        .map_err(|error| refused("the seed journal", error))?
        .ok_or_else(|| Refusal("the seed was not written after the drain".into()))?;
    if taken
        .receipts
        .iter()
        .find(|receipt| receipt.local == source.marker)
        != Some(&seed.selected)
        || seed.boot_node_id != candidate.marker.node_id
    {
        return refuse("the seed names another source or candidate");
    }
    report.put("seed", "journaled");
    report.put("seed_chunks", seed.chunks);
    let published = publish(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.marker,
        publication_effect(cut),
    )
    .await
    .map_err(|error| refused("publication", error))?;
    let confirmed = publish(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.marker,
        publication_effect(cut),
    )
    .await
    .map_err(|error| refused("the confirming publication", error))?;
    if confirmed != published {
        return refuse("the confirming publication returned another receipt");
    }
    if published.marker.epoch != cut.epoch + 1
        || published.marker.node_id != candidate.marker.node_id
        || published.membership.index <= seed.selected.last_log.index
    {
        return refuse("the publication is not the candidate's next epoch after the selected log");
    }
    report.put("publish", "published");
    report.put("publish_confirmed_identical", 1);
    report.put("published_epoch_step", published.marker.epoch - cut.epoch);
    report.put("sole_voter", candidate.index);
    let target = publication_target(&candidate.path)
        .or_else(|_| refuse("the publication target could not be derived"))?;
    let expected = Expected::of(cut, taken.candidate, &published)?.holding(held);
    let shown = read_back(&target, &expected)?;
    shown.describe(report);
    Ok(VerifiedPublication {
        target,
        receipt: published,
        copied_renewal_samples: shown.copied_renewal_samples,
        held: held.cloned(),
    })
}

/// The other survivor of two of four: its copy, its original marker and
/// its old-epoch peer identity under the frozen roster's incarnation.
struct FencedSurvivor {
    path: PathBuf,
    marker: StoreMarker,
    identity: PeerIdentity,
}

impl FencedSurvivor {
    /// None with one survivor. It must be a voter of the selected frozen
    /// roster, so its refusal is not merely that of a non-voter.
    fn of(cut: &Cut, candidate: usize) -> Result<Option<Self>, Refusal> {
        if cut.survivors.len() != 2 {
            return Ok(None);
        }
        let copy = &cut.survivors[1 - candidate].copy;
        let roster = &cut.survivors[cut.selected].inspection.membership;
        let node = copy.marker.node_id;
        let Some(member) = roster
            .get_node(&node)
            .filter(|_| roster.voter_ids().any(|id| id == node))
        else {
            return refuse("the other survivor is not a voter of the frozen roster");
        };
        Ok(Some(Self {
            path: copy.path.clone(),
            marker: copy.marker,
            identity: PeerIdentity::from_marker(copy.marker, member.incarnation()),
        }))
    }

    /// Beside the started candidate: the survivor's own replicated open is
    /// refused as surrendered, and its old-epoch vote and append are
    /// refused by the recovered leader.
    async fn check(&self, leader: &SqliteStore) -> Result<(), Refusal> {
        let network = MemoryNetwork::new(1, Arc::new(TokioClock));
        let transport = network
            .attach(self.identity)
            .or_else(|_| refuse("could not attach the isolated test transport"))?;
        let options = ReplicationOptions::new(transport);
        match SqliteStore::open_replicated(&self.path, self.marker, options).await {
            Err(OpenError::RecoverySurrendered) => {}
            Err(_) => return refuse("the other survivor's open failed for another reason"),
            Ok(store) => {
                let _ = store.shutdown().await;
                return refuse("the other survivor opened its old epoch");
            }
        }
        // The open above waited for this sole voter to lead.
        crate::replication::check_old_epoch_vote_and_append(leader, self.identity)
            .await
            .or_else(refuse)
    }
}

async fn restart_published(
    published: &VerifiedPublication,
    expected: &Expected<'_>,
    fenced: Option<&FencedSurvivor>,
    report: &mut Report,
) -> Result<(), Refusal> {
    use tokio::time::timeout;

    let marker = expected.marker;
    let local = PeerIdentity::from_marker(marker, expected.incarnation);
    let limit = crate::STARTUP_TIMEOUT;
    report.put("copied_renewal_samples", published.copied_renewal_samples);
    let mut fenced_starts = 0;
    let mut held_starts = 0;
    for phase in ["first_start", "restart"] {
        let network = MemoryNetwork::new(1, Arc::new(TokioClock));
        let transport = network
            .attach(local)
            .or_else(|_| refuse("could not attach the isolated test transport"))?;
        // A pinned roster requires durable admission on every open. The
        // grant fixture's gate has no signing credentials or host clock.
        // No membership operation or renewal runs in this rehearsal.
        let mut options = ReplicationOptions::new(transport);
        options.gate = Arc::new(super::super::grant::RenewalGate);
        // Give the store's own readiness deadline time to run its cleanup.
        let store = timeout(
            limit * 2,
            SqliteStore::open_replicated(&published.target, marker, options),
        )
        .await
        .or_else(|_| refuse(format!("{phase} timed out")))?
        .or_else(|error| {
            let reason = match error {
                OpenError::Storage(StoreError::Unavailable) => "StorageUnavailable".to_owned(),
                other => open_error_name(other),
            };
            refuse(format!("{phase} refused the verified image {reason}"))
        })?;

        let checked = timeout(limit, async {
            check_started(&store, local, expected).await?;
            match fenced {
                Some(survivor) => survivor.check(&store).await,
                None => Ok(()),
            }
        })
        .await;
        // Shut down even if a check refused or timed out.
        timeout(limit, store.shutdown())
            .await
            .or_else(|_| refuse(format!("{phase} shutdown timed out")))?
            .or_else(|_| refuse(format!("{phase} shutdown failed")))?;
        checked.or_else(|_| refuse(format!("{phase} checks timed out")))??;
        report.put(phase, "verified");
        fenced_starts += usize::from(fenced.is_some());
        held_starts += usize::from(expected.held.is_some());
    }
    if fenced.is_some() {
        report.put("fenced_open_refusals", fenced_starts);
        report.put("fenced_vote_refusals", fenced_starts);
        report.put("fenced_append_refusals", fenced_starts);
    }
    if expected.held.is_some() {
        // Each start compared its keyed confirmations with the selected
        // source's; any difference, absence or new-epoch grant refused.
        report.put("held_grant_starts_carried_unchanged", held_starts);
        report.put("held_grant_starts_new_epoch_confirmations", 0);
    }
    Ok(())
}

async fn check_started(
    store: &SqliteStore,
    local: PeerIdentity,
    expected: &Expected<'_>,
) -> Result<(), Refusal> {
    if store.marker() != expected.marker
        || !store
            .is_sole_voter()
            .await
            .or_else(|_| refuse("the started store's roster could not be read"))?
    {
        return refuse("the started store is not the candidate alone in the approved epoch");
    }
    let trust = store.applied_trust();
    {
        let trust = trust.borrow();
        if trust.pending_learner.is_some()
            || trust.issuers.len() != 1
            || !trust
                .issuers
                .get(&local.node_id)
                .is_some_and(|(identity, ca)| *identity == local && *ca == expected.ca)
        {
            return refuse("the started store's trust is not the candidate's carried CA alone");
        }
    }
    let (key, (floor, cutoff, watermark), pin) = store
        .database
        .run(|handle| {
            let db = &handle.connection;
            let renewal = raft_state::<serde_json::Value>(db, "renewal")?.unwrap_or_default();
            Ok((
                local_public_key(db)?,
                origin_bound_cutoff(db)?,
                renewal["pinned"].clone(),
            ))
        })
        .await
        .or_else(|_| refuse("the started store's persisted state could not be read"))?;
    if key.as_ref() != Some(&expected.source.key) {
        return refuse("the started store does not carry the frozen recovery key");
    }
    if pin != expected.source.frozen.renewal_pin {
        return refuse("the started store changed its inherited renewal roster pin");
    }
    if serde_json::to_value(floor).ok().as_ref() != Some(&expected.source.frozen.renewal_floor)
        || cutoff.is_some()
        || watermark.is_some()
    {
        return refuse("the started store did not keep the floor without old clock samples");
    }
    if let Some(held) = expected.held {
        held_grant::check_started(store, expected.marker, expected.epoch, held).await?;
    }
    Ok(())
}

/// What the published store must show, from the derived cut and the
/// confirmed receipt rather than from the store itself.
struct Expected<'a> {
    /// The candidate's marker in the next epoch.
    marker: StoreMarker,
    /// The old epoch.
    epoch: u64,
    receipt: &'a PublishReceipt,
    /// The candidate's member of the frozen roster, as JSON.
    member: serde_json::Value,
    /// The candidate's enrolled incarnation from that same roster.
    incarnation: u64,
    /// The control CA that member carries.
    ca: canaveral_domain::PublicControlCa,
    lost: &'a BTreeSet<Uuid>,
    /// The selected source's checked state.
    source: &'a Inspection,
    /// In the `held-grant` stage only: the selected source's keyed renewal
    /// confirmations, which the publication must carry unchanged.
    held: Option<&'a held_grant::HeldGrants>,
}

impl<'a> Expected<'a> {
    fn of(cut: &'a Cut, candidate: usize, receipt: &'a PublishReceipt) -> Result<Self, Refusal> {
        let source = &cut.survivors[cut.selected].inspection;
        let local = cut.survivors[candidate].copy.marker;
        let marker = StoreMarker {
            epoch: cut.epoch + 1,
            ..local
        };
        if receipt.marker != marker {
            return refuse("the publication receipt names another marker");
        }
        let Some(member) = source.membership.get_node(&local.node_id) else {
            return refuse("the frozen roster does not name the candidate");
        };
        let Some(ca) = member.ca.clone() else {
            return refuse("the frozen roster carries no control CA for the candidate");
        };
        Ok(Self {
            marker,
            epoch: cut.epoch,
            receipt,
            member: serde_json::to_value(member).unwrap(),
            incarnation: member.incarnation(),
            ca,
            lost: &cut.lost,
            source,
            held: None,
        })
    }

    /// Expect `held` carried unchanged instead of no renewal confirmation.
    fn holding(self, held: Option<&'a held_grant::HeldGrants>) -> Self {
        Self { held, ..self }
    }
}

/// The read-back's sanitised counters. Every other property it checks is
/// a refusal when it does not hold, so a reported read-back is a pass.
#[derive(Debug, Default)]
struct Shown {
    voters: usize,
    learners: usize,
    epoch_step: u64,
    lost_revocations: usize,
    lost_already_revoked: usize,
    lost_without_row: usize,
    retained_renewals: usize,
    renewal_floor: bool,
    copied_renewal_samples: usize,
    dispatch_inherited: bool,
    /// In the `held-grant` stage: the keyed confirmations carried unchanged.
    carried_confirmations: Option<usize>,
}

impl Shown {
    fn describe(&self, report: &mut Report) {
        report.put("readback", "verified");
        report.put("readback_voters", self.voters);
        report.put("readback_learners", self.learners);
        report.put("readback_epoch_step", self.epoch_step);
        report.put("readback_candidate_ca_carried", true);
        report.put("readback_recovery_key_carried", true);
        report.put("readback_lost_revocations", self.lost_revocations);
        report.put("readback_lost_already_revoked", self.lost_already_revoked);
        report.put("readback_lost_without_row", self.lost_without_row);
        report.put("readback_retained_renewals", self.retained_renewals);
        report.put(
            "readback_renewal_floor",
            if self.renewal_floor {
                "carried"
            } else {
                "absent"
            },
        );
        report.put(
            "readback_dispatch",
            if self.dispatch_inherited {
                "inherited"
            } else {
                "absent"
            },
        );
        // Each of these is a refusal when it is not zero.
        report.put("readback_new_epoch_dispatch", 0);
        report.put("readback_new_epoch_claims", 0);
        match self.carried_confirmations {
            None => report.put("readback_active_holds", 0),
            // Carried old-epoch confirmations are counted apart from any
            // other hold and from authority of the new epoch.
            Some(carried) => {
                report.put("readback_other_active_holds", 0);
                report.put("readback_carried_confirmations", carried);
                report.put("readback_carried_confirmations_unchanged", true);
                report.put("readback_new_epoch_confirmations", 0);
            }
        }
    }
}

/// Read the published store back, read-only and without starting it, and
/// check the approved recovery against the selected image. Require the candidate alone
/// on the next epoch, its marker, CA and the carried recovery key, the
/// lost voters' mesh keys revoked at the publication entry, no hold and
/// no dispatch authority of the new epoch, and the retained renewal
/// history, renewal floor and initial dispatch capability carried
/// unchanged and still valid there.
fn read_back(target: &Path, expected: &Expected<'_>) -> Result<Shown, Refusal> {
    use std::fmt::Write as _;
    let mut uri = String::from("file:");
    for byte in target.as_os_str().as_encoded_bytes() {
        write!(uri, "%{byte:02X}").unwrap();
    }
    uri.push_str("?immutable=1");
    let db = Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .or_else(|_| refuse("the published store could not be opened read-only"))?;
    read_published(&db, expected).or_else(|_| refuse("the published store could not be read"))?
}

fn read_published(db: &Connection, e: &Expected<'_>) -> StorageResult<Result<Shown, Refusal>> {
    let refused = |reason: &str| Ok(Err(Refusal(reason.into())));
    let marker = e.marker;
    let source = e.source;
    let at = e.receipt.membership;

    // Identity, formats and installation: the candidate on the next epoch.
    let version: u32 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(sql_error)?;
    let (installation, node, epoch, raft_format, replicated, pending): (
        Vec<u8>,
        Vec<u8>,
        i64,
        u32,
        bool,
        bool,
    ) = db
        .query_row(
            "SELECT installation_id, node_id, epoch, raft_format, replicated, bootstrap_pending
             FROM identity WHERE singleton = 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .map_err(sql_error)?;
    let rows = crate::records::Rows::new(db, None);
    if version != crate::format::SCHEMA_VERSION
        || raft_format != crate::format::RAFT_FORMAT
        || installation != marker.installation_id.as_bytes()
        || node != marker.node_id.as_bytes()
        || u64::try_from(epoch).ok() != Some(marker.epoch)
        || marker.epoch != e.epoch + 1
        || !replicated
        || pending
        || canaveral_domain::persistence::installation_epoch(&rows)? != marker.epoch
        || canaveral_domain::persistence::installation_row(&rows)?
            .is_none_or(|row| row.id != marker.installation_id)
    {
        return refused("the published store is not the candidate's store of the next epoch");
    }

    // No recovery state or old snapshot survives into the new epoch.
    if has_surrendered(db)?
        || [
            "recovery_approval",
            "recovery_approval_refusal",
            "recovery_seed_chunks",
        ]
        .into_iter()
        .chain(["snapshot_chunks"])
        .map(|table| count(db, &format!("SELECT count(*) FROM {table}")))
        .sum::<StorageResult<u64>>()?
            != 0
        || raft_state::<serde_json::Value>(db, crate::recovery::seed::SEED)?.is_some()
        || raft_state::<serde_json::Value>(db, snapshot::SNAPSHOT_META)?.is_some()
    {
        return refused("the published store still holds recovery state or the old snapshot");
    }
    if raft_state::<PublishReceipt>(db, crate::recovery::publish::PUBLICATION)?.as_ref()
        != Some(e.receipt)
    {
        return refused("the published store records another publication");
    }

    // Never started: one log entry, the sole-voter membership, applied, in
    // a fresh term the candidate leads.
    let applied = raft::last_applied(db)?;
    let tail = raft::durable_tail(db)?;
    let vote: Option<raft::Vote> = raft_state(db, raft::VOTE)?;
    let Some(applied) = applied.filter(|id| {
        LogPosition::from_log_id(id) == at
            && tail.as_ref() == Some(id)
            && id.committed_leader_id().term > source.tail.committed_leader_id().term
            && id.index == source.tail.index + 1
    }) else {
        return refused("the published store is not exactly the publication entry");
    };
    if vote != Some(raft::Vote::new_committed(at.term, marker.node_id))
        || count(db, "SELECT count(*) FROM raft_log")? != 1
        || raft_state::<LogId>(db, raft::PURGED)? != Some(source.tail)
    {
        return refused("the published store is not exactly the publication entry");
    }

    // The candidate alone, carrying its frozen member and CA.
    let Some(membership) = raft_state::<Membership>(db, raft::MEMBERSHIP)? else {
        return refused("the published store has no roster");
    };
    let sole = BTreeSet::from([marker.node_id]);
    let learners = membership.membership().non_write_voter_ids().count();
    if membership.log_id().as_ref() != Some(&applied)
        || membership.get_joint_config().as_slice() != std::slice::from_ref(&sole)
        || learners != 0
        || membership.nodes().count() != 1
        || membership
            .get_node(&marker.node_id)
            .map(|member| serde_json::to_value(member).unwrap())
            != Some(e.member.clone())
    {
        return refused("the published roster is not the candidate alone at the publication entry");
    }
    let trust = crate::replication::applied_trust(db, marker)?;
    let identity = match trust.issuers.get(&marker.node_id) {
        Some((identity, ca)) if trust.issuers.len() == 1 && *ca == e.ca => *identity,
        _ => return refused("the published trust is not the candidate's carried CA alone"),
    };
    if trust.pending_learner.is_some()
        || identity.installation_id != marker.installation_id
        || identity.epoch != marker.epoch
    {
        return refused("the published trust is not the candidate's carried CA alone");
    }
    let mut published_keys = BTreeMap::new();
    let mut after = None;
    loop {
        let page = rows.objects(canaveral_domain::Collection::Nodes, after, 128)?;
        let Some((last, _)) = page.last() else {
            break;
        };
        after = Some(last.id);
        for (_, record) in page {
            if let Record::Resource(canaveral_domain::Resource::Node(node)) = record {
                let grants = node.cluster.roles.control || node.cluster.control_ca.is_some();
                if node.id == marker.node_id {
                    if !node.cluster.roles.control
                        || node.cluster.control_ca.as_ref() != Some(&e.ca)
                        || node.cluster.incarnation != identity.incarnation
                    {
                        return refused(
                            "the candidate's published node row does not carry its control role and CA",
                        );
                    }
                } else if grants {
                    return refused(
                        "a node other than the candidate keeps control authority in the published store",
                    );
                }
                published_keys.insert(
                    node.id,
                    (
                        node.cluster.incarnation,
                        node.cluster.identity.mesh_public_key.clone(),
                    ),
                );
            }
        }
    }

    // The carried recovery key, applied and mirrored.
    let key = &source.key;
    if recovery_key(&rows)?
        .is_none_or(|record| record.public_key != key.public_key || record.revision != key.revision)
        || local_public_key(db)?.as_ref() != Some(key)
    {
        return refused("the published store does not carry the frozen recovery key");
    }

    // Each lost voter's mesh key revoked at the publication entry, in node
    // ID order; every frozen revocation and read-back kept as it was, and
    // every other node's mesh authority unchanged.
    let before = &source.frozen.mesh_fences;
    let fences = canaveral_domain::persistence::mesh_fences(&rows)?;
    let mut expected_new = Vec::new();
    let (mut already, mut without_row) = (0, 0);
    for id in e.lost {
        let Some((incarnation, public_key)) = source.frozen.node_keys.get(id) else {
            without_row += 1;
            continue;
        };
        if published_keys.get(id) != Some(&(*incarnation, public_key.clone())) {
            return refused("a lost voter's published node row changed its mesh identity");
        }
        let target = canaveral_domain::NodeActor {
            node_id: *id,
            incarnation: *incarnation,
        };
        match before
            .revocations
            .values()
            .find(|fence| fence.target == target)
        {
            Some(fence) if fence.public_key == *public_key => already += 1,
            Some(_) => return refused("a lost voter's frozen revocation names another key"),
            None => expected_new.push(canaveral_domain::MeshRevocation {
                target,
                public_key: public_key.clone(),
                cleaned: None,
                recovery_incarnation: None,
            }),
        }
    }
    let (new, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = fences
        .revocations
        .clone()
        .into_iter()
        .partition(|(revision, _)| revision.index == at.index);
    let slots: Vec<_> = new.keys().map(|revision| revision.slot).collect();
    if !fences.valid()
        || kept != before.revocations
        || fences.read_back != before.read_back
        || new.into_values().collect::<Vec<_>>() != expected_new
        || slots != (0..expected_new.len() as u32).collect::<Vec<_>>()
    {
        return refused(
            "the published store does not revoke exactly the lost voters' mesh keys at the publication entry",
        );
    }
    // Compare the entire set before evaluating access. Testing both fences
    // against only the published rows misses deletions and key changes.
    if published_keys != source.frozen.node_keys {
        return refused("the published node identities differ from the selected survivor");
    }
    if published_keys
        .iter()
        .filter(|(id, _)| !e.lost.contains(id))
        .any(|(id, (incarnation, key))| {
            let actor = canaveral_domain::NodeActor {
                node_id: *id,
                incarnation: *incarnation,
            };
            before.allows(actor, key) != fences.allows(actor, key)
        })
    {
        return refused("the published store changed an unlisted node's mesh authority");
    }

    // The control state: no change in flight, the epoch's one recovery
    // base, no hold, the initial dispatch capability exactly as inherited
    // and none issued for the new epoch, and valid in a snapshot there.
    let control = crate::replication::control_state(db)?;
    let state = serde_json::to_value(&control).map_err(|_| StoreError::Corrupt)?;
    if !state["pending"].is_null()
        || state["seal_required"].as_bool().unwrap_or(false)
        || crate::replication::pending(db)?.is_some()
        || control.recovery_bases != [at]
    {
        return refused("the published control state is not the new epoch's alone");
    }
    if !state["recovery_dispatch"].is_null() {
        return refused("the published store issued dispatch authority of the new epoch");
    }
    let dispatch = &state["vm_dispatch"];
    if *dispatch != source.frozen.vm_dispatch
        || dispatch["peers"].as_object().is_some_and(|peers| {
            peers
                .values()
                .any(|peer| peer["epoch"].as_u64() != Some(e.epoch))
        })
    {
        return refused(
            "the published store does not carry the inherited dispatch capability unchanged",
        );
    }
    let active_holds = u64::from(control.maintenance_offer.is_some())
        + control.prior_maintenance_offers.len() as u64
        + control.maintenance_activations.len() as u64
        // Only the `held-grant` stage expects confirmations, checked below.
        + match e.held {
            None => count(db, "SELECT count(*) FROM renewal_confirmations")?,
            Some(_) => 0,
        }
        + count(db, "SELECT count(*) FROM loss_pins")?
        + raft_state::<serde_json::Value>(db, "promise_reservations")?.map_or(0, |journal| {
            journal["reservations"]
                .as_array()
                .map_or(1, |reservations| reservations.len() as u64)
        });
    if active_holds != 0 {
        return refused("the published store holds an active hold");
    }
    if let Some(held) = e.held {
        if let Err(refusal) = held_grant::carried(db, marker, e.epoch, held)? {
            return Ok(Err(refusal));
        }
    }
    if !control.valid_snapshot(marker, applied, &membership) {
        return refused("the published control state would not be valid in a snapshot");
    }

    // The retained renewal history and floor, carried unchanged, every
    // grant still a claim of the old epoch only, and valid and restorable
    // in the new epoch.
    let history = raft_state::<serde_json::Value>(db, "renewal_history")?.unwrap_or_default();
    if history != source.frozen.renewal_history {
        return refused(
            "the published store does not carry the retained renewal history unchanged",
        );
    }
    let grants = history.as_array().map_or(&[][..], Vec::as_slice);
    if grants
        .iter()
        .any(|grant| grant["authority"]["leader"]["epoch"].as_u64() != Some(e.epoch))
    {
        return refused("a retained renewal claims an epoch other than the old one");
    }
    let renewals = crate::replication::renewal::history(db)?;
    if !renewals.valid(marker, control.epochs(), applied)
        || !crate::replication::renewal::restorable(db, &renewals)?
    {
        return refused("the retained renewal history is not valid in the new epoch");
    }
    let renewal = raft_state::<serde_json::Value>(db, "renewal")?.unwrap_or_default();
    if renewal["floor"] != source.frozen.renewal_floor {
        return refused("the published store does not carry the renewal floor unchanged");
    }
    if renewal["pinned"] != source.frozen.renewal_pin {
        return refused("the published store does not carry the renewal roster pin unchanged");
    }

    Ok(Ok(Shown {
        voters: sole.len(),
        learners,
        epoch_step: marker.epoch - e.epoch,
        lost_revocations: expected_new.len(),
        lost_already_revoked: already,
        lost_without_row: without_row,
        retained_renewals: grants.len(),
        renewal_floor: !renewal["floor"].is_null(),
        copied_renewal_samples: ["cutoff", "pending_watermark"]
            .into_iter()
            .filter(|field| !renewal[*field].is_null())
            .count(),
        dispatch_inherited: !dispatch.is_null(),
        carried_confirmations: e.held.map(|held| held.grants.len()),
    }))
}

// ---------------------------------------------------------------------------
// Regular tests on private fixture stores in a private temporary root.

/// The CLI's manifest, as `recovery_approval.rs` parses it.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CliManifest {
    installation_id: Uuid,
    epoch: u64,
    candidate: Uuid,
    activation: CliPosition,
    voters: BTreeSet<Uuid>,
    lost: BTreeSet<Uuid>,
    #[serde(default)]
    lost_hosts: BTreeSet<Uuid>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CliPosition {
    term: u64,
    leader: Uuid,
    index: u64,
}

/// Sign a manifest the way `canaveral recovery-key approve` does, and write
/// the approval in its output format.
fn sign_manifest(manifest: &Path) -> Vec<u8> {
    let manifest: CliManifest = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let approval = RecoveryApproval {
        installation_id: manifest.installation_id,
        epoch: manifest.epoch,
        new_epoch: manifest.epoch + 1,
        candidate: manifest.candidate,
        activation: RecoveryLogPosition {
            term: manifest.activation.term,
            leader: manifest.activation.leader,
            index: manifest.activation.index,
        },
        voters: manifest.voters,
        lost: manifest.lost,
        lost_hosts: manifest.lost_hosts,
        created_at: NOW - 10,
        expires_at: NOW + 600,
        nonce: Uuid::new_v4(),
    };
    let signature = ed25519_dalek::Signer::sign(
        &operator_key(),
        &canaveral_domain::approval_message(&approval),
    )
    .to_bytes();
    serde_json::to_vec_pretty(&serde_json::json!({
        "approval": approval,
        "signature": URL_SAFE_NO_PAD.encode(signature),
    }))
    .unwrap()
}

/// Freeze `survivors` on one trusted roster of `voters` voters activated at
/// `activation`: every voter holds a CA its node row carries, host 7 has no
/// control role, and the recovery key is applied as well as mirrored.
fn plant_roster(survivors: &[&Survivor], voters: u128, activation: LogId) {
    let ids: BTreeSet<_> = (1..=voters).map(Uuid::from_u128).collect();
    let cas: BTreeMap<_, _> = ids.iter().map(|id| (*id, control_ca())).collect();
    let members: BTreeMap<_, _> = ids
        .iter()
        .map(|id| {
            let mut member = raft::Member::new(*id);
            member.ca = Some(cas[id].clone());
            (*id, member)
        })
        .collect();
    let roster = Membership::new(
        Some(activation),
        raft::Voters::new(vec![ids.clone()], members).unwrap(),
    );
    for survivor in survivors {
        let template = nodes(&survivor.path)
            .remove(&survivor.local.node_id)
            .unwrap();
        assert_eq!(template.cluster.incarnation, 1);
        let db = survivor.db();
        save_raft_state(&db, raft::MEMBERSHIP, &roster).unwrap();
        let mut rows = crate::records::Rows::new(&db, None);
        for node in (1..=voters).chain([7]) {
            let id = Uuid::from_u128(node);
            let mut row = template.clone();
            row.id = id;
            row.name = format!("Node {node}");
            row.cluster.roles.control = node <= voters;
            row.cluster.control_ca = cas.get(&id).cloned();
            row.cluster.identity.mesh_public_key = format!("mesh-key-{node}");
            rows.put(node_key(id), Record::Resource(Resource::Node(row)))
                .unwrap();
        }
        rows.put(
            RecordKey::RecoveryKey,
            Record::RecoveryKey(Box::new(canaveral_domain::RecoveryKey {
                public_key: operator_key().verifying_key().to_bytes(),
                revision: 1,
                registered_at: 1_000,
                used_nonces: BTreeSet::new(),
            })),
        )
        .unwrap();
    }
}

/// A private stand-in for the OS temporary directory, holding the input
/// directory with the survivors' stores, identities, marker and digests.
struct Root {
    directory: tempfile::TempDir,
}

impl Root {
    fn new(survivors: &[&Survivor]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join(INPUT);
        fs::DirBuilder::new().mode(0o700).create(&input).unwrap();
        let root = Self { directory };
        root.write(MARKER, MARKER_TEXT.as_bytes());
        for (index, survivor) in survivors.iter().enumerate() {
            let [identity, store] = survivor_files(index);
            // Daemon identity.json is a ReplicaMarker, not a bare StoreMarker.
            let mut replica = serde_json::to_value(survivor.local).unwrap();
            replica["replicated"] = true.into();
            root.write(&identity, &serde_json::to_vec(&replica).unwrap());
            root.write(&store, &frozen_bytes(survivor));
        }
        root
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn input(&self) -> PathBuf {
        self.path().join(INPUT)
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        let path = self.input().join(name);
        let _ = fs::remove_file(&path);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    /// Rewrite SHA256SUMS for every other file and return its digest.
    fn seal(&self) -> String {
        let mut sums = String::new();
        let mut names: Vec<_> = fs::read_dir(self.input())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != SUMS)
            .collect();
        names.sort();
        for name in names {
            let digest = Sha256::digest(fs::read(self.input().join(&name)).unwrap());
            sums.push_str(&format!("{}  {name}\n", hex(&digest)));
        }
        self.write(SUMS, sums.as_bytes());
        hex(&Sha256::digest(sums.as_bytes()))
    }

    /// The bytes and identity of every input, to show nothing changed them.
    fn snapshot(&self) -> BTreeMap<String, (Vec<u8>, u64, u32)> {
        fs::read_dir(self.input())
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let metadata = entry.path().symlink_metadata().unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    (
                        fs::read(entry.path()).unwrap(),
                        metadata.ino(),
                        metadata.mode(),
                    ),
                )
            })
            .collect()
    }

    /// Only the input directory and, after `derive`, the manifests remain.
    fn assert_clean(&self) {
        let names = entries(self.path());
        assert!(
            names.iter().all(|name| name == INPUT || name == OUTPUT),
            "work directories outlived the invocation: {names:?}"
        );
    }

    async fn run(&self, stage: Stage, digest: &str) -> Result<Report, Refusal> {
        let before = self.snapshot();
        let result = run_with_commands(
            self.path(),
            stage,
            digest,
            NOW,
            ReturnCommands::WithFixtureOperator,
        )
        .await;
        assert_eq!(self.snapshot(), before, "an invocation changed an input");
        self.assert_clean();
        result
    }

    /// Derive, sign every manifest as the CLI does and place the approvals.
    async fn derive_and_sign(&self, survivors: usize) -> (Report, String) {
        let digest = self.seal();
        let derived = self.run(Stage::Derive, &digest).await.unwrap();
        let manifests = self.path().join(OUTPUT);
        assert_eq!(
            fs::symlink_metadata(&manifests).unwrap().mode() & 0o777,
            0o700
        );
        for index in 0..survivors {
            let manifest = manifests.join(format!("manifest-{index}.json"));
            assert_eq!(fs::metadata(&manifest).unwrap().mode() & 0o777, 0o600);
            self.write(&approval_file(index), &sign_manifest(&manifest));
        }
        (derived, self.seal())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

const FENCED_COUNTERS: [&str; 3] = [
    "fenced_open_refusals",
    "fenced_vote_refusals",
    "fenced_append_refusals",
];

#[tokio::test]
async fn the_driver_takes_two_of_four_through_conversion_and_publication_on_copies() {
    let candidate = Survivor::with_snapshot(CANDIDATE, false).await;
    let source = Survivor::with_snapshot(SOURCE, true).await;
    let activation = candidate.membership().log_id().unwrap();
    plant_roster(&[&candidate, &source], 4, activation);
    let originals = [frozen_bytes(&candidate), frozen_bytes(&source)];
    let root = Root::new(&[&candidate, &source]);

    let (derived, digest) = root.derive_and_sign(2).await;
    assert_eq!(derived.get("survivors"), Some("2"));
    assert_eq!(derived.get("lost_voters"), Some("2"));
    assert_eq!(derived.get("manifests_written"), Some("2"));
    assert_eq!(derived.get("survivor_1_snapshot_base"), Some("true"));
    assert_eq!(derived.get("survivor_0_trusted_voters"), Some("4"));
    assert_eq!(derived.get("survivor_0_mismatched_roster_rows"), Some("0"));
    assert_eq!(derived.get("survivor_0_host_only_nodes"), Some("1"));
    // A second derive refuses: the manifests are never overwritten.
    assert_eq!(
        root.run(Stage::Derive, &digest).await.err(),
        Some(Refusal(
            "the manifest directory already exists or cannot be created".into()
        ))
    );

    let taken = root.run(Stage::Intake, &digest).await.unwrap();
    assert_eq!(taken.get("intake_candidate"), Some("0"));
    assert_eq!(taken.get("conversion"), Some("converted"));
    assert_eq!(taken.get("own_approval_after_conversion"), Some("replayed"));
    assert_eq!(taken.get("recorded_refusals"), Some("1"));
    assert_eq!(taken.get("receipts_collected"), Some("2"));
    assert_eq!(taken.get("old_epoch_refusals"), Some("2"));
    assert_eq!(taken.get("seed"), None);

    // Each invocation starts again from fresh copies of the same inputs.
    let published = root.run(Stage::Publish, &digest).await.unwrap();
    assert_eq!(derived.get("selected_source"), Some("1"));
    assert_eq!(published.get("intake_selected_source"), Some("1"));
    assert_eq!(published.get("seed"), Some("journaled"));
    assert_eq!(published.get("publish"), Some("published"));
    assert_eq!(published.get("published_epoch_step"), Some("1"));
    assert_eq!(published.get("sole_voter"), Some("0"));
    assert_eq!(published.get("readback"), Some("verified"));
    assert_eq!(published.get("readback_voters"), Some("1"));
    assert_eq!(published.get("readback_lost_revocations"), Some("2"));
    assert_eq!(published.get("readback_retained_renewals"), Some("0"));
    assert_eq!(published.get("readback_renewal_floor"), Some("absent"));
    assert_eq!(published.get("readback_dispatch"), Some("absent"));
    assert_eq!(published.get("inputs_unchanged"), Some("true"));

    assert_eq!(published.get("fenced_open_refusals"), None);
    let restarted = root.run(Stage::Restart, &digest).await.unwrap();
    assert_eq!(restarted.get("restart"), Some("verified"));
    for field in FENCED_COUNTERS {
        assert_eq!(restarted.get(field), Some("2"), "{field}");
    }

    // The fixture stores the inputs were copied from are untouched too.
    assert_eq!([frozen_bytes(&candidate), frozen_bytes(&source)], originals);
    // Nothing printed identifies a node or carries key material.
    let printed = format!("{:?}", published.0);
    for id in [
        candidate.local.node_id,
        source.local.node_id,
        candidate.local.installation_id,
    ] {
        assert!(!printed.contains(&id.to_string()));
    }
}

#[tokio::test]
async fn the_driver_converges_competing_approvals_and_only_starts_the_winner() {
    let candidate = Survivor::with_snapshot(CANDIDATE, false).await;
    let source = Survivor::with_snapshot(SOURCE, true).await;
    let activation = candidate.membership().log_id().unwrap();
    plant_roster(&[&candidate, &source], 4, activation);
    let originals = [frozen_bytes(&candidate), frozen_bytes(&source)];
    // The higher-ID survivor appears first and supplies the selected log.
    let root = Root::new(&[&source, &candidate]);
    let (_, digest) = root.derive_and_sign(2).await;

    let competed = root.run(Stage::Compete, &digest).await.unwrap();
    assert_eq!(competed.get("stage"), Some("compete"));
    assert_eq!(competed.get("competing_self_pledges"), Some("2"));
    assert_eq!(competed.get("competing_incomplete_sets"), Some("2"));
    assert_eq!(competed.get("competing_higher_claim"), Some("refused"));
    assert_eq!(competed.get("competing_loser_publish"), Some("refused"));
    assert_eq!(competed.get("conversion"), Some("converted"));
    assert_eq!(
        competed.get("own_approval_after_conversion"),
        Some("replayed")
    );
    assert_eq!(competed.get("intake_candidate"), Some("1"));
    assert_eq!(competed.get("intake_selected_source"), Some("0"));
    assert_eq!(competed.get("receipts_collected"), Some("2"));
    assert_eq!(competed.get("old_epoch_refusals"), Some("2"));
    assert_eq!(competed.get("publish"), Some("published"));
    assert_eq!(competed.get("sole_voter"), Some("1"));
    assert_eq!(competed.get("readback"), Some("verified"));
    assert_eq!(competed.get("first_start"), Some("verified"));
    assert_eq!(competed.get("restart"), Some("verified"));
    assert_eq!(competed.get("inputs_unchanged"), Some("true"));
    for field in FENCED_COUNTERS {
        assert_eq!(competed.get(field), Some("2"), "{field}");
    }
    assert_eq!([frozen_bytes(&candidate), frozen_bytes(&source)], originals);

    // Competition still runs when the selected log has a replay tail.
    source.extend(source.applied().committed_leader_id().term + 1);
    let root = Root::new(&[&source, &candidate]);
    let (_, digest) = root.derive_and_sign(2).await;
    let stopped = root.run(Stage::Compete, &digest).await.unwrap();
    assert_eq!(stopped.get("competing_loser_publish"), Some("refused"));
    assert_eq!(stopped.get("receipts_collected"), Some("2"));
    assert_eq!(stopped.get("seed"), Some("skipped:replay-tail-not-empty"));
    assert_eq!(stopped.get("publish"), Some("skipped"));
    assert_eq!(stopped.get("readback"), None);
    assert_eq!(stopped.get("first_start"), None);
    assert_eq!(stopped.get("restart"), Some("skipped:publication-skipped"));
    for field in FENCED_COUNTERS {
        assert_eq!(stopped.get(field), None, "{field}");
    }
}

#[tokio::test]
async fn the_driver_replays_a_conversion_whose_process_died_before_the_receipt_was_recorded() {
    let candidate = Survivor::with_snapshot(CANDIDATE, false).await;
    let source = Survivor::with_snapshot(SOURCE, true).await;
    let activation = candidate.membership().log_id().unwrap();
    plant_roster(&[&candidate, &source], 4, activation);
    let originals = [frozen_bytes(&candidate), frozen_bytes(&source)];
    // The higher-ID survivor appears first and supplies the selected log.
    let root = Root::new(&[&source, &candidate]);
    let (_, digest) = root.derive_and_sign(2).await;

    let crashed = root.run(Stage::Crash, &digest).await.unwrap();
    for (field, value) in [
        ("stage", "crash"),
        ("competing_self_pledges", "2"),
        ("competing_incomplete_sets", "2"),
        ("competing_higher_claim", "refused"),
        ("crash_child_deaths", "1"),
        ("crash_conversion_durable", "1"),
        ("crash_blocked_publications", "2"),
        ("crash_replay_identical", "1"),
        ("conversion", "converted"),
        ("competing_loser_publish", "refused"),
        ("receipts_collected", "2"),
        ("old_epoch_refusals", "2"),
        ("intake_candidate", "1"),
        ("intake_selected_source", "0"),
        ("publish", "published"),
        ("sole_voter", "1"),
        ("readback", "verified"),
        ("first_start", "verified"),
        ("restart", "verified"),
        ("crash_winner_restart", "verified"),
        ("fenced_open_refusals", "2"),
        ("fenced_vote_refusals", "2"),
        ("fenced_append_refusals", "2"),
        ("inputs_unchanged", "true"),
    ] {
        assert_eq!(crashed.get(field), Some(value), "{field}");
    }
    assert_eq!([frozen_bytes(&candidate), frozen_bytes(&source)], originals);
    // Nothing printed identifies a node or carries an approval.
    let printed = format!("{:?}", crashed.0);
    let signed = fs::read(root.input().join(approval_file(0))).unwrap();
    let signed: SignedRecoveryApproval = serde_json::from_slice(&signed).unwrap();
    for secret in [
        candidate.local.node_id.to_string(),
        source.local.node_id.to_string(),
        candidate.local.installation_id.to_string(),
        signed.approval.nonce.to_string(),
        serde_json::to_value(&signed).unwrap()["signature"]
            .as_str()
            .unwrap()
            .to_owned(),
    ] {
        assert!(!printed.contains(&secret));
    }

    // The process death and replay also happen when publication is skipped.
    source.extend(source.applied().committed_leader_id().term + 1);
    let root = Root::new(&[&source, &candidate]);
    let (_, digest) = root.derive_and_sign(2).await;
    let stopped = root.run(Stage::Crash, &digest).await.unwrap();
    assert_eq!(stopped.get("crash_child_deaths"), Some("1"));
    assert_eq!(stopped.get("crash_replay_identical"), Some("1"));
    assert_eq!(stopped.get("seed"), Some("skipped:replay-tail-not-empty"));
    assert_eq!(stopped.get("publish"), Some("skipped"));
    assert_eq!(stopped.get("restart"), Some("skipped:publication-skipped"));
    assert_eq!(stopped.get("crash_winner_restart"), None);
    for field in FENCED_COUNTERS {
        assert_eq!(stopped.get(field), None, "{field}");
    }
}

#[tokio::test]
async fn the_driver_takes_one_of_two_to_publication_and_stops_before_a_replay_tail() {
    let lone = Survivor::with_snapshot(CANDIDATE, false).await;
    plant_roster(&[&lone], 2, lone.membership().log_id().unwrap());
    let root = Root::new(&[&lone]);
    let (derived, digest) = root.derive_and_sign(1).await;
    assert_eq!(derived.get("lost_voters"), Some("1"));
    assert_eq!(derived.get("survivor_0_tail_applied"), Some("true"));
    assert_eq!(
        root.run(Stage::Compete, &digest).await.err(),
        Some(Refusal("compete requires two survivors of four".into()))
    );
    assert_eq!(
        root.run(Stage::Crash, &digest).await.err(),
        Some(Refusal("crash requires two survivors of four".into()))
    );
    let published = root.run(Stage::Publish, &digest).await.unwrap();
    assert_eq!(published.get("conversion"), None);
    assert_eq!(published.get("receipts_collected"), Some("1"));
    assert_eq!(published.get("old_epoch_refusals"), Some("1"));
    assert_eq!(published.get("publish"), Some("published"));
    assert_eq!(published.get("readback"), Some("verified"));
    assert_eq!(published.get("readback_lost_revocations"), Some("1"));
    assert_eq!(published.get("readback_dispatch"), Some("absent"));

    // An unapplied entry in the selected log: intake runs, seeding does not.
    let tailed = Survivor::with_snapshot(CANDIDATE, false).await;
    plant_roster(&[&tailed], 2, tailed.membership().log_id().unwrap());
    tailed.extend(tailed.applied().committed_leader_id().term + 1);
    let root = Root::new(&[&tailed]);
    let (derived, digest) = root.derive_and_sign(1).await;
    assert_eq!(derived.get("survivor_0_unapplied_entries"), Some("1"));
    let stopped = root.run(Stage::Publish, &digest).await.unwrap();
    assert_eq!(stopped.get("receipts_collected"), Some("1"));
    assert_eq!(stopped.get("seed"), Some("skipped:replay-tail-not-empty"));
    assert_eq!(stopped.get("publish"), Some("skipped"));
    assert_eq!(stopped.get("readback"), None);
    let stopped = root.run(Stage::Restart, &digest).await.unwrap();
    assert_eq!(stopped.get("seed"), Some("skipped:replay-tail-not-empty"));
    assert_eq!(stopped.get("publish"), Some("skipped"));
    assert_eq!(stopped.get("restart"), Some("skipped:publication-skipped"));
    assert_eq!(stopped.get("readback"), None);
    assert_eq!(stopped.get("first_start"), None);
}

#[tokio::test]
async fn the_driver_stops_after_intake_when_the_applied_image_has_maintenance_holds() {
    let lone = Survivor::with_snapshot(CANDIDATE, false).await;
    let activation = lone.membership().log_id().unwrap();
    plant_roster(&[&lone], 2, activation);
    let intent = intent(2, [2], activation);
    plant_holds(&lone, &intent, |_, _| {});
    // The held entries are applied. A nonempty tail would otherwise mask
    // a driver that silently overlooked an offer or its activation.
    let db = lone.db();
    let tail = raft::durable_tail(&db).unwrap().unwrap();
    save_raft_state(&db, raft::APPLIED, &tail).unwrap();
    drop(db);
    let root = Root::new(&[&lone]);
    let (derived, digest) = root.derive_and_sign(1).await;
    assert_eq!(derived.get("survivor_0_tail_applied"), Some("true"));
    assert_eq!(derived.get("survivor_0_retained_renewals"), Some("1"));
    assert_eq!(derived.get("survivor_0_renewal_confirmations"), Some("0"));
    assert_eq!(derived.get("survivor_0_dispatch_recorded"), Some("true"));
    assert_eq!(derived.get("survivor_0_maintenance_offers"), Some("2"));
    assert_eq!(derived.get("survivor_0_maintenance_activations"), Some("1"));
    let stopped = root.run(Stage::Publish, &digest).await.unwrap();
    assert_eq!(stopped.get("receipts_collected"), Some("1"));
    assert_eq!(stopped.get("old_epoch_refusals"), Some("1"));
    assert_eq!(stopped.get("seed"), Some("skipped:holds-present"));
    assert_eq!(stopped.get("publish"), Some("skipped"));
    assert_eq!(stopped.get("readback"), None);
    let stopped = root.run(Stage::Restart, &digest).await.unwrap();
    assert_eq!(stopped.get("seed"), Some("skipped:holds-present"));
    assert_eq!(stopped.get("publish"), Some("skipped"));
    assert_eq!(stopped.get("restart"), Some("skipped:publication-skipped"));
    assert_eq!(stopped.get("readback"), None);
    assert_eq!(stopped.get("first_start"), None);
    root.assert_clean();
}

/// A lone survivor of two whose fully applied image keeps a retained
/// renewal grant, the initial dispatch capability and a local renewal
/// floor, but no active hold: the grant has no active confirmation, and no
/// offer or activation remains.
async fn lone_with_retained_history() -> Survivor {
    let lone = Survivor::with_snapshot(CANDIDATE, false).await;
    let activation = lone.membership().log_id().unwrap();
    plant_roster(&[&lone], 2, activation);
    plant_holds(&lone, &intent(2, [2], activation), |control, _| {
        let control = control.as_object_mut().unwrap();
        for hold in [
            "maintenance_offer",
            "prior_maintenance_offers",
            "maintenance_activations",
        ] {
            control.remove(hold);
        }
    });
    let db = lone.db();
    let tail = raft::durable_tail(&db).unwrap().unwrap();
    save_raft_state(&db, raft::APPLIED, &tail).unwrap();
    crate::replication::renewal::save_origin_bound_cutoff(
        &db,
        LogPosition::from_log_id(&tail),
        None,
        None,
    )
    .unwrap();
    drop(db);
    lone
}

#[tokio::test]
async fn the_driver_reads_back_a_publication_that_carries_retained_renewals_and_dispatch() {
    let lone = lone_with_retained_history().await;
    let root = Root::new(&[&lone]);
    let (derived, digest) = root.derive_and_sign(1).await;
    // Retained history, the floor and the dispatch capability are
    // reported beside the holds; none of them is a hold.
    for (field, value) in [
        ("tail_applied", "true"),
        ("retained_renewals", "1"),
        ("renewal_floor", "true"),
        ("dispatch_recorded", "true"),
        ("renewal_confirmations", "0"),
        ("maintenance_offers", "0"),
        ("maintenance_activations", "0"),
        ("loss_pins", "0"),
        ("promise_reservations", "0"),
    ] {
        let key = format!("survivor_0_{field}");
        assert_eq!(derived.get(&key), Some(value), "{field}");
    }
    let published = root.run(Stage::Publish, &digest).await.unwrap();
    assert_eq!(published.get("seed"), Some("journaled"));
    assert_eq!(published.get("publish"), Some("published"));
    for (field, value) in [
        ("readback", "verified"),
        ("readback_voters", "1"),
        ("readback_learners", "0"),
        ("readback_epoch_step", "1"),
        ("readback_candidate_ca_carried", "true"),
        ("readback_recovery_key_carried", "true"),
        ("readback_lost_revocations", "1"),
        ("readback_lost_already_revoked", "0"),
        ("readback_lost_without_row", "0"),
        ("readback_retained_renewals", "1"),
        ("readback_renewal_floor", "carried"),
        ("readback_dispatch", "inherited"),
        ("readback_new_epoch_dispatch", "0"),
        ("readback_new_epoch_claims", "0"),
        ("readback_active_holds", "0"),
    ] {
        assert_eq!(published.get(field), Some(value), "{field}");
    }
    assert_eq!(published.get("inputs_unchanged"), Some("true"));
    root.assert_clean();
    // Nothing printed identifies a node or carries key material.
    let printed = format!("{:?}", published.0);
    for id in [
        lone.local.node_id,
        Uuid::from_u128(2),
        lone.local.installation_id,
    ] {
        assert!(!printed.contains(&id.to_string()));
    }
    assert!(!printed.contains("mesh-key"));
}

#[tokio::test]
async fn the_driver_starts_and_restarts_the_verified_publication() {
    use crate::replication::renewal::{save_origin_bound_cutoff, RenewalInstant};

    let lone = lone_with_retained_history().await;
    let db = lone.db();
    let floor = LogPosition::from_log_id(&raft::last_applied(&db).unwrap().unwrap());
    let copied = RenewalInstant {
        origin: Uuid::from_u128(123),
        elapsed_nanos: 456,
    };
    save_origin_bound_cutoff(&db, floor, Some(copied), None).unwrap();
    drop(db);
    let root = Root::new(&[&lone]);
    let (_, digest) = root.derive_and_sign(1).await;

    let published = root.run(Stage::Publish, &digest).await.unwrap();
    assert_eq!(published.get("readback"), Some("verified"));
    assert_eq!(published.get("first_start"), None);
    assert_eq!(published.get("restart"), None);

    let restarted = root.run(Stage::Restart, &digest).await.unwrap();
    assert_eq!(restarted.get("readback"), Some("verified"));
    assert_eq!(restarted.get("copied_renewal_samples"), Some("1"));
    assert_eq!(restarted.get("first_start"), Some("verified"));
    assert_eq!(restarted.get("restart"), Some("verified"));
    // One of two has no other survivor to fence.
    for field in FENCED_COUNTERS {
        assert_eq!(restarted.get(field), None, "{field}");
    }
    assert_eq!(restarted.get("inputs_unchanged"), Some("true"));
}

/// Take a real durable pin before planting the larger fixture roster.
async fn pin_solo_roster(lone: &Survivor) {
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let mut options = ReplicationOptions::new(
        network
            .attach(PeerIdentity::from_marker(lone.local, 1))
            .unwrap(),
    );
    options.gate = Arc::new(super::super::grant::RenewalGate);
    let store = SqliteStore::open_replicated(&lone.path, lone.local, options)
        .await
        .unwrap();
    let authority = store.leader_command_authority().await.unwrap();
    store
        .pin_renewal_roster(authority.membership)
        .await
        .unwrap();
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_driver_restarts_with_a_durable_renewal_roster_pin() {
    let lone = Survivor::new(CANDIDATE).await;
    pin_solo_roster(&lone).await;
    plant_roster(&[&lone], 2, lone.membership().log_id().unwrap());

    // An ordinary open that opts out of durable admission must still fail.
    let (_work, cut, receipt) = published_copy(&lone).await;
    let target = publication_target(&cut.survivors[0].copy.path).unwrap();
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let transport = network
        .attach(PeerIdentity::from_marker(receipt.marker, 1))
        .unwrap();
    assert!(matches!(
        SqliteStore::open_replicated(&target, receipt.marker, ReplicationOptions::new(transport))
            .await,
        Err(OpenError::Storage(StoreError::Unavailable))
    ));

    let root = Root::new(&[&lone]);
    let (_, digest) = root.derive_and_sign(1).await;
    let result = root.run(Stage::Restart, &digest).await.unwrap();
    assert_eq!(result.get("survivor_0_renewal_roster_pinned"), Some("true"));
    assert_eq!(result.get("first_start"), Some("verified"));
    assert_eq!(result.get("restart"), Some("verified"));
    assert_eq!(result.get("inputs_unchanged"), Some("true"));
}

/// Run the driver's derive, intake, publish and read-back on a private
/// copy of `survivor`, and keep the published store for inspection.
async fn published_copy(survivor: &Survivor) -> (tempfile::TempDir, Cut, PublishReceipt) {
    let (work, cut, _, published) = published_copies(&[survivor]).await;
    (work, cut, published.receipt)
}

/// [`published_copy`] of one or two survivors, with the winning candidate's
/// index and the verified publication.
async fn published_copies(
    survivors: &[&Survivor],
) -> (tempfile::TempDir, Cut, usize, VerifiedPublication) {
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
    let published = seed_and_publish(&cut, &taken, &mut report)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.get("readback"), Some("verified"));
    (work, cut, taken.candidate, published)
}

#[tokio::test]
async fn the_read_back_refuses_a_published_store_that_departs_from_the_approved_cut() {
    let lone = lone_with_retained_history().await;
    let (work, cut, receipt) = published_copy(&lone).await;
    let target = publication_target(&cut.survivors[0].copy.path).unwrap();
    let expected = Expected::of(&cut, 0, &receipt).unwrap();
    let lost = Uuid::from_u128(2);
    let edit_control = |path: &Path, edit: &dyn Fn(&mut serde_json::Value)| {
        let db = Connection::open(path).unwrap();
        let mut state = serde_json::to_value(control_state(&db).unwrap()).unwrap();
        edit(&mut state);
        save_control_state(&db, &serde_json::from_value(state).unwrap()).unwrap();
    };
    type Tamper<'a> = Box<dyn Fn(&Path) + 'a>;
    let cases: Vec<(Tamper, &str)> = vec![
        (
            Box::new(|path| {
                let db = Connection::open(path).unwrap();
                let tail = raft::durable_tail(&db).unwrap().unwrap();
                let id = position(tail.committed_leader_id().term, CANDIDATE, tail.index + 1);
                db.execute(
                    "INSERT INTO raft_log (position, entry) VALUES (?1, ?2)",
                    params![
                        sql_index(id.index).unwrap(),
                        encode(&Entry {
                            log_id: id,
                            payload: Payload::Blank,
                        })
                        .unwrap()
                    ],
                )
                .unwrap();
            }),
            "the published store is not exactly the publication entry",
        ),
        (
            Box::new(|path| {
                let db = Connection::open(path).unwrap();
                let membership: Membership = raft_state(&db, raft::MEMBERSHIP).unwrap().unwrap();
                let mut members: BTreeMap<_, _> = membership
                    .nodes()
                    .map(|(id, member)| (*id, member.clone()))
                    .collect();
                let other = expected.source.membership.get_node(&lost).unwrap().clone();
                members.insert(lost, other);
                let voters = members.keys().copied().collect();
                let forged = Membership::new(
                    *membership.log_id(),
                    raft::Voters::new(vec![voters], members).unwrap(),
                );
                save_raft_state(&db, raft::MEMBERSHIP, &forged).unwrap();
            }),
            "the published roster is not the candidate alone at the publication entry",
        ),
        (
            Box::new(|path| {
                let mut node = nodes(path).remove(&lost).unwrap();
                node.cluster.roles.control = true;
                let db = Connection::open(path).unwrap();
                crate::records::Rows::new(&db, None)
                    .put(node_key(lost), Record::Resource(Resource::Node(node)))
                    .unwrap();
            }),
            "a node other than the candidate keeps control authority in the published store",
        ),
        (
            Box::new(|path| {
                let host = Uuid::from_u128(7);
                let mut node = nodes(path).remove(&host).unwrap();
                node.cluster.identity.mesh_public_key = "substituted-host-key".into();
                let db = Connection::open(path).unwrap();
                crate::records::Rows::new(&db, None)
                    .put(node_key(host), Record::Resource(Resource::Node(node)))
                    .unwrap();
            }),
            "the published node identities differ from the selected survivor",
        ),
        (
            Box::new(|path| {
                let db = Connection::open(path).unwrap();
                crate::records::Rows::new(&db, None)
                    .put(node_key(Uuid::from_u128(7)), Record::Pruned)
                    .unwrap();
            }),
            "the published node identities differ from the selected survivor",
        ),
        (
            Box::new(|path| {
                let db = Connection::open(path).unwrap();
                crate::records::Rows::new(&db, None)
                    .put(
                        RecordKey::RecoveryKey,
                        Record::RecoveryKey(Box::new(canaveral_domain::RecoveryKey {
                            public_key: operator_key().verifying_key().to_bytes(),
                            revision: 2,
                            registered_at: 1_000,
                            used_nonces: BTreeSet::new(),
                        })),
                    )
                    .unwrap();
            }),
            "the published store does not carry the frozen recovery key",
        ),
        (
            Box::new(|path| {
                let db = Connection::open(path).unwrap();
                let mut rows = crate::records::Rows::new(&db, None);
                put_fences(&mut rows, expected.source.frozen.mesh_fences.clone());
            }),
            "the published store does not revoke exactly the lost voters' mesh keys at the publication entry",
        ),
        (
            Box::new(|path| {
                edit_control(path, &|state| {
                    let mut dispatch = state["vm_dispatch"].clone();
                    for peer in dispatch["peers"].as_object_mut().unwrap().values_mut() {
                        peer["epoch"] = 2.into();
                    }
                    state["recovery_dispatch"] = serde_json::json!({ "2": dispatch });
                });
            }),
            "the published store issued dispatch authority of the new epoch",
        ),
        (
            Box::new(|path| edit_control(path, &|state| state["vm_dispatch"] = serde_json::Value::Null)),
            "the published store does not carry the inherited dispatch capability unchanged",
        ),
        (
            Box::new(|path| {
                Connection::open(path)
                    .unwrap()
                    .execute(
                        "INSERT INTO renewal_confirmations (execution_id, position, grant)
                         VALUES (?1, 1, x'00')",
                        [Uuid::from_u128(40).as_bytes().as_slice()],
                    )
                    .unwrap();
            }),
            "the published store holds an active hold",
        ),
        (
            Box::new(|path| {
                let db = Connection::open(path).unwrap();
                let mut history: serde_json::Value =
                    raft_state(&db, "renewal_history").unwrap().unwrap();
                history[0]["authority"]["leader"]["epoch"] = 2.into();
                save_raft_state(&db, "renewal_history", &history).unwrap();
            }),
            "the published store does not carry the retained renewal history unchanged",
        ),
        (
            Box::new(|path| {
                let db = Connection::open(path).unwrap();
                let mut state: serde_json::Value = raft_state(&db, "renewal").unwrap().unwrap();
                state["floor"] = serde_json::Value::Null;
                save_raft_state(&db, "renewal", &state).unwrap();
            }),
            "the published store does not carry the renewal floor unchanged",
        ),
    ];
    // The untouched publication reads back; each departure from the cut is
    // refused on its own copy.
    let copy = |name: &str| {
        let path = work.path().join(name);
        fs::copy(&target, &path).unwrap();
        path
    };
    assert!(read_back(&copy("untouched.db"), &expected).is_ok());
    for (index, (tamper, reason)) in cases.into_iter().enumerate() {
        let path = copy(&format!("case-{index}.db"));
        tamper(&path);
        assert_eq!(
            read_back(&path, &expected).err(),
            Some(Refusal(reason.into())),
            "{reason}"
        );
    }
}

#[tokio::test]
async fn the_driver_refuses_unsafe_inputs_and_preserves_every_original() {
    let lone = Survivor::with_snapshot(CANDIDATE, false).await;
    plant_roster(&[&lone], 2, lone.membership().log_id().unwrap());
    let refusal = |text: &str| Some(Refusal(text.into()));
    type Setup = fn(&Root) -> Option<String>;
    let cases: [(Setup, &str); 13] = [
        (
            |root| {
                let name = &survivor_files(0)[0];
                let mut marker: serde_json::Value =
                    serde_json::from_slice(&fs::read(root.input().join(name)).unwrap()).unwrap();
                marker["replicated"] = false.into();
                root.write(name, &serde_json::to_vec(&marker).unwrap());
                Some(root.seal())
            },
            "a survivor identity is not for a replicated store",
        ),
        (
            |root| {
                let name = &survivor_files(0)[0];
                let mut marker: serde_json::Value =
                    serde_json::from_slice(&fs::read(root.input().join(name)).unwrap()).unwrap();
                marker.as_object_mut().unwrap().remove("replicated");
                root.write(name, &serde_json::to_vec(&marker).unwrap());
                Some(root.seal())
            },
            "a survivor identity is not a daemon replica marker",
        ),
        (
            |_| Some("0".repeat(64)),
            "an input file does not match its SHA-256 digest",
        ),
        (
            |_| Some("not-hex".into()),
            "the digest of SHA256SUMS must be 64 lowercase hex characters",
        ),
        (
            |root| {
                root.write(&survivor_files(0)[1], b"edited");
                None
            },
            "a survivor store does not match its SHA-256 digest",
        ),
        (
            |root| {
                root.write(&format!("{}-wal", survivor_files(0)[1]), b"");
                None
            },
            "an SQLite sidecar is present: stop the store cleanly and copy only its database",
        ),
        (
            |root| {
                root.write("notes.txt", b"");
                None
            },
            "the input directory holds a file outside the allowlist",
        ),
        (
            |root| {
                let path = root.input().join(&survivor_files(0)[1]);
                fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
                None
            },
            "an input file is readable by others: use mode 0600",
        ),
        (
            |root| {
                fs::set_permissions(root.input(), fs::Permissions::from_mode(0o755)).unwrap();
                None
            },
            "a private directory is not mode 0700",
        ),
        (
            |root| {
                let path = root.input().join(&survivor_files(0)[1]);
                let elsewhere = root.path().join("elsewhere");
                fs::rename(&path, &elsewhere).unwrap();
                std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
                None
            },
            "an input is a link or not a regular file",
        ),
        (
            |root| {
                let path = root.input().join(&survivor_files(0)[1]);
                fs::hard_link(&path, root.path().join("alias")).unwrap();
                None
            },
            "an input file has another hard link",
        ),
        (
            |root| {
                root.write(MARKER, b"production\n");
                None
            },
            "the marker file does not hold the disposable rehearsal text",
        ),
        (
            |root| {
                root.write(&survivor_files(1)[1], b"");
                Some(root.seal())
            },
            "survivor files must come in pairs, numbered from 0",
        ),
    ];
    for (setup, expected) in cases {
        let root = Root::new(&[&lone]);
        let digest = root.seal();
        // Each setup plants one fault after sealing, or seals it in and
        // returns the digest to use.
        let digest = setup(&root).unwrap_or(digest);
        let before = root.snapshot();
        let result = run(root.path(), Stage::Derive, &digest, NOW).await;
        assert_eq!(result.err(), refusal(expected), "case {expected}");
        assert_eq!(root.snapshot(), before);
        assert!(!root.path().join(OUTPUT).exists());
        assert!(entries(root.path())
            .iter()
            .all(|name| !name.starts_with(WORK)));
    }

    // A directory that looks like the daemon's state is never used as root.
    let root = Root::new(&[&lone]);
    let digest = root.seal();
    fs::write(root.path().join("identity.json"), b"{}").unwrap();
    assert_eq!(
        run(root.path(), Stage::Derive, &digest, NOW).await.err(),
        refusal("the temporary directory looks like a daemon state directory")
    );
}

#[path = "rejoin_stage_tests.rs"]
pub(super) mod rejoin_stage;

#[path = "held_grant_tests.rs"]
mod held_grant;

#[path = "held_return_tests.rs"]
mod held_return;
