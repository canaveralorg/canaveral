use super::*;
use canaveral_domain::network::{ProjectEndpoint, ProjectEndpointSnapshot, ProjectNetworkSlice};
use std::collections::{BTreeMap, VecDeque};

pub(super) const READ_BOUND: Duration = Duration::from_secs(2);
pub(super) const READ_PERIOD: Duration = Duration::from_millis(700);
const READ_NS: u64 = READ_PERIOD.as_nanos() as u64;
const WITHDRAW_NS: u64 = 3_000_000_000;
const WINDOW_NS: u64 = 5_000_000_000;
/// How long a read sent while the page was current holds that page for
/// the host's own replicas before its failure is recorded: its bound, plus
/// a read period for the worker to apply the timeout.
const AWAIT_NS: u64 = READ_BOUND.as_nanos() as u64 + READ_NS;
const REQUESTS: usize = 64;

/// Every execution can initiate a read, but all executions share one
/// schedule per project and one rolling send budget per host.
#[derive(Default)]
pub(super) struct Projects {
    boot: Option<Uuid>,
    sent: VecDeque<(Instant, ProjectScope)>,
    pub(super) by_project: BTreeMap<ProjectScope, Evidence>,
}

impl Projects {
    pub(super) fn begin(&mut self, project: ProjectScope, boot: Uuid, now: Instant) -> bool {
        if self.boot != Some(boot) {
            *self = Self {
                boot: Some(boot),
                ..Self::default()
            };
        }
        self.sent
            .retain(|(sent, _)| now.0.saturating_sub(sent.0) < WINDOW_NS);
        if self.sent.len() == REQUESTS
            || self
                .sent
                .iter()
                .any(|(sent, scope)| *scope == project && now.0.saturating_sub(sent.0) < READ_NS)
        {
            return false;
        }
        self.sent.push_back((now, project));
        self.by_project.entry(project).or_default().begun(now);
        true
    }
}

/// A refusal of the current consumer must never mute other members of
/// the project. Clock and snapshot integrity refusals remain project-wide.
pub(super) fn consumer_refused(error: &Failure) -> bool {
    matches!(
        error,
        Failure::Api(
            ErrorCode::NotFound | ErrorCode::PermanentReportAuthority | ErrorCode::StaleIncarnation
        )
    )
}

#[derive(Default)]
pub(super) struct Evidence {
    // A reply from an older in-flight request never invalidates fresh evidence.
    sent: Option<Instant>,
    floor: Option<(Cursor, Timestamp)>,
    sampled: Option<Instant>,
    clock_seen: Option<Instant>,
    until: Option<Instant>,
    page: Option<ProjectEndpointSnapshot>,
    /// Every read since `page` failed in transit, so control has not
    /// answered since it committed that page.
    cut_off: bool,
    /// Why no current evidence answers, once the last page has lapsed.
    lapse: Lapse,
    /// When each read control has not yet answered was sent. Until such a
    /// read is answered or recorded as failed, control has not answered
    /// since the page either.
    pending: VecDeque<Instant>,
}

/// Why a host's own replica is not answered, as `host_executor_local_name_withdrawn`
/// names it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Lapse {
    /// No current evidence and no answer from control to keep using.
    #[default]
    ReadFailed,
    /// Control's current page does not list the replica: its readiness
    /// lapsed or control withdrew it.
    RowAbsent,
    /// The committed clock stopped advancing.
    ClockStalled,
    /// A read came back too slowly or older than one already seen.
    SlowRead,
    /// The supervision loop no longer confirms the task.
    SupervisionLapsed,
    /// The attachment's kernel deadline passed: the hold through a cut ends
    /// here, with the host's network authority.
    AttachmentDeadline,
}

impl Lapse {
    pub(super) const fn cause(self) -> &'static str {
        match self {
            Self::ReadFailed => "read_failed",
            Self::RowAbsent => "row_absent",
            Self::ClockStalled => "clock_stalled",
            Self::SlowRead => "slow_read",
            Self::SupervisionLapsed => "supervision_lapsed",
            Self::AttachmentDeadline => "attachment_deadline",
        }
    }
}

/// Whether a read failed in transit, before control could answer. Only
/// these keep the last committed page for the host's own replicas.
fn in_transit(error: &Failure) -> bool {
    matches!(
        error,
        Failure::Network
            | Failure::Api(ErrorCode::ControlLeaderRequired)
            | Failure::Api(ErrorCode::Unavailable)
    )
}

impl Evidence {
    /// A read was sent at `sent`.
    pub(super) fn begun(&mut self, sent: Instant) {
        self.pending
            .retain(|pending| sent.0.saturating_sub(pending.0) < AWAIT_NS);
        if self.pending.len() < REQUESTS {
            self.pending.push_back(sent);
        }
    }

    pub(super) fn set(&mut self, page: ProjectEndpointSnapshot, sent: Instant, received: Instant) {
        self.pending.retain(|pending| *pending > sent);
        if self.sent.is_some_and(|previous| sent <= previous) {
            return;
        }
        // Control answered: whatever it says now governs at once.
        self.cut_off = false;
        self.sent = Some(sent);
        let version = (page.revision, page.clock);
        if self
            .floor
            .is_some_and(|(revision, clock)| revision > page.revision || clock > page.clock)
            || received.0.saturating_sub(sent.0) > READ_BOUND.as_nanos() as u64
        {
            self.until = None;
            self.page = None;
            self.lapse = Lapse::SlowRead;
            return;
        }
        let Some((revision, clock)) = self.floor.replace(version) else {
            // Require a sample that proves the logical clock advances.
            self.clock_seen = Some(sent);
            return;
        };
        if page.clock > clock {
            let previous = self.clock_seen.replace(sent).unwrap_or(sent);
            let elapsed = sent.0.saturating_sub(previous.0);
            let clock_bound = page
                .clock
                .saturating_sub(clock)
                .saturating_add(u64::from(CLOCK_TICK_CAP))
                .saturating_mul(1_000_000_000);
            if elapsed > clock_bound {
                self.until = None;
                self.page = None;
                self.lapse = Lapse::ClockStalled;
                return;
            }
        }
        let Some(progress) = self.clock_seen else {
            return;
        };
        let until = Instant(
            sent.0
                .saturating_add(WITHDRAW_NS)
                .min(progress.0.saturating_add(WINDOW_NS)),
        );
        self.until = if version == (revision, clock) {
            self.until.map(|previous| previous.min(until))
        } else {
            self.sampled = Some(sent);
            Some(until)
        };
        self.page = Some(page);
        self.lapse = Lapse::ReadFailed;
    }

    pub(super) fn failed(&mut self, sent: Instant, error: &Failure) {
        self.pending.retain(|pending| *pending != sent);
        if self.sent.is_some_and(|previous| sent <= previous) {
            return;
        }
        // A refusal, rate limit or other reply is control answering. Only a
        // failure in transit keeps the cut-off page.
        self.cut_off = in_transit(error);
        self.lapse = Lapse::ReadFailed;
        if !consumer_refused(error)
            && !matches!(
                error,
                Failure::Network
                    | Failure::Api(
                        ErrorCode::ControlLeaderRequired
                            | ErrorCode::Unavailable
                            | ErrorCode::RateLimited
                    )
            )
        {
            self.sent = Some(sent);
            self.until = None;
            self.page = None;
        }
    }

    pub(super) fn snapshot(&self, now: Instant) -> Option<&ProjectEndpointSnapshot> {
        (now < self.until?).then_some(self.page.as_ref()?)
    }

    pub(super) fn live(
        &self,
        now: Instant,
        service: Uuid,
        replica: Option<u16>,
    ) -> impl Iterator<Item = &ProjectEndpoint> {
        let page = self.snapshot(now);
        page.into_iter().flat_map(move |page| {
            let sent = self.sampled.unwrap_or(now).0;
            rows(page, service, replica).filter(move |row| {
                let seconds = row
                    .valid_until
                    .saturating_sub(page.clock)
                    .saturating_sub(SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS);
                now.0 < sent.saturating_add(seconds.saturating_mul(1_000_000_000))
            })
        })
    }

    /// The last committed page while every read since it failed in transit,
    /// or while a read sent before it lapsed is still unanswered within its
    /// bound: until that read's failure is recorded, control has not
    /// answered either. Its rows serve only the host's own replicas, bounded
    /// by their supervision and attachment deadlines instead of their
    /// lifetimes.
    pub(super) fn cut_off(&self, now: Instant) -> Option<&ProjectEndpointSnapshot> {
        let awaiting = self.until.is_some_and(|until| {
            self.pending.iter().any(|sent| {
                *sent < until
                    && self.sent.is_none_or(|answered| *sent > answered)
                    && now.0 < sent.0.saturating_add(AWAIT_NS)
            })
        });
        self.page.as_ref().filter(|_| self.cut_off || awaiting)
    }
}

/// The rows of a page for a service name, or for one replica's name.
fn rows(
    page: &ProjectEndpointSnapshot,
    service: Uuid,
    replica: Option<u16>,
) -> impl Iterator<Item = &ProjectEndpoint> {
    let first = page
        .endpoints
        .partition_point(|row| row.service_id < service);
    page.endpoints[first..]
        .iter()
        .take_while(move |row| row.service_id == service)
        .filter(move |row| replica.is_none_or(|replica| row.replica == replica))
}

/// How long the resolver may answer for a replica this host runs: the
/// supervision loop's own bound (3 s after it last saw the task, or a
/// shorter probe window), never past the attachment's kernel deadline.
pub(super) fn local_bound(supervision: Option<Instant>, attachment: Instant) -> Option<Instant> {
    supervision.map(|until| until.min(attachment))
}

/// The answer for one name: handles of this host's own replicas that `own`
/// still confirms, and addresses of other hosts' replicas that `reachable`
/// admits. Current evidence answers both. While reads fail in transit, the
/// cut-off page answers only this host's own replicas, never remote ones.
/// `None` is SERVFAIL.
pub(super) fn resolve<H>(
    evidence: &Evidence,
    now: Instant,
    node: NodeActor,
    service: Uuid,
    replica: Option<u16>,
    own: impl Fn(&ProjectEndpoint) -> Option<H>,
    reachable: impl Fn(&ProjectNetworkSlice) -> bool,
) -> Option<(Vec<H>, Vec<std::net::Ipv4Addr>)> {
    let (page, rows, current): (_, Vec<_>, _) = match evidence.snapshot(now) {
        Some(page) => (page, evidence.live(now, service, replica).collect(), true),
        None => {
            let page = evidence.cut_off(now)?;
            (page, rows(page, service, replica).collect(), false)
        }
    };
    let mut local = Vec::new();
    let mut remote = Vec::new();
    for row in rows {
        let slice = page.slices.iter().find(|slice| owns(slice, row.address))?;
        if slice.node == node {
            local.extend(own(row));
        } else if current && reachable(slice) {
            remote.push(row.address);
        }
    }
    Some((local, remote))
}

/// The service, and for a replica name its replica, that a project DNS name
/// denotes. Control issues exactly two shapes: `svc-<service ID>` for a
/// service and `svc-<service ID>-<replica>` for one of its replicas, with the
/// ID as a lowercase hyphenated UUID and the replica in decimal without
/// leading zeros, below [`MAX_SERVICE_REPLICAS`]. The resolver has already
/// lowercased the label and stripped either zone. `None` means no
/// installation can ever publish a record under this name. Any other ID,
/// another project's or one never issued, is a possible name.
pub(super) fn dns_target(name: &str) -> Option<(Uuid, Option<u16>)> {
    let (id, suffix) = name.strip_prefix("svc-")?.split_at_checked(36)?;
    let service = Uuid::try_parse(id).ok()?;
    if service.hyphenated().to_string() != id {
        return None;
    }
    if suffix.is_empty() {
        return Some((service, None));
    }
    let ordinal = suffix.strip_prefix('-')?;
    let replica: u16 = ordinal.parse().ok()?;
    (replica < MAX_SERVICE_REPLICAS && ordinal == replica.to_string())
        .then_some((service, Some(replica)))
}

/// The resolver's answer for one project name. A name control can never
/// issue is NXDOMAIN without consulting `records`, so it stays NXDOMAIN
/// while control is unreachable or the evidence has lapsed. For any other
/// name `records` answers as [`resolve`] does, and `None` stays SERVFAIL.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn dns_answer(
    name: &str,
    records: impl FnOnce(
        Uuid,
        Option<u16>,
    ) -> Option<(
        Vec<canaveral_network::AttachmentHandle>,
        Vec<std::net::Ipv4Addr>,
    )>,
) -> canaveral_network::ProjectAnswer {
    use canaveral_network::ProjectAnswer;
    let Some((service, replica)) = dns_target(name) else {
        return ProjectAnswer::Absent;
    };
    match records(service, replica) {
        Some((handles, remote)) => ProjectAnswer::Records(handles, remote),
        None => ProjectAnswer::Unavailable,
    }
}

/// The lapse to log once the attachment's kernel deadline has passed. The
/// resolver already stops there, because the local bound never runs past
/// it; this only names the end.
pub(super) fn past_deadline(deadline: Option<Instant>, now: Instant) -> Option<Lapse> {
    deadline
        .is_some_and(|deadline| now >= deadline)
        .then_some(Lapse::AttachmentDeadline)
}

/// Whether the resolver answers this host's own replica `work`, or why not.
pub(super) fn local_name(
    evidence: Option<&Evidence>,
    now: Instant,
    work: PermanentWork,
    local_until: Option<Instant>,
) -> Result<(), Lapse> {
    if !local_until.is_some_and(|until| now < until) {
        return Err(Lapse::SupervisionLapsed);
    }
    let evidence = evidence.ok_or(Lapse::ReadFailed)?;
    let listed = |row: &ProjectEndpoint| row.permit == work.permit.id;
    let present = if evidence.snapshot(now).is_some() {
        evidence
            .live(now, work.object.id, Some(work.replica))
            .any(listed)
    } else {
        let page = evidence.cut_off(now).ok_or(evidence.lapse)?;
        rows(page, work.object.id, Some(work.replica)).any(listed)
    };
    present.then_some(()).ok_or(Lapse::RowAbsent)
}

/// What the page [`local_name`] judged holds for a replica it refused as
/// [`Lapse::RowAbsent`]: `absent` (no row for the replica), `expired` (its
/// row, past the consumer margin on a current page) or `other_permit`.
/// It only describes the withdrawal in its log line and decides nothing.
pub(super) fn missing_row(
    evidence: &Evidence,
    now: Instant,
    work: PermanentWork,
) -> Option<&'static str> {
    let page = evidence.snapshot(now).or_else(|| evidence.cut_off(now))?;
    let row = rows(page, work.object.id, Some(work.replica)).next();
    Some(match row {
        None => "absent",
        Some(row) if row.permit == work.permit.id => "expired",
        Some(_) => "other_permit",
    })
}

/// The wire result is authenticated by placement TLS and nonce. Keep the
/// prefix projection unambiguous before using it for routes or DNS.
pub(super) fn valid(snapshot: &ProjectEndpointSnapshot) -> bool {
    let slices_valid = snapshot.slices.iter().enumerate().all(|(index, slice)| {
        let base = u32::from(slice.base);
        slice.prefix == 26
            && base & 63 == 0
            && !slice.empty
            && slice.generation != 0
            && snapshot.slices[..index]
                .iter()
                .all(|known| known.base != slice.base && known.node.node_id != slice.node.node_id)
    });
    let mut addresses = std::collections::BTreeSet::new();
    slices_valid
        && snapshot.endpoints.windows(2).all(|pair| {
            (pair[0].service_id, pair[0].replica) < (pair[1].service_id, pair[1].replica)
        })
        && snapshot.endpoints.iter().all(|row| {
            row.replica < MAX_SERVICE_REPLICAS
                && row.permit != 0
                && addresses.insert(row.address)
                && snapshot.slices.iter().any(|slice| owns(slice, row.address))
        })
}

/// Network's client for the project endpoint read: asks placement for the
/// snapshot of the consumer `work` as the enrolled host `expected`, and
/// accepts only a project endpoint reply that passes [`valid`].
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) async fn request(
    member: &member::MemberState,
    expected: SubjectId,
    work: PermanentWork,
) -> Result<ProjectEndpointSnapshot, Failure> {
    let (subject, key) = member.local_identity()?;
    if subject != expected {
        return Err(local("host_executor_enrolment_changed"));
    }
    let request = placement::Request::ProjectEndpoints {
        nonce: Uuid::new_v4(),
        consumer: work,
    };
    let (probe, _unused) = mesh::probe_channel();
    let reply = member::contact_placement(member, &key, request, probe).await?;
    let placement::Reply::ProjectEndpoints { snapshot, .. } = reply else {
        return Err(crypto_error());
    };
    if !valid(&snapshot) {
        return Err(crypto_error());
    }
    Ok(snapshot)
}

pub(super) fn owns(slice: &ProjectNetworkSlice, address: std::net::Ipv4Addr) -> bool {
    u32::from(address)
        .checked_sub(u32::from(slice.base))
        .is_some_and(|offset| (2..63).contains(&offset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn project(index: u128) -> ProjectScope {
        ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(index),
        }
    }

    fn page(clock: u64, revision: u64, valid_until: u64) -> ProjectEndpointSnapshot {
        ProjectEndpointSnapshot {
            version: 1,
            project: project(1),
            revision: Cursor(revision),
            clock,
            slices: vec![ProjectNetworkSlice {
                node: NodeActor {
                    node_id: Uuid::from_u128(2),
                    incarnation: 1,
                },
                generation: 1,
                base: Ipv4Addr::new(10, 128, 0, 0),
                prefix: 26,
                empty: false,
                routed: true,
            }],
            endpoints: vec![ProjectEndpoint {
                service_id: Uuid::from_u128(3),
                replica: 0,
                permit: 3,
                address: Ipv4Addr::new(10, 128, 0, 2),
                valid_until,
            }],
        }
    }

    fn time(ms: u64) -> Instant {
        Instant(ms * 1_000_000)
    }

    #[test]
    fn project_evidence_never_extends_a_stalled_or_replayed_snapshot() {
        let mut evidence = Evidence::default();
        let name = Uuid::from_u128(3);
        evidence.set(page(10, 1, 25), time(0), time(0));
        assert_eq!(evidence.live(time(0), name, None).count(), 0);
        // Only a second of authority remains after the consumer margin.
        evidence.set(page(11, 2, 23), time(700), time(701));
        assert_eq!(evidence.live(time(1699), name, None).count(), 1);
        evidence.set(page(11, 2, 23), time(1400), time(1401));
        assert_eq!(evidence.live(time(1700), name, None).count(), 0);
        evidence.set(page(12, 3, 37), time(2100), time(2101));
        evidence.failed(time(1400), &Failure::Api(ErrorCode::NotFound));
        evidence.failed(time(2800), &Failure::Api(ErrorCode::NotFound));
        evidence.failed(time(3500), &Failure::Network);
        assert_eq!(evidence.live(time(5099), name, None).count(), 1);
        assert_eq!(evidence.live(time(5100), name, None).count(), 0);
        for (tick, send) in [(4, 4200), (5, 4900), (6, 5600), (7, 6300)] {
            evidence.set(page(12, tick, 37), time(send), time(send + 1));
        }
        assert_eq!(evidence.live(time(7099), name, None).count(), 1);
        assert_eq!(evidence.live(time(7100), name, None).count(), 0);
        evidence.set(page(13, 8, 38), time(7000), time(7001));
        evidence.failed(
            time(7700),
            &Failure::Api(ErrorCode::ServiceClockUnavailable),
        );
        assert_eq!(evidence.live(time(7800), name, None).count(), 0);
    }

    /// With `validUntil` far away, the snapshot's own bound is what limits
    /// it: a replay of the same revision and clock keeps the earlier bound
    /// instead of starting a new three seconds from its own send time.
    #[test]
    fn a_replayed_snapshot_keeps_its_first_bound() {
        let mut evidence = Evidence::default();
        evidence.set(page(10, 1, 1000), time(0), time(0));
        evidence.set(page(11, 2, 1000), time(700), time(701));
        evidence.set(page(11, 2, 1000), time(1400), time(1401));
        assert!(evidence.snapshot(time(3699)).is_some());
        assert!(evidence.snapshot(time(3700)).is_none());
    }

    #[test]
    fn duplicate_replicas_and_ambiguous_slices_fail_closed() {
        let mut page = page(10, 1, 35);
        assert!(valid(&page));
        let row = page.endpoints[0];
        page.endpoints.push(row);
        assert!(!valid(&page));
        page.endpoints.pop();
        // Two replicas answered with one address.
        page.endpoints.push(ProjectEndpoint { replica: 1, ..row });
        assert!(!valid(&page));
        page.endpoints.pop();
        let slice = page.slices[0];
        page.slices.push(slice);
        assert!(!valid(&page));
        page.slices.pop();
        page.endpoints[0].address = Ipv4Addr::new(10, 128, 0, 64);
        assert!(!valid(&page));
    }

    #[test]
    fn budget_is_shared_across_execution_handover_and_project_churn() {
        let mut projects = Projects::default();
        projects.by_project.insert(project(1), Evidence::default());
        assert_eq!(projects.by_project.len(), 1);
        let boot = Uuid::from_u128(7);
        for step in 0..8 {
            for id in 1..=8 {
                let now = time(step * 700);
                assert!(projects.begin(project(id), boot, now));
                assert!(!projects.begin(project(id), boot, now));
            }
        }
        assert!(!projects.begin(project(9), boot, time(4999)));
        assert!(projects.begin(project(9), boot, time(5000)));
        assert!(!projects.begin(project(9), boot, time(5699)));
        assert!(projects.begin(project(9), boot, time(5700)));
    }

    const OWN: NodeActor = NodeActor {
        node_id: Uuid::from_u128(2),
        incarnation: 1,
    };
    /// The supervision loop's documented bound: 3 s after it last saw the task.
    const SUPERVISION_MS: u64 = 3_000;

    /// `page` with a second host's replica beside this host's own.
    fn shared(clock: u64, revision: u64, own_row: bool) -> ProjectEndpointSnapshot {
        let mut page = page(clock, revision, clock + 1000);
        page.slices.push(ProjectNetworkSlice {
            node: NodeActor {
                node_id: Uuid::from_u128(4),
                incarnation: 1,
            },
            base: Ipv4Addr::new(10, 128, 0, 64),
            ..page.slices[0]
        });
        page.endpoints.push(ProjectEndpoint {
            service_id: Uuid::from_u128(3),
            replica: 1,
            permit: 5,
            address: Ipv4Addr::new(10, 128, 0, 66),
            valid_until: clock + 1000,
        });
        if !own_row {
            page.endpoints.remove(0);
        }
        page
    }

    fn work() -> PermanentWork {
        PermanentWork {
            object: Object {
                collection: Collection::Permanent {
                    resource_kind: PermanentKind::Service,
                    project: project(1),
                },
                id: Uuid::from_u128(3),
            },
            replica: 0,
            permit: ReportPermit {
                id: 3,
                reservation_revision: Some(1),
                protection: PermanentProtection::Local,
                node: OWN,
                generation: 1,
            },
        }
    }

    /// The service name's answer when this host's replica is confirmed
    /// until `local_until`: its own permits, and remote addresses.
    fn answer(
        evidence: &Evidence,
        now: Instant,
        local_until: Option<Instant>,
    ) -> Option<(Vec<u64>, Vec<Ipv4Addr>)> {
        resolve(
            evidence,
            now,
            OWN,
            Uuid::from_u128(3),
            None,
            |row| (local_until.is_some_and(|until| now < until)).then_some(row.permit),
            |_| true,
        )
    }

    /// Two reads that prove the clock advances, then every read fails in
    /// transit for a minute, each kind in turn.
    fn cut_off_at_one_second() -> Evidence {
        let mut evidence = Evidence::default();
        evidence.set(shared(10, 1, true), time(0), time(1));
        evidence.set(shared(11, 2, true), time(700), time(701));
        let failures = [
            Failure::Network,
            Failure::Api(ErrorCode::ControlLeaderRequired),
            Failure::Api(ErrorCode::Unavailable),
        ];
        for (index, sent) in (1400..60_000).step_by(700).enumerate() {
            evidence.failed(time(sent), &failures[index % failures.len()]);
        }
        evidence
    }

    #[test]
    fn a_cut_off_host_keeps_its_own_running_replica_and_no_remote_one() {
        let evidence = cut_off_at_one_second();
        let now = time(30_000);
        assert!(evidence.snapshot(now).is_none());
        let running = Some(time(30_000 + SUPERVISION_MS));
        assert_eq!(answer(&evidence, now, running), Some((vec![3], vec![])));
        assert_eq!(local_name(Some(&evidence), now, work(), running), Ok(()));
        // While evidence was current the remote replica was answered too.
        let mut current = Evidence::default();
        current.set(shared(10, 1, true), time(0), time(1));
        current.set(shared(11, 2, true), time(700), time(701));
        assert_eq!(
            answer(&current, time(800), running),
            Some((vec![3], vec![Ipv4Addr::new(10, 128, 0, 66)]))
        );
        // Any reply from control ends the cut-off answer at once.
        for reply in [
            Failure::Api(ErrorCode::RateLimited),
            Failure::Api(ErrorCode::NotFound),
            Failure::Api(ErrorCode::ServiceClockUnavailable),
        ] {
            let mut answered = cut_off_at_one_second();
            answered.failed(time(60_200), &reply);
            let running = Some(time(60_300 + SUPERVISION_MS));
            assert_eq!(answer(&answered, time(60_300), running), None, "{reply:?}");
            assert_eq!(
                local_name(Some(&answered), time(60_300), work(), running),
                Err(Lapse::ReadFailed)
            );
        }
    }

    /// Exactly the names control issues are possible: both shapes, for
    /// every ID and every replica below the bound. Nothing else is, even
    /// where the label would parse loosely.
    #[test]
    fn a_dns_name_is_possible_only_in_the_shapes_control_issues() {
        let id = Uuid::from_u128(0x0123_4567_0123_4567_89ab_0123_4567_89ab);
        for service in [
            id,
            Uuid::nil(),
            Uuid::from_u128(u128::MAX),
            Uuid::from_u128(3),
            Uuid::new_v4(),
        ] {
            // The formats the worker attaches and the domain publishes.
            assert_eq!(dns_target(&format!("svc-{service}")), Some((service, None)));
            for replica in 0..MAX_SERVICE_REPLICAS {
                assert_eq!(
                    dns_target(&format!("svc-{service}-{replica}")),
                    Some((service, Some(replica)))
                );
            }
        }
        let hyphenated = id.to_string();
        let moved_hyphen = format!(
            "{}-{}",
            &hyphenated[..7],
            hyphenated[7..].replacen('-', "", 1)
        );
        assert_eq!(moved_hyphen.len(), 36);
        for name in [
            String::new(),
            "web".into(),
            "svc".into(),
            "svc-".into(),
            "svc-web".into(),
            "canaveral-ingress".into(),
            format!("ingress-{}", id.simple()),
            format!("svc-{}", id.simple()),
            format!("svc-{}0000", id.simple()),
            format!("svc-{}", hyphenated.to_uppercase()),
            format!("svc-{moved_hyphen}"),
            format!("svc-{}", &hyphenated[..35]),
            format!("svc-{}g", &hyphenated[..35]),
            format!("svc-{}", hyphenated.replace('-', "x")),
            format!("svc-{id}-"),
            format!("svc-{id}-{MAX_SERVICE_REPLICAS}"),
            format!("svc-{id}-65535"),
            format!("svc-{id}-65536"),
            format!("svc-{id}-00"),
            format!("svc-{id}-01"),
            format!("svc-{id}-+1"),
            format!("svc-{id}--1"),
            format!("svc-{id}-1-2"),
            format!("svc-{id}-1a"),
            format!("svc-{id}x"),
            format!("svc-{id}0"),
            format!("svc-svc-{id}"),
            format!("x-svc-{id}"),
            format!("{id}"),
        ] {
            assert_eq!(dns_target(&name), None, "{name}");
        }
    }

    /// A name control can never issue is NXDOMAIN without consulting the
    /// evidence, so control being unreachable, a lapsed or refused read and
    /// a cut-off page all leave it NXDOMAIN. A possible name, including a
    /// foreign ID current evidence does not list, keeps the answer it had:
    /// records, `Records` with nothing in them (which the resolver answers
    /// SERVFAIL) or `Unavailable`.
    #[test]
    fn only_an_impossible_name_is_absent_whatever_the_evidence() {
        use canaveral_network::{AttachmentHandle, ProjectAnswer};
        let service = Uuid::from_u128(3);
        let foreign = Uuid::from_u128(9);
        let remote = Ipv4Addr::new(10, 128, 0, 66);
        let impossible = [
            "web".to_owned(),
            "canaveral-ingress".to_owned(),
            format!("svc-{service}-{MAX_SERVICE_REPLICAS}"),
            format!("svc-{service}-01"),
        ];
        let answer = |evidence: Option<&Evidence>, now: Instant, name: &str| {
            dns_answer(name, |service, replica| {
                resolve(
                    evidence?,
                    now,
                    OWN,
                    service,
                    replica,
                    |_| None::<AttachmentHandle>,
                    |_| true,
                )
            })
        };
        let records = |remote: &[Ipv4Addr]| ProjectAnswer::Records(Vec::new(), remote.to_vec());
        for name in &impossible {
            assert_eq!(
                dns_answer(name, |_, _| unreachable!("{name} needs no evidence")),
                ProjectAnswer::Absent
            );
        }
        assert_eq!(
            dns_answer(&format!("svc-{service}-1"), |found, replica| {
                assert_eq!((found, replica), (service, Some(1)));
                None
            }),
            ProjectAnswer::Unavailable
        );

        // Control never reached: no evidence at all.
        for name in [format!("svc-{service}"), format!("svc-{foreign}")] {
            assert_eq!(answer(None, time(0), &name), ProjectAnswer::Unavailable);
        }
        // Current evidence answers the remote replica; anything it does not
        // list is still only possible, never absent.
        let mut current = Evidence::default();
        current.set(shared(10, 1, false), time(0), time(1));
        current.set(shared(11, 2, false), time(700), time(701));
        let now = time(800);
        for name in [format!("svc-{service}"), format!("svc-{service}-1")] {
            assert_eq!(answer(Some(&current), now, &name), records(&[remote]));
        }
        for name in [
            format!("svc-{service}-0"),
            format!("svc-{service}-31"),
            format!("svc-{foreign}"),
            format!("svc-{foreign}-0"),
        ] {
            assert_eq!(answer(Some(&current), now, &name), records(&[]), "{name}");
        }
        // Cut off: the page answers only this host's own replicas.
        let cut = cut_off_at_one_second();
        assert_eq!(
            answer(Some(&cut), time(30_000), &format!("svc-{service}")),
            records(&[])
        );
        // Control answered with a refusal: the evidence has lapsed.
        let mut refused = cut_off_at_one_second();
        refused.failed(time(60_200), &Failure::Api(ErrorCode::NotFound));
        assert_eq!(
            answer(Some(&refused), time(60_300), &format!("svc-{service}")),
            ProjectAnswer::Unavailable
        );
        for evidence in [None, Some(&current), Some(&cut), Some(&refused)] {
            for name in &impossible {
                assert_eq!(
                    answer(evidence, time(30_000), name),
                    ProjectAnswer::Absent,
                    "{name}"
                );
            }
        }
    }

    /// The live cut: control's address dropped both ways. Reads go to a
    /// loopback listener that is bound but never accepts, so the kernel
    /// completes TCP and nothing ever answers. Each read runs on the real
    /// read thread under its real bound and is recorded as the worker
    /// records it; the host's own name outlives the page's 3 s window.
    #[test]
    fn a_read_control_never_answers_keeps_the_own_name_past_the_page_window() {
        let silent = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = silent.local_addr().unwrap();
        let mut evidence = Evidence::default();
        evidence.set(shared(10, 1, true), time(0), time(1));
        evidence.set(shared(11, 2, true), time(700), time(701));
        let evidence = Arc::new(std::sync::Mutex::new(evidence));
        let recorder = evidence.clone();
        let started = std::time::Instant::now();
        let (failures, failed) = std::sync::mpsc::channel();
        let mut reads = 0;
        let thread = threads::spawn_reads(
            Arc::new(threads::io_runtime().unwrap()),
            READ_BOUND,
            READ_PERIOD,
            move || {
                let sent = time(1_400 + started.elapsed().as_millis() as u64);
                Ok((sent, async move {
                    let mut stream = tokio::net::TcpStream::connect(address)
                        .await
                        .map_err(|_| Failure::Api(ErrorCode::NotFound))?;
                    let mut byte = [0];
                    tokio::io::AsyncReadExt::read(&mut stream, &mut byte)
                        .await
                        .map_err(|_| Failure::Api(ErrorCode::NotFound))?;
                    Ok::<ProjectEndpointSnapshot, Failure>(shared(12, 3, false))
                }))
            },
            move |result| {
                let (sent, outcome) = result.expect("read built");
                let error = outcome.expect_err("control never answers");
                recorder.lock().unwrap().failed(sent, &error);
                failures.send(error).unwrap();
                reads += 1;
                reads < 3
            },
        )
        .unwrap();
        for _ in 0..3 {
            let error = failed.recv_timeout(Duration::from_secs(30)).unwrap();
            assert!(matches!(error, Failure::Network), "{error:?}");
        }
        assert_eq!(thread.join().unwrap(), Some(()));
        drop(silent);
        // Three bounded reads took at least 6 s: the last page, sent at
        // 0.7 s, lapsed at 3.7 s, and the own name is still answered.
        let evidence = evidence.lock().unwrap();
        let now = time(1_400 + started.elapsed().as_millis() as u64);
        assert!(now > time(3_700));
        assert!(evidence.snapshot(now).is_none());
        let running = Some(Instant(now.0 + SUPERVISION_MS * 1_000_000));
        assert_eq!(local_name(Some(&evidence), now, work(), running), Ok(()));
        assert_eq!(answer(&evidence, now, running), Some((vec![3], vec![])));
    }

    /// A blackhole starts just after the last answer. The page's window
    /// ends 3 s after the first sample of its version, before the read
    /// already in flight reaches its 2 s bound. Until that read's failure is
    /// recorded, control has not answered it either, so the own name holds
    /// through the gap, and the recorded failure carries the hold on. A
    /// read whose failure never arrives stops holding after its bound and
    /// one read period.
    #[test]
    fn the_own_name_holds_until_the_first_read_into_a_blackhole_is_recorded() {
        let silent = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = silent.local_addr().unwrap();
        let scope = project(1);
        let boot = Uuid::from_u128(9);
        let mut projects = Projects::default();
        for (sent, clock, revision) in [(0, 10, 1), (700, 11, 2), (1_400, 11, 2)] {
            assert!(projects.begin(scope, boot, time(sent)));
            projects.by_project.get_mut(&scope).unwrap().set(
                shared(clock, revision, true),
                time(sent),
                time(sent + 1),
            );
        }
        // The version did not change at 1.4 s, so the page lapses at 3.7 s.
        assert!(projects.by_project[&scope].snapshot(time(3_699)).is_some());
        assert!(projects.by_project[&scope].snapshot(time(3_700)).is_none());
        let projects = Arc::new(std::sync::Mutex::new(projects));
        let (reader, recorder) = (projects.clone(), projects.clone());
        let (began, begun) = std::sync::mpsc::channel();
        let (failures, failed) = std::sync::mpsc::channel();
        let thread = threads::spawn_reads(
            Arc::new(threads::io_runtime().unwrap()),
            READ_BOUND,
            READ_PERIOD,
            move || {
                // Sent at 2.1 s, while the page is still current.
                let sent = time(2_100);
                assert!(reader.lock().unwrap().begin(scope, boot, sent));
                began.send(()).unwrap();
                Ok((sent, async move {
                    let mut stream = tokio::net::TcpStream::connect(address)
                        .await
                        .map_err(|_| Failure::Api(ErrorCode::NotFound))?;
                    let mut byte = [0];
                    tokio::io::AsyncReadExt::read(&mut stream, &mut byte)
                        .await
                        .map_err(|_| Failure::Api(ErrorCode::NotFound))?;
                    Ok::<ProjectEndpointSnapshot, Failure>(shared(12, 3, false))
                }))
            },
            move |result| {
                let (sent, outcome) = result.expect("read built");
                let error = outcome.expect_err("control never answers");
                let mut projects = recorder.lock().unwrap();
                projects
                    .by_project
                    .get_mut(&scope)
                    .unwrap()
                    .failed(sent, &error);
                failures.send(error).unwrap();
                false
            },
        )
        .unwrap();
        begun.recv_timeout(Duration::from_secs(30)).unwrap();
        let running = |now: Instant| Some(Instant(now.0 + SUPERVISION_MS * 1_000_000));
        {
            // The read is in flight and its failure not yet recorded: the
            // recorder takes this lock before it records anything.
            let projects = projects.lock().unwrap();
            let evidence = &projects.by_project[&scope];
            assert!(failed.try_recv().is_err());
            for now in [time(3_700), time(4_100), time(4_799)] {
                assert!(evidence.snapshot(now).is_none());
                assert_eq!(
                    local_name(Some(evidence), now, work(), running(now)),
                    Ok(()),
                    "{now:?}"
                );
                assert_eq!(answer(evidence, now, running(now)), Some((vec![3], vec![])));
            }
            // A failure that never arrives stops holding the name.
            assert_eq!(
                local_name(Some(evidence), time(4_800), work(), running(time(4_800))),
                Err(Lapse::ReadFailed)
            );
        }
        let error = failed.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(error, Failure::Network), "{error:?}");
        assert_eq!(thread.join().unwrap(), Some(()));
        drop(silent);
        // The recorded failure keeps the cut-off page for the own name.
        let projects = projects.lock().unwrap();
        let evidence = &projects.by_project[&scope];
        assert!(evidence.pending.is_empty());
        for now in [time(4_100), time(4_800), time(10_000)] {
            assert_eq!(
                local_name(Some(evidence), now, work(), running(now)),
                Ok(()),
                "{now:?}"
            );
        }
    }

    /// A read sent after the page lapsed holds nothing, and an answer that
    /// keeps the version unchanged ends the hold at once: a stalled clock
    /// still withdraws the name.
    #[test]
    fn only_a_read_sent_while_the_page_was_current_holds_it() {
        let scope = project(1);
        let boot = Uuid::from_u128(9);
        let mut projects = Projects::default();
        for (sent, clock, revision) in [(0, 10, 1), (700, 11, 2), (1_400, 11, 2)] {
            assert!(projects.begin(scope, boot, time(sent)));
            projects.by_project.get_mut(&scope).unwrap().set(
                shared(clock, revision, true),
                time(sent),
                time(sent + 1),
            );
        }
        let running = |now: Instant| Some(Instant(now.0 + SUPERVISION_MS * 1_000_000));
        assert!(projects.begin(scope, boot, time(3_800)));
        let evidence = &projects.by_project[&scope];
        assert_eq!(
            local_name(Some(evidence), time(3_900), work(), running(time(3_900))),
            Err(Lapse::ReadFailed)
        );
        let mut projects = Projects::default();
        for (sent, clock, revision) in [(0, 10, 1), (700, 11, 2), (1_400, 11, 2)] {
            assert!(projects.begin(scope, boot, time(sent)));
            projects.by_project.get_mut(&scope).unwrap().set(
                shared(clock, revision, true),
                time(sent),
                time(sent + 1),
            );
        }
        assert!(projects.begin(scope, boot, time(2_100)));
        let evidence = projects.by_project.get_mut(&scope).unwrap();
        assert_eq!(
            local_name(Some(evidence), time(3_900), work(), running(time(3_900))),
            Ok(())
        );
        // Control answers with the same version: the hold ends.
        evidence.set(shared(11, 2, true), time(2_100), time(3_950));
        assert_eq!(
            local_name(Some(evidence), time(4_000), work(), running(time(4_000))),
            Err(Lapse::ReadFailed)
        );
    }

    #[test]
    fn a_withdrawal_committed_during_the_cut_governs_on_the_first_read() {
        let mut evidence = cut_off_at_one_second();
        let running = Some(time(61_000 + SUPERVISION_MS));
        assert_eq!(answer(&evidence, time(60_500), running).unwrap().0, [3]);
        // Control's clock kept ticking; its page no longer lists the replica.
        evidence.set(shared(70, 90, false), time(60_600), time(60_601));
        assert_eq!(
            answer(&evidence, time(60_700), running).unwrap().0,
            [0u64; 0]
        );
        assert_eq!(
            local_name(Some(&evidence), time(60_700), work(), running),
            Err(Lapse::RowAbsent)
        );
        // A later cut keeps the newer page, which still omits it.
        evidence.failed(time(61_300), &Failure::Network);
        assert_eq!(
            answer(&evidence, time(65_000), running).unwrap().0,
            [0u64; 0]
        );
    }

    /// The own name across a 10 s cut, from the evidence alone. The last
    /// running report before the cut committed at clock 100, so its row is
    /// valid until 125, and an accepted sample leaves a consumer 14 s of it.
    /// Control's clock ticks once a second and reads go out every 700 ms;
    /// those sent during the cut fail in transit. During the cut the page
    /// cut off at 2 s answers the own replica whatever the row's lifetime.
    /// Once control answers, the row's lifetime governs again: without a
    /// newer report the name ends 14 s after the last one, as on every
    /// other host (`row_absent`), and a report that commits in time keeps
    /// it without a gap. The withdrawal after a short cut is therefore the
    /// freshness rule; only reporting sooner after the path returns avoids
    /// it.
    #[test]
    fn after_a_cut_the_own_name_lasts_fourteen_seconds_from_the_last_report() {
        let (cut, restored) = (2_000, 12_000);
        // When control commits the next report, if it does: until then the
        // row keeps the lifetime of the report at clock 100.
        for next_report in [None, Some(12_400)] {
            let mut evidence = Evidence::default();
            // The name is first answered once a second read proves the
            // clock advances, before the cut.
            let mut answered = None;
            let mut withdrawn = None;
            for now in (0..20_000).step_by(100) {
                if now % 700 == 0 {
                    if (cut..restored).contains(&now) {
                        evidence.failed(time(now), &Failure::Network);
                    } else {
                        let clock = 100 + now / 1_000;
                        let reported = next_report.is_some_and(|at| now >= at);
                        let valid_until = if reported { 137 } else { 125 };
                        evidence.set(page(clock, clock, valid_until), time(now), time(now + 1));
                    }
                }
                let running = Some(time(now + SUPERVISION_MS));
                let name = local_name(Some(&evidence), time(now), work(), running);
                if answered.is_none() && name.is_ok() {
                    answered = Some(now);
                } else if answered.is_some() && withdrawn.is_none() && name.is_err() {
                    withdrawn = Some((now, name));
                }
            }
            assert_eq!(answered, Some(1_400));
            match next_report {
                None => assert_eq!(withdrawn, Some((14_000, Err(Lapse::RowAbsent)))),
                Some(_) => assert_eq!(withdrawn, None),
            }
        }
    }

    #[test]
    fn an_absent_row_is_told_apart_from_an_expired_or_replaced_one() {
        let running = Some(time(1_400 + SUPERVISION_MS));
        let mut replaced = page(11, 2, 1000);
        replaced.endpoints[0].permit = 4;
        let mut absent = page(11, 2, 1000);
        absent.endpoints.clear();
        // At clock 11 a row valid until 21 has nothing left after the margin.
        for (second, row) in [
            (absent, "absent"),
            (page(11, 2, 21), "expired"),
            (replaced, "other_permit"),
        ] {
            let mut evidence = Evidence::default();
            evidence.set(page(10, 1, 1000), time(0), time(1));
            evidence.set(second, time(700), time(701));
            let now = time(1_400);
            assert_eq!(
                local_name(Some(&evidence), now, work(), running),
                Err(Lapse::RowAbsent),
                "{row}"
            );
            assert_eq!(missing_row(&evidence, now, work()), Some(row));
        }
    }

    #[test]
    fn the_attachment_deadline_ends_a_cut_off_name() {
        let evidence = cut_off_at_one_second();
        // No lease renewal reaches the cut-off host, so its attachment
        // deadline stays where the last renewal put it.
        let attachment = time(40_000);
        for second in 2..=45 {
            let now = time(second * 1000);
            let local_until = local_bound(Some(time(second * 1000 + SUPERVISION_MS)), attachment);
            let answered = answer(&evidence, now, local_until).unwrap().0;
            if now < attachment {
                assert_eq!(answered, [3], "{second}");
                assert_eq!(
                    local_name(Some(&evidence), now, work(), local_until),
                    Ok(())
                );
                assert_eq!(past_deadline(Some(attachment), now), None);
            } else {
                assert!(answered.is_empty(), "{second}");
                assert_eq!(
                    local_name(Some(&evidence), now, work(), local_until),
                    Err(Lapse::SupervisionLapsed)
                );
                // The end of the hold is named by its deadline cause.
                assert_eq!(
                    past_deadline(Some(attachment), now),
                    Some(Lapse::AttachmentDeadline)
                );
                assert_eq!(Lapse::AttachmentDeadline.cause(), "attachment_deadline");
            }
        }
        assert_eq!(past_deadline(Some(attachment), time(39_999)), None);
        assert_eq!(
            past_deadline(Some(attachment), attachment),
            Some(Lapse::AttachmentDeadline)
        );
        assert_eq!(past_deadline(None, time(90_000)), None);
    }

    #[test]
    fn a_dead_supervision_loop_ends_a_cut_off_name_within_three_seconds() {
        // The causes are the documented names.
        assert_eq!(
            [
                Lapse::ReadFailed,
                Lapse::RowAbsent,
                Lapse::ClockStalled,
                Lapse::SlowRead,
                Lapse::SupervisionLapsed,
                Lapse::AttachmentDeadline,
            ]
            .map(Lapse::cause),
            [
                "read_failed",
                "row_absent",
                "clock_stalled",
                "slow_read",
                "supervision_lapsed",
                "attachment_deadline",
            ]
        );
        let evidence = cut_off_at_one_second();
        // The loop's last tick confirmed the task at 20 s, then it died.
        let local_until = local_bound(Some(time(20_000 + SUPERVISION_MS)), time(90_000));
        assert_eq!(answer(&evidence, time(22_999), local_until).unwrap().0, [3]);
        assert!(answer(&evidence, time(23_000), local_until)
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            local_name(Some(&evidence), time(23_000), work(), local_until),
            Err(Lapse::SupervisionLapsed)
        );
    }
}
