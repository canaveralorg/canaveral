use super::*;
use canaveral_supervisor::{
    renewal::{Heartbeat, Message},
    BootClock,
};
use std::sync::OnceLock;

#[derive(Serialize)]
struct Stamp {
    boot_id: Option<Uuid>,
    boot_ns: Option<String>,
    unix_ns: String,
}

impl Stamp {
    fn now() -> Self {
        static CLOCK: OnceLock<Option<BootClock>> = OnceLock::new();
        let sample = CLOCK
            .get_or_init(BootClock::open)
            .as_ref()
            .and_then(BootClock::sample_non_decreasing);
        Self {
            boot_id: sample.map(|(boot, _)| boot),
            boot_ns: sample.map(|(_, time)| time.0.to_string()),
            unix_ns: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_string(),
        }
    }
}

pub(super) struct Pending<'a> {
    received: Stamp,
    sender: SubjectId,
    store: &'a SqliteStore,
    lane: &'a renewal::Lane,
    finished: bool,
    heartbeat: Option<Heartbeat>,
}

fn granted_deadline(grant: canaveral_supervisor::renewal::RenewalGrant) -> Option<u64> {
    grant
        .heartbeat
        .request
        .sent
        .0
        .checked_add(grant.heartbeat.policy.duration.0)
}

impl<'a> Pending<'a> {
    pub(super) fn new(
        request: &Request,
        peer: Option<&[CertificateDer<'_>]>,
        services: Services<'a>,
    ) -> Option<Self> {
        let received;
        let heartbeat = match request {
            Request::Heartbeat { envelope, .. } => {
                received = Stamp::now();
                match renewal::decode_message(envelope).ok() {
                    Some(Message::Request(heartbeat)) => Some(heartbeat),
                    _ => None,
                }
            }
            Request::PlacementV1 {
                request: placement::Request::AuthorizeVm { claim },
            } => {
                received = Stamp::now();
                Some(claim.heartbeat)
            }
            _ => return None,
        };
        let sender = peer
            .and_then(|chain| chain.first())
            .and_then(|leaf| decode_claim(leaf).ok())
            .map(|(subject, _, _)| subject)?;
        Some(Self {
            received,
            sender,
            heartbeat,
            store: services.store,
            lane: services.renewal_lane,
            finished: false,
        })
    }

    pub(super) fn finish(mut self, reply: Option<&Reply>, stage: &str, cause: Option<&str>) {
        self.finished = true;
        self.emit(reply, stage, cause);
    }

    fn admit(&self, reply: Option<&Reply>, cause: Option<&str>, now: Instant) -> bool {
        let rejected = matches!(
            reply,
            Some(Reply::Rejected {
                code: ErrorCode::RateLimited | ErrorCode::InvalidCredentials
            })
        ) || cause == Some("authentication_unavailable");
        if !rejected {
            return true;
        }
        // A daemon-wide budget prevents rotating certificates from multiplying
        // the number of admission refusals written to the journal.
        let mut next = self.lane.next_rejected_receipt.lock().unwrap();
        if next.is_some_and(|deadline| now < deadline) {
            return false;
        }
        *next = Some(now + Duration::from_secs(1));
        true
    }

    fn emit(&self, reply: Option<&Reply>, stage: &str, cause: Option<&str>) {
        if !self.admit(reply, cause, Instant::now()) {
            return;
        }
        let decided = Stamp::now();
        let raft = self.store.local_raft_role_term();
        let result = match reply {
            Some(Reply::Renewal { envelope, .. }) => renewal::decode_message(envelope).ok(),
            Some(Reply::PlacementV1 {
                reply: placement::Reply::Authority { grant },
            }) => renewal::decode_message(&grant.envelope).ok(),
            _ => None,
        };
        let (outcome, reason, deadline) = match (reply, result) {
            (_, Some(Message::Grant(grant))) => {
                ("granted", serde_json::Value::Null, granted_deadline(grant))
            }
            (_, Some(Message::Refusal(refusal))) => {
                ("refused", serde_json::json!(refusal.reason), None)
            }
            (Some(Reply::RenewalRefused { reason, .. }), _) => {
                ("refused", serde_json::json!(reason), None)
            }
            (Some(Reply::Rejected { code }), _) => ("refused", serde_json::json!(code), None),
            (Some(Reply::RenewalReady { .. }), _) => ("ready", serde_json::Value::Null, None),
            (None, _) => ("cancelled", serde_json::json!("request_cancelled"), None),
            _ => ("unknown", serde_json::Value::Null, None),
        };
        let execution = self.heartbeat.map(renewal::execution);
        let receipt = serde_json::json!({
            "received": self.received,
            "decided": decided,
            "stage": stage,
            "sender": self.sender,
            "workloadId": execution.map(|run| run.workload_id),
            "executionId": execution.map(|run| run.execution_generation),
            "placementGeneration": execution.map(|run| run.generation),
            "hostBootId": self.heartbeat.map(|h| h.request.origin.boot),
            "hostSupervisor": self.heartbeat.map(|h| h.request.origin.supervisor),
            "challenge": self.heartbeat.map(|h| h.request.challenge.to_string()),
            "raftRoleSampledAfterDecision": raft.map(|(role, _)| role),
            "raftTermSampledAfterDecision": raft.map(|(_, term)| term),
            "outcome": outcome,
            "reason": reason,
            "cause": cause.map_or_else(|| reason.clone(), |cause| serde_json::json!(cause)),
            "grantDeadlineHostBootNs": deadline.map(|ns| ns.to_string()),
        });
        #[cfg(test)]
        {
            *self.lane.last_heartbeat_receipt.lock().unwrap() = Some(receipt.clone());
        }
        tracing::info!(target: "canaveral::heartbeat_receipt", receipt = %receipt, "protected VM heartbeat receipt");
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.emit(None, "listener_cancelled", None);
        }
    }
}

#[test]
fn receipt_decodes_the_grant_and_uses_the_hosts_original_send_time() {
    use canaveral_supervisor::renewal::{
        Execution, LeaseDuration, LogId, RenewalGrant, RenewalPolicy,
    };
    use canaveral_supervisor::{ClockOrigin, Instant, Placement, Request, Target};

    let id = Uuid::from_u128(1);
    let term = LogId {
        term: 1,
        index: 1,
        leader: id,
    };
    let grant = RenewalGrant {
        heartbeat: Heartbeat {
            execution: Execution {
                target: Target {
                    installation: id,
                    host: id,
                    workload: id,
                },
                placement: Placement {
                    epoch: 1,
                    incarnation: 2,
                    generation: 3,
                },
                generation: id,
            },
            request: Request {
                origin: ClockOrigin {
                    boot: id,
                    supervisor: 1,
                },
                challenge: 2,
                sent: Instant(100),
            },
            policy: RenewalPolicy {
                roster: term,
                duration: LeaseDuration(200),
                voter_keys_digest: [0; 32],
            },
            term_floor: 1,
        },
        issuer: id,
        renewal: LogId { index: 2, ..term },
        required_revocation: 0,
    };
    let envelope = STANDARD.encode(Message::Grant(grant).encode().unwrap());
    assert_eq!(
        renewal::decode_message(&envelope).ok(),
        Some(Message::Grant(grant))
    );
    assert_eq!(granted_deadline(grant), Some(300));
    assert!(renewal::decode_message(&"A".repeat(6000)).is_err());
}

#[tokio::test]
async fn receipt_budget_suppresses_admission_refusals_and_preserves_cancellations_and_authority() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::create(
        directory.path().join("store.sqlite3"),
        canaveral_store::OpenOptions::default(),
    )
    .await
    .unwrap();
    tokio::time::pause();
    let lane = renewal::Lane::new(OrdinaryRenewal::FixedEpoch);
    let pending = || Pending {
        received: Stamp::now(),
        sender: SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        },
        store: &store,
        lane: &lane,
        finished: false,
        heartbeat: None,
    };
    let invalid = Reply::Rejected {
        code: ErrorCode::InvalidCredentials,
    };
    let limited = Reply::Rejected {
        code: ErrorCode::RateLimited,
    };
    pending().finish(Some(&invalid), "renewal", None);
    assert_eq!(
        lane.last_heartbeat_receipt.lock().unwrap().take().unwrap()["reason"],
        "invalid_credentials"
    );
    for _ in 0..100 {
        pending().finish(Some(&limited), "renewal", None);
        pending().finish(Some(&invalid), "renewal", None);
    }
    assert!(lane.last_heartbeat_receipt.lock().unwrap().is_none());

    let refused = renewal::Refused::Unavailable.reply();
    pending().finish(Some(&refused), "renewal", Some("quorum_unavailable"));
    assert_eq!(
        lane.last_heartbeat_receipt.lock().unwrap().take().unwrap()["cause"],
        "quorum_unavailable"
    );

    pending().finish(
        None,
        "renewal",
        Some("connection_closed_or_unexpected_input"),
    );
    let eof = lane.last_heartbeat_receipt.lock().unwrap().take().unwrap();
    assert_eq!(eof["outcome"], "cancelled");
    assert_eq!(eof["cause"], "connection_closed_or_unexpected_input");

    drop(pending());
    let dropped = lane.last_heartbeat_receipt.lock().unwrap().take().unwrap();
    assert_eq!(dropped["outcome"], "cancelled");
    assert_eq!(dropped["stage"], "listener_cancelled");

    tokio::time::advance(Duration::from_secs(1)).await;
    pending().finish(Some(&limited), "renewal", None);
    assert_eq!(
        lane.last_heartbeat_receipt.lock().unwrap().take().unwrap()["reason"],
        "rate_limited"
    );
}
