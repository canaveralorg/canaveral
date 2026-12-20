//! The detector's schedule on a paused clock, against a scripted store that
//! admits a loss only 105 s after the host's last heartbeat. The script
//! stands in for the store's guards; these tests prove only when the detector
//! asks and in what order.

use super::*;
use canaveral_domain::ProtectedHostLiveness;
use canaveral_store::replication::{PeerIdentity, Revision};
use std::sync::Mutex;

const ORIGIN: Uuid = Uuid::from_u128(872);
const HOST: NodeActor = NodeActor {
    node_id: Uuid::from_u128(40),
    incarnation: 1,
};
const EXECUTION: Uuid = Uuid::from_u128(41);
/// The store's minimum before it admits a loss: 90 s lease and 15 s margin.
const LOSS_ADMITTED: Duration = Duration::from_secs(105);
/// How long a write takes to commit.
const COMMIT: Duration = Duration::from_millis(20);

fn authority() -> LeaderCommandAuthority {
    LeaderCommandAuthority {
        leader: PeerIdentity {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
            epoch: 1,
        },
        term: 3,
        membership: Revision {
            term: 3,
            leader: Uuid::from_u128(2),
            index: 7,
        },
    }
}

fn profile() -> LossTimingProfile {
    LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredLab,
        evidence: "scripted cadence".into(),
        executions: Default::default(),
        mesh_drain: None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
    Prepare,
    Silence(u8),
    SilenceRefused,
    LossRefused,
    LossRecorded,
    DuplicateLoss,
    Step(ReplacementStep),
}

struct World {
    heartbeat: Due,
    prepare_delay: Duration,
    leader: bool,
    liveness: ProtectedHostLiveness,
    loss: bool,
    revoked: Option<Due>,
    mesh_readable: Duration,
    vms: u32,
    endless: bool,
    in_flight: u32,
    overlapped: bool,
    events: Vec<(Duration, Event)>,
}

struct Script(Mutex<World>);

impl Script {
    fn new(mesh_readable: Duration, vms: u32) -> Self {
        Self(Mutex::new(World {
            heartbeat: Due::now(),
            prepare_delay: Duration::ZERO,
            leader: true,
            liveness: ProtectedHostLiveness::default(),
            loss: false,
            revoked: None,
            mesh_readable,
            vms,
            endless: false,
            in_flight: 0,
            overlapped: false,
            events: Vec::new(),
        }))
    }

    fn with<T>(&self, change: impl FnOnce(&mut World) -> T) -> T {
        change(&mut self.0.lock().unwrap())
    }

    fn events(&self) -> Vec<(Duration, Event)> {
        self.with(|world| world.events.clone())
    }

    fn times(&self, wanted: Event) -> Vec<Duration> {
        self.events()
            .into_iter()
            .filter(|(_, event)| *event == wanted)
            .map(|(at, _)| at)
            .collect()
    }

    /// Hold the call open for a commit, failing if another call overlaps it.
    async fn commit(&self) {
        self.with(|world| {
            world.overlapped |= world.in_flight > 0;
            world.in_flight += 1;
        });
        tokio::time::sleep(COMMIT).await;
        self.with(|world| world.in_flight -= 1);
    }
}

impl World {
    fn record(&mut self, event: Event) {
        let at = Due::now() - self.heartbeat;
        self.events.push((at, event));
    }
}

impl Control for Script {
    async fn failover(&self) -> bool {
        true
    }

    async fn authority(&self) -> Option<LeaderCommandAuthority> {
        self.with(|world| world.leader).then(authority)
    }

    async fn barrier(&self, _: LeaderCommandAuthority) -> bool {
        self.with(|world| world.leader)
    }

    async fn prepare_wait(&self, expected: LeaderCommandAuthority) {
        assert_eq!(expected, authority());
        let delay = self.with(|world| {
            assert!(world.leader);
            world.record(Event::Prepare);
            world.prepare_delay
        });
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }

    async fn state(&self) -> Option<DetectorState> {
        self.with(|world| {
            let complete = world.revoked.is_some() && world.vms == 0 && !world.endless;
            let hosts = (!complete)
                .then_some(ProtectedHostObservation {
                    node: HOST,
                    execution: EXECUTION,
                    liveness: world.liveness,
                    host_only: true,
                    profile_covers_inventory: true,
                    loss_recorded: world.loss,
                    authority_closed: world.loss,
                })
                .into_iter()
                .collect();
            Some((hosts, Some(profile()), true))
        })
    }

    async fn propose(&self, proposed: LeaderCommandAuthority, command: Command) -> bool {
        self.commit().await;
        let Command::V2(CommandV2 { mutation, .. }) = command;
        self.with(|world| {
            if !world.leader || proposed != authority() {
                return false;
            }
            match mutation {
                Mutation::ObserveProtectedHostSilence { expected, .. } => {
                    if expected != world.liveness {
                        world.record(Event::SilenceRefused);
                        return false;
                    }
                    world.liveness.silent_intervals += 1;
                    let silent = world.liveness.silent_intervals;
                    world.record(Event::Silence(silent));
                    true
                }
                Mutation::DeclareProtectedHostLost {
                    close_authority, ..
                } => {
                    assert!(close_authority, "failover closes the host's authority");
                    if world.loss {
                        world.record(Event::DuplicateLoss);
                        false
                    } else if Due::now() - world.heartbeat < LOSS_ADMITTED {
                        world.record(Event::LossRefused);
                        false
                    } else {
                        world.loss = true;
                        world.record(Event::LossRecorded);
                        true
                    }
                }
                Mutation::SetLossTimingProfile { .. } => true,
                other => panic!("unexpected detector write {other:?}"),
            }
        })
    }

    async fn loss_applied(&self, _: Command) -> bool {
        false
    }

    async fn advance(&self, node: NodeActor, _: &mut ReplacementObservation) -> ReplacementStep {
        assert_eq!(node, HOST);
        self.commit().await;
        self.with(|world| {
            let now = Due::now();
            let step = if !world.leader {
                ReplacementStep::Refused(ErrorCode::Unavailable)
            } else if !world.loss {
                ReplacementStep::LossNotConfirmed
            } else if world.endless {
                ReplacementStep::Placed
            } else if let Some(revoked) = world.revoked {
                if world.vms == 0 {
                    ReplacementStep::Complete
                } else if now - revoked < world.mesh_readable {
                    ReplacementStep::WaitingForMesh
                } else {
                    world.vms -= 1;
                    ReplacementStep::Placed
                }
            } else {
                world.revoked = Some(now);
                ReplacementStep::Revoked
            };
            world.record(Event::Step(step));
            step
        })
    }
}

/// A boot clock that follows the paused runtime clock.
struct Paused(Due);

impl Clock for Paused {
    fn sample(&self) -> Option<(Uuid, Instant)> {
        let elapsed = u64::try_from((Due::now() - self.0).as_nanos()).ok()?;
        Some((ORIGIN, Instant(elapsed)))
    }
}

async fn run_for(script: &Script, simulated: Duration) {
    let clock = Paused(Due::now());
    let _ = tokio::time::timeout(
        simulated,
        detect(script, &clock, Some(&profile()), true, true),
    )
    .await;
}

fn gaps(times: &[Duration]) -> Vec<Duration> {
    times.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

const SLACK: Duration = Duration::from_millis(100);

#[tokio::test(start_paused = true)]
async fn the_leader_records_loss_and_places_within_a_second_of_admission() {
    let script = Script::new(Duration::from_secs(3), 2);
    run_for(&script, Duration::from_secs(130)).await;

    // Suspicion takes three full intervals with no gaps between them.
    let events = script.events();
    let silences: Vec<_> = events
        .iter()
        .filter(|(_, event)| matches!(event, Event::Silence(_) | Event::SilenceRefused))
        .map(|(at, _)| *at)
        .collect();
    // The healthy interval and the first two silent intervals prepare the
    // wait. A fast loss retry must not add another preparation barrier.
    let preparation = script.times(Event::Prepare);
    assert_eq!(preparation.len(), 3);
    assert_eq!(preparation[0], Duration::ZERO);
    assert_eq!(silences.len(), 3);
    assert!(preparation[1] >= silences[0] && preparation[2] < silences[2]);
    assert_eq!(script.times(Event::Silence(3)), [silences[2]]);
    assert!(gaps(&silences)
        .iter()
        .all(|gap| *gap >= HEARTBEAT_INTERVAL && *gap < HEARTBEAT_INTERVAL + SLACK));
    let suspect = silences[2];
    assert!(suspect >= Duration::from_secs(15) && suspect < Duration::from_secs(15) + SLACK);

    // A refused loss is retried about once a second, never in a tight loop.
    let refused = script.times(Event::LossRefused);
    assert!(refused[0] >= suspect && refused[0] < suspect + SLACK);
    assert!(gaps(&refused)
        .iter()
        .all(|gap| *gap >= LOSS_RETRY && *gap < LOSS_RETRY + SLACK));
    let recorded = script.times(Event::LossRecorded);
    assert_eq!(recorded.len(), 1, "exactly one loss is recorded");
    assert!(recorded[0] >= LOSS_ADMITTED && recorded[0] < LOSS_ADMITTED + LOSS_RETRY + SLACK);
    assert!(script.times(Event::DuplicateLoss).is_empty());

    // Revocation follows the committed loss at once, and the mesh is read back
    // every quarter second until survivors acknowledge.
    let revoked = script.times(Event::Step(ReplacementStep::Revoked));
    assert_eq!(revoked.len(), 1);
    assert!(revoked[0] - recorded[0] < SLACK);
    let waits = script.times(Event::Step(ReplacementStep::WaitingForMesh));
    assert!(waits[0] - revoked[0] < SLACK);
    assert!(gaps(&waits)
        .iter()
        .all(|gap| *gap >= MESH_READBACK && *gap <= Duration::from_millis(500)));
    let placed = script.times(Event::Step(ReplacementStep::Placed));
    assert_eq!(placed.len(), 2, "each protected VM is placed once");
    let readable = revoked[0] + Duration::from_secs(3);
    assert!(placed[0] >= readable && placed[0] < readable + Duration::from_millis(500));
    // Each placement commits, so the next VM and completion follow at once.
    let complete = script.times(Event::Step(ReplacementStep::Complete));
    assert_eq!(complete.len(), 1);
    assert!(complete[0] - placed[0] < SLACK);
    assert!(
        complete[0] < LOSS_ADMITTED + Duration::from_secs(6),
        "placed at {:?}, against a 120 s bound",
        placed[1]
    );

    // A completed host leaves the inventory and the detector stops asking.
    assert_eq!(
        script.events().last().unwrap().1,
        Event::Step(ReplacementStep::Complete)
    );
    assert!(
        !script.with(|world| world.overlapped),
        "calls never overlap"
    );
}

#[tokio::test(start_paused = true)]
async fn a_renewal_inside_an_interval_cancels_only_that_interval() {
    let script = Script::new(Duration::ZERO, 1);
    let renew = async {
        tokio::time::sleep(Duration::from_secs(7)).await;
        script.with(|world| {
            world.liveness = ProtectedHostLiveness {
                renewal_revision: 1,
                silent_intervals: 0,
            };
        });
    };
    tokio::join!(run_for(&script, Duration::from_secs(31)), renew);
    let events: Vec<_> = script
        .events()
        .into_iter()
        .filter(|(_, event)| matches!(event, Event::Silence(_) | Event::SilenceRefused))
        .collect();
    let kinds: Vec<_> = events.iter().map(|(_, event)| *event).collect();
    assert_eq!(
        kinds,
        [
            Event::Silence(1),
            Event::SilenceRefused,
            Event::Silence(1),
            Event::Silence(2),
            Event::Silence(3),
        ]
    );
    let times: Vec<_> = events.iter().map(|(at, _)| *at).collect();
    assert!(gaps(&times)
        .iter()
        .all(|gap| *gap >= HEARTBEAT_INTERVAL && *gap < HEARTBEAT_INTERVAL + SLACK));
    // No loss is attempted before the host is suspect again.
    let first_loss = script.times(Event::LossRefused)[0];
    assert!(first_loss >= times[4]);
}

#[tokio::test(start_paused = true)]
async fn lost_leadership_pauses_loss_and_replacement_until_it_returns() {
    let script = Script::new(Duration::from_secs(3), 1);
    let turnover = async {
        tokio::time::sleep(Duration::from_secs(50)).await;
        script.with(|world| world.leader = false);
        tokio::time::sleep(Duration::from_secs(10)).await;
        script.with(|world| world.leader = true);
        // Lose it again while waiting for mesh acknowledgements.
        tokio::time::sleep(Duration::from_millis(46_500)).await;
        script.with(|world| world.leader = false);
        tokio::time::sleep(Duration::from_secs(5)).await;
        script.with(|world| world.leader = true);
    };
    tokio::join!(run_for(&script, Duration::from_secs(130)), turnover);
    let events = script.events();
    let away = |from: u64, to: u64| {
        events.iter().filter(move |(at, _)| {
            *at >= Duration::from_millis(from) && *at < Duration::from_millis(to)
        })
    };
    // A call already running when leadership moved may finish; nothing new starts.
    assert!(away(50_000 + 2 * COMMIT.as_millis() as u64, 60_000)
        .next()
        .is_none());
    assert!(away(106_500 + 2 * COMMIT.as_millis() as u64, 111_500)
        .next()
        .is_none());
    let recorded = script.times(Event::LossRecorded);
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0] < Duration::from_millis(106_500));
    assert!(script.times(Event::DuplicateLoss).is_empty());
    // After it returns, the next interval re-reads state and resumes placement.
    let placed = script.times(Event::Step(ReplacementStep::Placed));
    assert_eq!(placed.len(), 1);
    assert!(placed[0] >= Duration::from_millis(111_500));
    assert!(placed[0] < Duration::from_millis(111_500) + HEARTBEAT_INTERVAL + SLACK);
    assert_eq!(script.times(Event::Step(ReplacementStep::Revoked)).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_run_of_committed_steps_stops_at_the_budget() {
    let script = Script::new(Duration::ZERO, 1);
    script.with(|world| {
        world.loss = true;
        world.endless = true;
    });
    let mut replacement = Replacement::default();
    let start = Due::now();
    drive(&script, HOST, &mut replacement).await;
    let steps = script.times(Event::Step(ReplacementStep::Placed));
    assert_eq!(steps.len(), PROGRESS_BUDGET + 1);
    assert_eq!(
        replacement.due,
        Some(start + COMMIT * (PROGRESS_BUDGET as u32 + 1) + MESH_READBACK)
    );
}

#[tokio::test(start_paused = true)]
async fn a_slow_installation_counts_inside_the_silence_interval() {
    let script = Script::new(Duration::ZERO, 1);
    script.with(|world| world.prepare_delay = Duration::from_secs(3));
    run_for(&script, Duration::from_secs(16)).await;
    let third = script.times(Event::Silence(3));
    assert_eq!(third.len(), 1);
    assert!(third[0] >= 3 * HEARTBEAT_INTERVAL && third[0] < 3 * HEARTBEAT_INTERVAL + SLACK);
}

#[tokio::test(start_paused = true)]
async fn only_the_opted_in_leader_prepares_the_wait_before_suspicion() {
    let script = Script::new(Duration::ZERO, 1);
    let mut detector = Detector::default();
    let clock = Paused(Due::now());

    // Observing a committed profile or recording silence is insufficient.
    for enabled in [false, true] {
        detector
            .turn_interval(&script, &clock, None, enabled, false)
            .await;
    }
    script.with(|world| world.leader = false);
    detector
        .turn_interval(&script, &clock, None, true, true)
        .await;
    assert!(script.events().is_empty());

    script.with(|world| world.leader = true);
    detector
        .turn_interval(&script, &clock, None, true, true)
        .await;
    assert_eq!(script.events(), [(Duration::ZERO, Event::Prepare)]);

    // Loss retry scheduling and replacement progress must not cause another
    // installation between heartbeat boundaries.
    detector.pass(&script, &clock, None, true, true).await;
    assert_eq!(script.events(), [(Duration::ZERO, Event::Prepare)]);
}

#[tokio::test(start_paused = true)]
async fn every_pass_schedules_the_next_one_in_the_future() {
    // Failures must not leave work due now, which would spin the loop.
    let script = Script::new(Duration::from_secs(3), 1);
    script.with(|world| world.loss = true);
    let clock = Paused(Due::now());
    let mut detector = Detector::default();
    for _ in 0..40 {
        let next = detector.pass(&script, &clock, None, true, true).await;
        assert!(next > Due::now(), "the next pass is in the future");
        script.with(|world| world.leader = !world.leader);
        tokio::time::sleep_until(next).await;
    }
}

#[test]
fn committed_steps_continue_at_once_and_waits_are_bounded() {
    use ReplacementStep::*;
    for step in [Revoked, Placed, Released] {
        assert_eq!(after_step(step), None);
    }
    assert_eq!(after_step(WaitingForMesh), Some(MESH_READBACK));
    assert_eq!(
        after_step(Refused(ErrorCode::Unavailable)),
        Some(STEP_RETRY)
    );
    for step in [
        Disabled,
        ControlMember,
        LossNotConfirmed,
        UnqualifiedProfile,
        MeshBoundsUnavailable,
        Complete,
        Refused(ErrorCode::VersionConflict),
    ] {
        assert_eq!(after_step(step), Some(HEARTBEAT_INTERVAL));
    }
    assert_eq!(LossAttempt::RaftAdmissionRefused.retry(), Some(LOSS_RETRY));
    for attempt in [
        LossAttempt::NoQualifiedTimingProfile,
        LossAttempt::LabProfileOutsideLab,
        LossAttempt::MissingExecutionBounds,
        LossAttempt::Recorded,
    ] {
        assert_eq!(attempt.retry(), None);
    }
    assert!(MESH_READBACK <= Duration::from_millis(500) && LOSS_RETRY <= Duration::from_secs(1));
}
