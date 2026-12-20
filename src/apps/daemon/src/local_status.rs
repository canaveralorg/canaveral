use crate::{local, local_cli::Failure, private_file};
use canaveral_domain::{
    Actor, CredentialKind, LossTimingProfile, LossTimingProvenance, Query, QueryKind, Store, View,
};
use canaveral_store::{
    replication::{
        ControlSnapshot, LossPinSummary, PeerIdentity, RenewalRosterPin, LOSS_PIN_SUMMARY_LIMIT,
    },
    SqliteStore,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, File, TryLockError},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const STORE_FILE: &str = "state.sqlite3";
const REPORT_FILE: &str = "status.json";
const LOCK_FILE: &str = "status.lock";
const LEARNER_CONTACT_LIMIT: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    state_directory: PathBuf,
    reported_at: u64,
    schema_version: Option<u32>,
    last_applied: Option<u64>,
    snapshot_build_failures: Option<u32>,
    snapshot_last_index: Option<u64>,
    raft_running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raft_leader: Option<RaftLeader>,
    #[serde(skip_serializing_if = "Option::is_none")]
    renewal_roster_pin: Option<RenewalRosterPin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bootstrap_options: Option<BootstrapOptions>,
    #[serde(default)]
    member: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    control_join_role: Option<ControlJoinRole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installation_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    loss_timing: Option<LossTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    loss_pins: Option<LossPins>,
}

/// This replica's unresolved historical loss pins. Each is a loss
/// confirmation it durably appended as a voter and has not yet passed in
/// committed local apply. While a pin names a host, this voter promises
/// nothing to that host. Only the log index and the host are reported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum LossPins {
    /// A successful read of the durable pin table found no row.
    #[serde(rename = "none")]
    NoPins,
    Pinned {
        /// Every unresolved pin, including overwritten entries at one index.
        count: u64,
        /// The oldest pins by index, at most `LOSS_PIN_SUMMARY_LIMIT`.
        oldest: Vec<LossPin>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LossPin {
    index: u64,
    node_id: Uuid,
    incarnation: u64,
}

impl LossPins {
    /// An inconsistent summary reports nothing rather than no pin.
    fn from_summary(summary: LossPinSummary) -> Option<Self> {
        let listed = u64::try_from(summary.oldest.len()).ok()?;
        let limit = u64::try_from(LOSS_PIN_SUMMARY_LIMIT).ok()?;
        if listed != summary.count.min(limit) {
            return None;
        }
        if summary.count == 0 {
            return Some(Self::NoPins);
        }
        Some(Self::Pinned {
            count: summary.count,
            oldest: summary
                .oldest
                .into_iter()
                .map(|slot| LossPin {
                    index: slot.index,
                    node_id: slot.subject.node_id,
                    incarnation: slot.subject.incarnation,
                })
                .collect(),
        })
    }
}

/// One bounded local read per sample. It needs no quorum, leader or applied
/// view. A failed or late read reports nothing.
async fn observe_loss_pins(store: &SqliteStore) -> Option<LossPins> {
    let summary = tokio::time::timeout(Duration::from_secs(1), store.loss_pin_summary())
        .await
        .ok()?
        .ok()?;
    LossPins::from_summary(summary)
}

/// Metadata of the loss timing profile this replica has applied. It names
/// the exact profile by digest without its evidence or execution bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum LossTiming {
    Absent,
    Applied {
        /// Decimal, so JSON readers keep every u64 exactly.
        version: String,
        provenance: LossTimingProvenance,
        /// Lowercase hex SHA-256 of the profile's `serde_json::to_vec` bytes.
        sha256: String,
        #[serde(rename = "meshDrain")]
        mesh_drain: bool,
    },
}

impl LossTiming {
    fn from_profile(profile: Option<&LossTimingProfile>) -> Option<Self> {
        let Some(profile) = profile else {
            return Some(Self::Absent);
        };
        let bytes = serde_json::to_vec(profile).ok()?;
        let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
        Some(Self::Applied {
            version: profile.version.to_string(),
            provenance: profile.provenance,
            sha256: digest
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            mesh_drain: profile.mesh_drain.is_some(),
        })
    }
}

/// Reads the applied profile at most once per applied index. A failed or
/// late read reports nothing and is retried on the next sample.
#[derive(Default)]
struct LossTimingSampler {
    applied: Option<(u64, LossTiming)>,
}

impl LossTimingSampler {
    async fn sample(
        &mut self,
        store: &SqliteStore,
        last_applied: Option<u64>,
    ) -> Option<LossTiming> {
        if let Some((index, value)) = &self.applied {
            if last_applied == Some(*index) {
                return Some(value.clone());
            }
        }
        self.applied = None;
        let profile =
            tokio::time::timeout(Duration::from_secs(1), store.applied_loss_timing_profile())
                .await
                .ok()?
                .ok()?;
        let value = LossTiming::from_profile(profile.as_ref())?;
        // The read is at least as new as the index sampled before it, so a
        // later apply always changes the key and forces a new read.
        self.applied = last_applied.map(|index| (index, value.clone()));
        Some(value)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapOptions {
    ordinary_renewal: bool,
    protected_host_failover: bool,
    lab_loss_timing: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ControlJoinRole {
    #[default]
    Unverified,
    Learner,
    Voter,
}

fn control_join_role(
    expected: PeerIdentity,
    snapshot: &ControlSnapshot,
    contact_age: Option<Duration>,
) -> ControlJoinRole {
    if snapshot.installation_id != expected.installation_id
        || snapshot.epoch != expected.epoch
        || snapshot.voters.is_empty()
        || !snapshot
            .peers
            .get(&expected.node_id)
            .is_some_and(|peer| peer.identity == expected)
    {
        return ControlJoinRole::Unverified;
    }
    if snapshot
        .voters
        .iter()
        .any(|set| set.contains(&expected.node_id))
    {
        ControlJoinRole::Voter
    } else if contact_age.is_some_and(|age| age < LEARNER_CONTACT_LIMIT) {
        ControlJoinRole::Learner
    } else {
        ControlJoinRole::Unverified
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum RaftLeader {
    Known {
        #[serde(rename = "nodeId")]
        node_id: Uuid,
        term: u64,
    },
    Unknown {
        reason: LeaderUnknown,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LeaderUnknown {
    NotReplicated,
    RaftUnavailable,
    QuorumUnavailable,
    NoLiveReport,
    NotReported,
}

async fn observe_leader(
    store: &SqliteStore,
    replicated: bool,
    running: Option<bool>,
) -> RaftLeader {
    let reason = match (replicated, running) {
        (false, _) => LeaderUnknown::NotReplicated,
        (true, Some(true)) => {
            if let Ok(Ok(barrier)) =
                tokio::time::timeout(Duration::from_secs(3), store.leader_barrier()).await
            {
                return RaftLeader::Known {
                    node_id: barrier.leader.node_id,
                    term: barrier.through.term,
                };
            }
            LeaderUnknown::QuorumUnavailable
        }
        (true, _) => LeaderUnknown::RaftUnavailable,
    };
    RaftLeader::Unknown { reason }
}

pub(crate) struct Monitor {
    state_directory: PathBuf,
    report_file: PathBuf,
    installed_control_join: bool,
    _lock: File,
}

impl Monitor {
    pub fn start(
        state_directory: &Path,
        runtime: &Path,
        installed_control_join: bool,
    ) -> Result<Self, Failure> {
        let state_directory = state_directory
            .canonicalize()
            .map_err(|_| local("could not resolve the state directory"))?;
        private_file::private_dir(runtime)
            .map_err(|_| local("could not create runtime directory"))?;
        let lock = private_file::open_private(&runtime.join(LOCK_FILE), true)
            .map_err(|_| local("could not open the local diagnostic status lock"))?;
        lock.try_lock()
            .map_err(|_| local("the runtime directory is already in use"))?;
        let report_file = runtime.join(REPORT_FILE);
        private_file::remove(&report_file)
            .map_err(|_| local("could not clear the previous daemon status report"))?;
        crate::node_enrolment::mesh::clear_status(runtime)?;
        Ok(Self {
            state_directory,
            report_file,
            installed_control_join,
            _lock: lock,
        })
    }

    pub async fn run(
        &self,
        store: &SqliteStore,
        setup_file: Option<&Path>,
        replicated: bool,
        ordinary_renewal: bool,
    ) {
        let mut timer = tokio::time::interval(Duration::from_secs(2));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut stopped_logged = false;
        let mut failed_logged = false;
        let mut loss_timing_sampler = LossTimingSampler::default();
        loop {
            timer.tick().await;
            let health = store.health().await.ok();
            let running = health.as_ref().map(|health| health.raft_running);
            if running == Some(false) && !stopped_logged {
                tracing::error!("local Raft has stopped");
                stopped_logged = true;
            }
            let (installation_name, control_join_role, raft_leader, renewal_roster_pin, loss_pins) = tokio::join!(
                async {
                    if running == Some(true) {
                        installation_status(store, setup_file).await
                    } else {
                        None
                    }
                },
                async {
                    if !self.installed_control_join {
                        return None;
                    }
                    let role = if running == Some(true) {
                        tokio::time::timeout(
                            Duration::from_secs(1),
                            self.observe_control_join(store),
                        )
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_default()
                    } else {
                        ControlJoinRole::Unverified
                    };
                    Some(role)
                },
                observe_leader(store, replicated, running),
                async {
                    if replicated {
                        store.renewal_roster_pin().await.ok().flatten()
                    } else {
                        None
                    }
                },
                async {
                    if replicated {
                        observe_loss_pins(store).await
                    } else {
                        None
                    }
                },
            );
            let loss_timing = if replicated {
                loss_timing_sampler
                    .sample(
                        store,
                        health.as_ref().and_then(|health| health.last_applied),
                    )
                    .await
            } else {
                None
            };
            let bootstrap_options = if replicated {
                let (failover, lab_timing) =
                    tokio::join!(store.protected_host_failover(), store.lab_loss_timing());
                failover.ok().zip(lab_timing.ok()).map(
                    |(protected_host_failover, lab_loss_timing)| BootstrapOptions {
                        ordinary_renewal,
                        protected_host_failover,
                        lab_loss_timing,
                    },
                )
            } else {
                None
            };
            let report = Report {
                state_directory: self.state_directory.clone(),
                reported_at: now(),
                schema_version: health.as_ref().map(|health| health.schema_version),
                last_applied: health.as_ref().and_then(|health| health.last_applied),
                snapshot_build_failures: health
                    .as_ref()
                    .map(|health| health.snapshot_build_failures),
                snapshot_last_index: health.and_then(|health| health.snapshot_last_index),
                raft_running: running,
                raft_leader: Some(raft_leader),
                renewal_roster_pin,
                bootstrap_options,
                member: false,
                control_join_role,
                installation_name,
                loss_timing,
                loss_pins,
            };
            if self.write_report(&report).is_err() && !failed_logged {
                tracing::warn!("could not update the local store status report");
                failed_logged = true;
            }
        }
    }

    pub async fn run_member(&self) {
        let mut timer = tokio::time::interval(Duration::from_secs(2));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut report = Report {
            state_directory: self.state_directory.clone(),
            reported_at: 0,
            schema_version: None,
            last_applied: None,
            snapshot_build_failures: None,
            snapshot_last_index: None,
            raft_running: None,
            raft_leader: Some(RaftLeader::Unknown {
                reason: LeaderUnknown::NotReplicated,
            }),
            renewal_roster_pin: None,
            bootstrap_options: None,
            member: true,
            control_join_role: None,
            installation_name: None,
            loss_timing: None,
            loss_pins: None,
        };
        loop {
            timer.tick().await;
            report.reported_at = now();
            let _ = self.write_report(&report);
        }
    }

    async fn observe_control_join(&self, store: &SqliteStore) -> Option<ControlJoinRole> {
        let expected = crate::node_enrolment::MemberState::read(&self.state_directory)
            .ok()??
            .replication_identity()
            .ok()?;
        let snapshot = store.applied_control_snapshot().await.ok()??;
        Some(control_join_role(
            expected,
            &snapshot,
            store.replication_leader_contact_age(),
        ))
    }

    fn write_report(&self, report: &Report) -> Result<(), ()> {
        let bytes = serde_json::to_vec(report).map_err(|_| ())?;
        private_file::write(&self.report_file, &bytes, true).map_err(|_| ())
    }
}

pub(crate) fn store_path(state: &Path) -> Result<PathBuf, Failure> {
    for suffix in ["", "-wal", "-shm", "-journal", "-lock"] {
        match fs::symlink_metadata(state.join(format!("{STORE_FILE}{suffix}"))) {
            Ok(_) => return Err(local(
                "old flat-layout store in state directory: use a new --state-dir for a fresh installation or reopen this state with the earlier daemon",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(local("could not check for an old flat-layout store")),
        }
    }
    let directory = state.join("store");
    match fs::symlink_metadata(&directory) {
        Ok(metadata)
            if metadata.is_dir()
                && metadata.uid() == rustix::process::geteuid().as_raw()
                && metadata.mode() & 0o777 == 0o700 => {}
        Ok(_) => {
            return Err(local(
                "store directory must be owned by this user with mode 0700",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(local("could not inspect the store directory")),
    }
    Ok(directory.join(STORE_FILE))
}

pub(crate) fn inspect(state: &Path, runtime: &Path) -> Result<Value, Failure> {
    let path = store_path(state)?;
    let (main_size, sqlite_format, header_schema) = match private_file::open_private(&path, false) {
        Ok(mut file) => {
            let size = file
                .metadata()
                .map_err(|_| local("could not inspect the store file"))?
                .len();
            let mut header = [0; 100];
            if file.read_exact(&mut header).is_ok() && &header[..16] == b"SQLite format 3\0" {
                let schema =
                    u32::from_be_bytes(header[60..64].try_into().expect("SQLite header field"));
                (Some(size), Some(header[19]), Some(schema))
            } else {
                (Some(size), None, None)
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (None, None, None),
        Err(_) => return Err(local("could not open the local store file")),
    };
    let mut size = main_size.unwrap_or_default();
    if main_size.is_some() {
        for suffix in ["-wal", "-journal", "-shm"] {
            match fs::symlink_metadata(path.with_file_name(format!("{STORE_FILE}{suffix}"))) {
                Ok(metadata) if metadata.is_file() => size = size.saturating_add(metadata.len()),
                Ok(_) => return Err(local("invalid local store sidecar")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(local("could not inspect a local store sidecar")),
            }
        }
    }

    let report: Option<Report> = match private_file::read(&runtime.join(REPORT_FILE)) {
        Ok(report) => {
            let report: Report = serde_json::from_str(&report)
                .map_err(|_| local("invalid local store status report"))?;
            let matches = state
                .canonicalize()
                .is_ok_and(|state| report.state_directory == state);
            (matches && (main_size.is_some() || report.member)).then_some(report)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(local("could not read local store status report")),
    };
    let daemon_running = match private_file::open_private(&runtime.join(LOCK_FILE), false) {
        Ok(file) => match file.try_lock() {
            Ok(()) => false,
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Error(_)) => {
                return Err(local("could not inspect the local status lock"))
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(_) => return Err(local("could not read the local status lock")),
    };
    let daemon_running = daemon_running && report.is_some();
    let live = daemon_running
        && report
            .as_ref()
            .is_some_and(|report| now().saturating_sub(report.reported_at) < 10);
    let raft_leader = if let Some(report) = report.as_ref().filter(|_| live) {
        report.raft_leader.as_ref().unwrap_or(&RaftLeader::Unknown {
            reason: LeaderUnknown::NotReported,
        })
    } else {
        &RaftLeader::Unknown {
            reason: LeaderUnknown::NoLiveReport,
        }
    };
    let mut status = json!({
        "storePresent": main_size.is_some(),
        "schemaVersion": report.as_ref().and_then(|report| report.schema_version).or(header_schema),
        "formatVersion": sqlite_format,
        "sizeBytes": size,
        "lastApplied": report.as_ref().and_then(|report| report.last_applied),
        "snapshotBuildFailures": report.as_ref().filter(|_| live).and_then(|report| report.snapshot_build_failures),
        "snapshotLastIndex": report.as_ref().filter(|_| live).and_then(|report| report.snapshot_last_index),
        "observedAt": report.as_ref().map(|report| report.reported_at),
        "daemonRunning": daemon_running,
        "raftRunning": report.as_ref().filter(|_| live).and_then(|report| report.raft_running),
        "raftLeader": raft_leader,
        "renewalRosterPin": report.as_ref().filter(|_| live).and_then(|report| report.renewal_roster_pin),
        "mesh": crate::node_enrolment::mesh::status(runtime, state, live),
    });
    if let Some(options) = report
        .as_ref()
        .filter(|_| live)
        .and_then(|report| report.bootstrap_options)
    {
        status["bootstrapOptions"] = json!(options);
    }
    if let Some(loss_timing) = report
        .as_ref()
        .filter(|_| live)
        .and_then(|report| report.loss_timing.as_ref())
    {
        status["lossTiming"] = json!(loss_timing);
    }
    if let Some(loss_pins) = report
        .as_ref()
        .filter(|_| live)
        .and_then(|report| report.loss_pins.as_ref())
    {
        status["lossPins"] = json!(loss_pins);
    }
    if live && report.as_ref().is_some_and(|report| report.member) {
        status["memberRunning"] = json!(true);
    }
    if let Some(role) = report
        .as_ref()
        .filter(|_| live)
        .and_then(|report| report.control_join_role)
    {
        status["controlJoinRole"] = json!(role);
    }
    if let Some(name) = report
        .filter(|_| live)
        .and_then(|report| report.installation_name)
    {
        status["installationName"] = json!(name);
    }
    Ok(status)
}

async fn installation_status(store: &SqliteStore, setup_file: Option<&Path>) -> Option<String> {
    let candidate = setup_file.and_then(|path| {
        let token = private_file::read(path).ok()?;
        let verifier = CredentialKind::Setup.verifier(&token).ok()?;
        Some((path, token, verifier))
    });
    let setup = candidate.as_ref().map(|(_, _, verifier)| *verifier);
    let read = store.read(Query {
        actor: Actor::Internal,
        kind: QueryKind::LocalInstallationStatus { setup },
        at: now(),
    });
    let snapshot = tokio::time::timeout(Duration::from_secs(1), read)
        .await
        .ok()?
        .ok()?
        .ok()?;
    let View::LocalInstallationStatus { name, setup_active } = snapshot.value else {
        return None;
    };
    if !setup_active {
        if let Some((path, token, _)) = candidate {
            if private_file::read(path).is_ok_and(|current| current == token) {
                let _ = private_file::remove_durable(path);
            }
        }
    }
    Some(name)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{Cursor, ExecutionLossBounds, MeshDrainBounds};
    use canaveral_store::replication::{Peer, Revision};

    const LAB_PROFILE_JSON: &str = include_str!("../tests/fixtures/lab-loss-timing.json");
    // SHA-256 of the compact JSON without the fixture's trailing line ending.
    const LAB_PROFILE_SHA256: &str =
        "cf64fbf387e078c8c270dc6fc2ccd02e962804aefb24364c122a0ec249f7ca29";

    fn lab_profile() -> LossTimingProfile {
        LossTimingProfile {
            version: u64::MAX,
            provenance: LossTimingProvenance::MeasuredLab,
            evidence: "lab run 7".into(),
            executions: [(
                Uuid::from_u128(9),
                ExecutionLossBounds {
                    slow_host_ppm: 999_999,
                    fast_controller_ppm: 1_000_001,
                    stop_host_ns: 2,
                    lost_host_ns: 3,
                    initiation_real_ns: 4,
                    controller_error_ns: 5,
                },
            )]
            .into_iter()
            .collect(),
            mesh_drain: Some(MeshDrainBounds {
                slow_survivor_ppm: 999_998,
                fast_observer_ppm: 1_000_002,
                survivor_clock_loss_ns: 6,
                observer_error_ns: 7,
            }),
        }
    }

    #[test]
    fn loss_timing_reports_profile_metadata_without_evidence_or_bounds() {
        assert_eq!(
            json!(LossTiming::from_profile(None).unwrap()),
            json!({"status": "absent"})
        );
        let profile = lab_profile();
        assert!(profile.valid());
        assert_eq!(
            serde_json::to_string(&profile).unwrap(),
            LAB_PROFILE_JSON.trim_end()
        );
        let applied = LossTiming::from_profile(Some(&profile)).unwrap();
        let reported = serde_json::to_string(&applied).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&reported).unwrap(),
            json!({
                "status": "applied",
                "version": "18446744073709551615",
                "provenance": "measured-lab",
                "sha256": LAB_PROFILE_SHA256,
                "meshDrain": true,
            })
        );
        for withheld in ["lab run 7", "00000000-0000-0000-0000-000000000009", "Ppm"] {
            assert!(!reported.contains(withheld), "{withheld} reported");
        }
        let unqualified = LossTimingProfile {
            version: 1,
            provenance: LossTimingProvenance::Unqualified,
            executions: Default::default(),
            mesh_drain: None,
            ..profile.clone()
        };
        assert!(unqualified.valid());
        let LossTiming::Applied {
            version,
            provenance,
            sha256,
            mesh_drain,
        } = LossTiming::from_profile(Some(&unqualified)).unwrap()
        else {
            panic!("profile reported absent");
        };
        assert_eq!(
            (version.as_str(), provenance, mesh_drain),
            ("1", LossTimingProvenance::Unqualified, false)
        );
        assert_ne!(sha256, LAB_PROFILE_SHA256);
        assert_eq!(sha256.len(), 64);
        assert!(sha256
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
        let mut native = profile;
        native.provenance = LossTimingProvenance::MeasuredNative;
        assert_eq!(
            json!(LossTiming::from_profile(Some(&native)).unwrap())["provenance"],
            "measured-native"
        );
    }

    #[test]
    fn local_status_reports_loss_timing_only_from_a_live_report() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        let runtime = directory.path().join("run");
        private_file::private_dir(&state.join("store")).unwrap();
        private_file::write(&state.join("store").join(STORE_FILE), b"store", true).unwrap();
        private_file::private_dir(&runtime).unwrap();
        let applied = LossTiming::from_profile(Some(&lab_profile())).unwrap();
        let write = |loss_timing: Option<LossTiming>, age: u64| {
            let report = Report {
                state_directory: state.canonicalize().unwrap(),
                reported_at: now() - age,
                schema_version: None,
                last_applied: Some(4),
                snapshot_build_failures: None,
                snapshot_last_index: None,
                raft_running: Some(true),
                raft_leader: None,
                renewal_roster_pin: None,
                bootstrap_options: None,
                member: false,
                control_join_role: None,
                installation_name: None,
                loss_timing,
                loss_pins: None,
            };
            private_file::write(
                &runtime.join(REPORT_FILE),
                &serde_json::to_vec(&report).unwrap(),
                true,
            )
            .unwrap();
        };
        let loss_timing = || {
            inspect(&state, &runtime)
                .unwrap()
                .get("lossTiming")
                .cloned()
        };
        let lock = private_file::open_private(&runtime.join(LOCK_FILE), true).unwrap();
        lock.try_lock().unwrap();

        write(Some(applied.clone()), 0);
        assert_eq!(loss_timing(), Some(json!(applied)));
        write(Some(LossTiming::Absent), 0);
        assert_eq!(loss_timing(), Some(json!({"status": "absent"})));
        // A failed read and a stale report both leave the field out.
        write(None, 0);
        assert_eq!(loss_timing(), None);
        write(Some(applied.clone()), 60);
        assert_eq!(loss_timing(), None);
        write(Some(applied), 0);
        drop(lock);
        assert_eq!(loss_timing(), None);
    }

    #[tokio::test]
    async fn loss_pins_report_only_index_and_host_and_never_no_pin_on_doubt() {
        use canaveral_store::replication::{LossPinSlot, LossSubject};
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::create(
            directory.path().join("state.sqlite3"),
            canaveral_store::OpenOptions::default(),
        )
        .await
        .unwrap();
        // A successful read of an empty pin table is the only "none".
        assert_eq!(
            json!(observe_loss_pins(&store).await.unwrap()),
            json!({"status": "none"})
        );
        store.shutdown().await.unwrap();

        let host = Uuid::from_u128(0x99);
        let slot = |index, incarnation| LossPinSlot {
            index,
            subject: LossSubject {
                node_id: host,
                incarnation,
            },
        };
        let pinned = LossPins::from_summary(LossPinSummary {
            count: 2,
            oldest: vec![slot(17, 2), slot(17, 3)],
        })
        .unwrap();
        let reported = serde_json::to_string(&pinned).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&reported).unwrap(),
            json!({
                "status": "pinned",
                "count": 2,
                "oldest": [
                    {"index": 17, "nodeId": host, "incarnation": 2},
                    {"index": 17, "nodeId": host, "incarnation": 3},
                ],
            })
        );
        for withheld in [
            "digest",
            "configuration",
            "installation",
            "epoch",
            "address",
        ] {
            assert!(!reported.contains(withheld), "{withheld} reported");
        }
        // Past the limit the count stays exact and the listing stops.
        let many: Vec<_> = (1..=8).map(|index| slot(index, 1)).collect();
        let Some(LossPins::Pinned { count, oldest }) = LossPins::from_summary(LossPinSummary {
            count: 30,
            oldest: many,
        }) else {
            panic!("bounded summary refused");
        };
        assert_eq!((count, oldest.len(), oldest[7].index), (30, 8, 8));
        // A summary that contradicts itself reports nothing, never no pin.
        for (count, oldest) in [
            (0, vec![slot(4, 1)]),
            (3, vec![]),
            (1, vec![slot(4, 1), slot(5, 1)]),
            (9, vec![slot(4, 1), slot(5, 1)]),
        ] {
            assert_eq!(
                LossPins::from_summary(LossPinSummary { count, oldest }),
                None
            );
        }
    }

    #[test]
    fn local_status_reports_loss_pins_only_from_a_live_report() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        let runtime = directory.path().join("run");
        private_file::private_dir(&state.join("store")).unwrap();
        private_file::write(&state.join("store").join(STORE_FILE), b"store", true).unwrap();
        private_file::private_dir(&runtime).unwrap();
        let pinned = LossPins::Pinned {
            count: 1,
            oldest: vec![LossPin {
                index: 12,
                node_id: Uuid::from_u128(7),
                incarnation: 1,
            }],
        };
        let write = |loss_pins: Option<LossPins>, leader: RaftLeader, age: u64| {
            let report = Report {
                state_directory: state.canonicalize().unwrap(),
                reported_at: now() - age,
                schema_version: None,
                last_applied: Some(11),
                snapshot_build_failures: None,
                snapshot_last_index: None,
                raft_running: Some(true),
                raft_leader: Some(leader),
                renewal_roster_pin: None,
                bootstrap_options: None,
                member: false,
                control_join_role: None,
                installation_name: None,
                loss_timing: None,
                loss_pins,
            };
            private_file::write(
                &runtime.join(REPORT_FILE),
                &serde_json::to_vec(&report).unwrap(),
                true,
            )
            .unwrap();
        };
        let no_quorum = || RaftLeader::Unknown {
            reason: LeaderUnknown::QuorumUnavailable,
        };
        let loss_pins = || inspect(&state, &runtime).unwrap().get("lossPins").cloned();
        let lock = private_file::open_private(&runtime.join(LOCK_FILE), true).unwrap();
        lock.try_lock().unwrap();

        // A local pin, and its absence, are reported without a quorum.
        write(Some(pinned.clone()), no_quorum(), 0);
        let status = inspect(&state, &runtime).unwrap();
        assert_eq!(status["raftLeader"]["reason"], "quorum_unavailable");
        assert_eq!(status["lossPins"], json!(pinned));
        write(Some(LossPins::NoPins), no_quorum(), 0);
        assert_eq!(loss_pins(), Some(json!({"status": "none"})));
        // A failed read, a stale report and a stopped daemon leave it out.
        write(None, no_quorum(), 0);
        assert_eq!(loss_pins(), None);
        write(Some(LossPins::NoPins), no_quorum(), 60);
        assert_eq!(loss_pins(), None);
        write(Some(LossPins::NoPins), no_quorum(), 0);
        drop(lock);
        assert_eq!(loss_pins(), None);
    }

    #[test]
    fn control_join_role_requires_matching_applied_membership_and_live_replication() {
        let expected = PeerIdentity {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
            epoch: 1,
        };
        let leader = Uuid::from_u128(3);
        let revision = Revision {
            term: 1,
            index: 4,
            leader,
        };
        let mut snapshot = ControlSnapshot {
            applied: revision,
            membership: revision,
            voters: vec![[leader].into_iter().collect()],
            peers: [(
                expected.node_id,
                Peer {
                    identity: expected,
                    addresses: vec![],
                },
            )]
            .into_iter()
            .collect(),
            installation_id: expected.installation_id,
            epoch: expected.epoch,
            cursor: Cursor(0),
            nodes: vec![],
            mesh_fences: Default::default(),
        };
        let fresh = Some(Duration::ZERO);
        assert_eq!(
            control_join_role(expected, &snapshot, fresh),
            ControlJoinRole::Learner
        );
        for contact_age in [None, Some(LEARNER_CONTACT_LIMIT)] {
            assert_eq!(
                control_join_role(expected, &snapshot, contact_age),
                ControlJoinRole::Unverified
            );
        }
        for mismatched in [
            PeerIdentity {
                installation_id: Uuid::from_u128(5),
                ..expected
            },
            PeerIdentity {
                incarnation: 2,
                ..expected
            },
            PeerIdentity {
                epoch: 2,
                ..expected
            },
        ] {
            assert_eq!(
                control_join_role(mismatched, &snapshot, fresh),
                ControlJoinRole::Unverified
            );
        }
        snapshot
            .voters
            .push([leader, expected.node_id].into_iter().collect());
        assert_eq!(
            control_join_role(expected, &snapshot, None),
            ControlJoinRole::Voter
        );
        snapshot.peers.remove(&expected.node_id);
        assert_eq!(
            control_join_role(expected, &snapshot, fresh),
            ControlJoinRole::Unverified
        );
    }
}
