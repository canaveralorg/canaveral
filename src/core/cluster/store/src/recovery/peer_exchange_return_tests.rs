//! The optional `return` phase of the two-guest lab: after the `restart`
//! phase, the converted higher survivor comes back to the lower survivor's
//! published store, on the same two participants and the same two separate
//! store files.
//!
//! The lower worker is the recovered leader. It starts cold on its own
//! published store, reads the returning node from the committed state and
//! pins its channel to the committed enrolment public key, which prepare
//! bound to the higher survivor's own generated leaf. The higher worker is
//! cold too and holds only its surrendered store and its own files. It
//! proves it is refused, and only then rejoins:
//!
//! - its old-epoch channel is refused, and so is a channel under a key the
//!   store never enrolled;
//! - a frame that names another node, an offer from the current or a later
//!   epoch and the recorded mesh key are refused, and so is a cleanup
//!   report made before the join;
//! - `Join` quarantines it as its next incarnation, which survives the
//!   leader's restart;
//! - a report for another incarnation, a stale watermark and a wrong
//!   enrolment key are refused, and only the exact, empty cleanup report,
//!   with the watermark the leader reported and a full drain on the test
//!   clock, promotes it;
//! - then the earlier incarnation's commands and the earlier epoch's vote
//!   and append are refused, before and after two further restarts of the
//!   leader, and the new incarnation's own report applies and grants it
//!   nothing: no control role, no CA and no learner.
//!
//! Who is calling is what the channel proved. A frame never names a node
//! the leader would trust; one that does is compared with the channel and
//! refused when it differs. The stand-ins are the `rejoin` stage's: its test
//! clock, its qualified timing profile and a fixed fresh mesh key. This is
//! the two stores and the test workers only. It claims nothing about a
//! deployed daemon, its roles or a running workload.
//!
//! Run it after `restart` has succeeded on both guests, with the same
//! environment as `restart` and `CANAVERAL_LAB_PHASE=return`. The order of
//! the two starts does not matter; the higher worker waits, bounded, for the
//! lower worker's port. The phase is one-shot: it promotes the node, so a
//! second run on the same fixture refuses it as not rehearsable.

use super::deployed_copy::rejoin_stage::lab_bridge::{
    Authority, Verdict, FRESH_MESH_KEY, OTHER_ENROLMENT,
};
use super::*;
use crate::replication::{Channel, EnrolledPeers, TlsTransport, Transport};
use canaveral_domain::{persistence::RejoinCleanup, NodeActor};
use rustls::RootCertStore;
use std::io;
use std::net::IpAddr;

/// The sole voter's incarnation in the published roster.
const PUBLISHED_INCARNATION: u64 = 1;
/// The returning survivor's incarnation in its frozen row and roster.
const PREVIOUS_INCARNATION: u64 = 1;

/// The three identities of the published epoch: the recovered leader, and
/// the returning survivor before and after `Join`. Each is only a name; the
/// certificate under it is made from the survivor's own key.
pub(super) struct Identities {
    pub(super) leader: PeerIdentity,
    pub(super) join: PeerIdentity,
    pub(super) next: PeerIdentity,
}

fn published(marker: StoreMarker, incarnation: u64) -> PeerIdentity {
    PeerIdentity::from_marker(
        StoreMarker {
            epoch: marker.epoch + 1,
            ..marker
        },
        incarnation,
    )
}

pub(super) fn identities(lower: StoreMarker, higher: StoreMarker) -> Identities {
    Identities {
        leader: published(lower, PUBLISHED_INCARNATION),
        join: published(higher, PREVIOUS_INCARNATION),
        next: published(higher, PREVIOUS_INCARNATION + 1),
    }
}

/// What the returning node asks. The node a frame names is a claim only.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
enum Ask {
    Join {
        node: NodeActor,
        epoch: Option<u64>,
        mesh_public_key: String,
    },
    Clean {
        report: RejoinCleanup,
    },
    Report {
        node: NodeActor,
    },
}

/// A transport on `listener` that trusts exactly one CA and lets exactly
/// these identities, each under the one pinned key, open a channel.
fn transport(
    listener: TcpListener,
    directory: &Path,
    leaf: &str,
    key: &str,
    peers: &[(PeerIdentity, Vec<u8>)],
) -> TlsTransport {
    let mut authorities = RootCertStore::empty();
    must(
        authorities.add(CertificateDer::from(private_read(directory, AUTHORITY))),
        "authority",
    );
    let key: PrivateKeyDer<'static> = PrivatePkcs8KeyDer::from(private_read(directory, key)).into();
    let enrolled: EnrolledPeers = peers.iter().cloned().collect();
    must(
        TlsTransport::from_enrolled_listener(
            listener,
            authorities,
            CertificateDer::from(private_read(directory, leaf)),
            key,
            enrolled,
        ),
        "transport",
    )
}

async fn bounded<T>(operation: impl std::future::Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(EXCHANGE_TIMEOUT, operation)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

fn decided<T>(result: Result<T, String>) -> T {
    match result {
        Ok(value) => value,
        Err(reason) => panic!("lab check failed: {reason}"),
    }
}

pub(super) async fn phase(fixture: Fixture, bind: SocketAddr, peer: SocketAddr, deadline: Instant) {
    match fixture.role() {
        Role::Lower => lower(fixture, bind, deadline).await,
        Role::Higher => higher(fixture, bind, peer, deadline).await,
    }
}

// ------------------------------------------------------------------ lower

async fn lower(fixture: Fixture, bind: SocketAddr, deadline: Instant) {
    let role = Role::Lower;
    let ids = identities(fixture.local(), fixture.peer());
    // A cold start of the recovered leader on its published store.
    let target = must(publication_target(fixture.store()), "target");
    check(target.is_file(), "published-store-missing");
    let marker = StoreMarker {
        epoch: fixture.local().epoch + 1,
        ..fixture.local()
    };
    let previous = NodeActor {
        node_id: fixture.peer().node_id,
        incarnation: PREVIOUS_INCARNATION,
    };
    let old = PeerIdentity::from_marker(fixture.peer(), PREVIOUS_INCARNATION);
    let mut authority = decided(
        Authority::open(
            &target,
            marker,
            PUBLISHED_INCARNATION,
            effect(),
            previous,
            old,
        )
        .await,
    );
    check(
        authority.previous() == previous
            && authority.next().incarnation == PREVIOUS_INCARNATION + 1,
        "return-incarnation",
    );
    // The channel's pin is the committed enrolment key, not a file. It must
    // be the key of the leaf the returning survivor was given.
    let pin = authority.pin().to_vec();
    let given = must(
        leaf_key(&CertificateDer::from(private_read(
            &fixture.directory,
            PEER_LEAF,
        ))),
        "peer-pin",
    );
    check(given == pin, "enrolment-not-bound");
    log(role, "published-opened");

    let enrol = Enrol {
        bind,
        directory: &fixture.directory,
        pin,
    };
    let mut current = Some(enrol.at(ids.join).await);
    log(role, "listening");
    serve(&mut current, &enrol, &mut authority, &ids, deadline).await;
}

/// The leader's transport. One identity, one key: it enrols the returning
/// survivor under one incarnation, with the committed key, and no other.
struct Enrol<'a> {
    bind: SocketAddr,
    directory: &'a Path,
    pin: Vec<u8>,
}

impl Enrol<'_> {
    async fn at(&self, identity: PeerIdentity) -> TlsTransport {
        let listener = must(TcpListener::bind(self.bind).await, "bind");
        transport(
            listener,
            self.directory,
            RETURN_LEAF,
            LEAF_KEY,
            &[(identity, self.pin.clone())],
        )
    }
}

/// Answer the returning survivor until the new incarnation's report is
/// decided. A handshake that fails never reaches the store. Once the node
/// is in quarantine the leader enrols the next incarnation only, so the
/// earlier incarnation can no longer open a channel.
async fn serve(
    current: &mut Option<TlsTransport>,
    enrol: &Enrol<'_>,
    authority: &mut Authority,
    ids: &Identities,
    deadline: Instant,
) {
    let role = Role::Lower;
    loop {
        let transport = current.as_ref().expect("enrolled transport");
        let mut channel = match tokio::time::timeout_at(deadline, transport.accept()).await {
            Ok(Ok(channel)) => channel,
            Ok(Err(_)) => {
                log(role, "handshake-refused");
                continue;
            }
            Err(_) => panic!("lab check failed: return-deadline"),
        };
        // Who is calling is what the channel proved.
        check(
            channel.peer == ids.join || channel.peer == ids.next,
            "channel-peer",
        );
        let sender = NodeActor {
            node_id: channel.peer.node_id,
            incarnation: channel.peer.incarnation,
        };
        let Ok(frame) = bounded(channel.receive.receive()).await else {
            log(role, "frame-lost");
            continue;
        };
        let (event, verdict) = match serde_json::from_slice::<Ask>(&frame) {
            Err(_) => ("frame-refused", Verdict::Refused("Malformed".into())),
            Ok(Ask::Join { node, .. } | Ask::Report { node }) if node != sender => (
                "frame-claim-refused",
                Verdict::Refused("FrameClaimDiffers".into()),
            ),
            Ok(Ask::Join {
                epoch,
                mesh_public_key,
                ..
            }) => {
                let verdict = decided(authority.join(sender, epoch, &mesh_public_key).await);
                let event = match verdict {
                    Verdict::Joined { .. } => "joined",
                    _ => "join-refused",
                };
                (event, verdict)
            }
            Ok(Ask::Clean { report }) => {
                let verdict = decided(authority.clean(sender, report).await);
                let event = match verdict {
                    Verdict::Promoted => "promoted",
                    _ => "cleanup-refused",
                };
                (event, verdict)
            }
            Ok(Ask::Report { .. }) => {
                let verdict = decided(authority.report(sender).await);
                let event = match verdict {
                    Verdict::Applied => "report-applied",
                    _ => "report-refused",
                };
                (event, verdict)
            }
        };
        let reply = serde_json::to_vec(&verdict).unwrap();
        if bounded(channel.send.send(reply)).await.is_err() {
            log(role, "reply-lost");
        }
        log(role, event);
        if let Some(checked) = decided(authority.settle().await) {
            log(role, checked);
            if checked == "quarantine-restart-verified" {
                // Release the port before enrolling the next incarnation on it.
                current.take();
                *current = Some(enrol.at(ids.next).await);
            }
        }
        if authority.done() {
            decided(authority.finish().await);
            log(role, "return-verified");
            return;
        }
    }
}

// ----------------------------------------------------------------- higher

struct Caller<'a> {
    directory: &'a Path,
    bind: IpAddr,
    address: SocketAddr,
    /// The leader's key, as the survivor was given it.
    pin: Vec<u8>,
    deadline: Instant,
}

/// The certificate, key and the leader identity one channel is made under.
struct How<'a> {
    leaf: &'a str,
    key: &'a str,
    peer: PeerIdentity,
}

impl Caller<'_> {
    /// One request on a new authenticated channel. Only a call that is
    /// meant to succeed is `patient`: it waits, bounded, for the leader to
    /// accept again, such as after a restart of its store.
    async fn call(&self, how: &How<'_>, ask: &Ask, patient: bool) -> io::Result<Verdict> {
        // A listener only to own the transport; the survivor never accepts.
        let listener = TcpListener::bind((self.bind, 0)).await?;
        let transport = transport(
            listener,
            self.directory,
            how.leaf,
            how.key,
            &[(how.peer, self.pin.clone())],
        );
        let leader = Peer {
            identity: how.peer,
            addresses: vec![self.address],
        };
        let mut channel: Channel = loop {
            match bounded(transport.open(&leader)).await {
                Ok(channel) => break channel,
                Err(_) if patient && Instant::now() < self.deadline => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(error) => return Err(error),
            }
        };
        if channel.peer != how.peer {
            return Err(io::ErrorKind::InvalidData.into());
        }
        bounded(channel.send.send(serde_json::to_vec(ask).unwrap())).await?;
        let frame = bounded(channel.receive.receive()).await?;
        serde_json::from_slice(&frame).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    async fn refused(&self, how: &How<'_>, ask: &Ask, code: &str, failure: &str) {
        let answer = self.call(how, ask, true).await;
        check(
            matches!(&answer, Ok(Verdict::Refused(got)) if got == code),
            failure,
        );
    }
}

async fn higher(fixture: Fixture, bind: SocketAddr, peer: SocketAddr, deadline: Instant) {
    let role = Role::Higher;
    let ids = identities(fixture.peer(), fixture.local());
    let id = fixture.local().node_id;
    // Cold: only the surrendered store and the survivor's own files.
    let before = dump(&fixture.store());
    check(surrendered(&fixture), "higher-not-durable");
    assert_old_epoch_refused(&fixture).await;
    log(role, "old-epoch-refused");

    // The survivor's own record of its old incarnation binds its enrolment
    // key to its own leaf.
    let own = must(nodes(&fixture.store()).remove(&id).ok_or(()), "own-record");
    check(
        own.cluster.incarnation == PREVIOUS_INCARNATION,
        "return-incarnation",
    );
    let der = |name: &str| CertificateDer::from(private_read(&fixture.directory, name));
    let enrolment =
        base64::engine::general_purpose::STANDARD.encode(must(leaf_key(&der(LEAF)), "leaf"));
    check(
        own.cluster.identity.enrolment_public_key.as_deref() == Some(enrolment.as_str()),
        "enrolment-not-bound",
    );
    let recorded_mesh = own.cluster.identity.mesh_public_key.clone();
    check(
        recorded_mesh != FRESH_MESH_KEY && enrolment != OTHER_ENROLMENT,
        "fixture-keys",
    );

    let caller = Caller {
        directory: &fixture.directory,
        bind: bind.ip(),
        address: peer,
        pin: must(leaf_key(&der(PEER_LEAF)), "peer-pin"),
        deadline,
    };
    let previous = NodeActor {
        node_id: id,
        incarnation: PREVIOUS_INCARNATION,
    };
    let next = NodeActor {
        incarnation: PREVIOUS_INCARNATION + 1,
        ..previous
    };
    let epoch = fixture.local().epoch;
    let leader = NodeActor {
        node_id: ids.leader.node_id,
        incarnation: PUBLISHED_INCARNATION,
    };
    let join = How {
        leaf: RETURN_JOIN,
        key: LEAF_KEY,
        peer: ids.leader,
    };
    let after = How {
        leaf: RETURN_NEXT,
        key: LEAF_KEY,
        peer: ids.leader,
    };
    let offer = |node: NodeActor, epoch: Option<u64>, mesh: &str| Ask::Join {
        node,
        epoch,
        mesh_public_key: mesh.into(),
    };
    let cleanup = |node: NodeActor, enrolment: &str, ledger: u64, through: u64| Ask::Clean {
        report: RejoinCleanup {
            node,
            mesh_public_key: FRESH_MESH_KEY.into(),
            enrolment_public_key: enrolment.into(),
            ledger_revision: ledger,
            revocations_through: through,
            executions: Default::default(),
            ephemeral: Default::default(),
            attached: Default::default(),
            stale_copies: Default::default(),
        },
    };

    wait_for_peer(peer, deadline).await;

    // The old epoch's channel is refused. The probe is harmless if it were
    // not: a frame that names another incarnation is refused by the leader.
    let harmless = Ask::Report { node: previous };
    let old = How {
        leaf: LEAF,
        key: LEAF_KEY,
        peer: fixture.manifest.peer,
    };
    check(
        caller.call(&old, &harmless, false).await.is_err(),
        "old-epoch-channel-answered",
    );
    log(role, "old-epoch-channel-refused");

    // So is a channel of the published epoch under a key nobody enrolled.
    let spare = How {
        leaf: SPARE,
        key: SPARE_KEY,
        peer: ids.leader,
    };
    check(
        matches!(caller.call(&spare, &harmless, false).await,
            Err(error) if error.kind() != io::ErrorKind::TimedOut),
        "unenrolled-channel-answered",
    );
    log(role, "unenrolled-channel-refused");

    // On the enrolled channel: a frame that names another node, an offer
    // from the current epoch or a later one, and the recorded mesh key.
    caller
        .refused(
            &join,
            &offer(leader, Some(epoch), FRESH_MESH_KEY),
            "FrameClaimDiffers",
            "frame-claim-accepted",
        )
        .await;
    log(role, "frame-claim-refused");
    caller
        .refused(
            &join,
            &offer(previous, Some(epoch + 1), FRESH_MESH_KEY),
            "Forbidden",
            "current-epoch-offer-accepted",
        )
        .await;
    log(role, "current-epoch-offer-refused");
    caller
        .refused(
            &join,
            &offer(previous, Some(epoch + 2), FRESH_MESH_KEY),
            "InvalidRequest",
            "later-epoch-offer-accepted",
        )
        .await;
    log(role, "later-epoch-offer-refused");
    caller
        .refused(
            &join,
            &offer(previous, Some(epoch), &recorded_mesh),
            "InvalidCredentials",
            "recorded-mesh-accepted",
        )
        .await;
    log(role, "recorded-mesh-offer-refused");

    // The next incarnation is enrolled only once it has joined.
    check(
        matches!(caller.call(&after, &harmless, false).await,
            Err(error) if error.kind() != io::ErrorKind::TimedOut),
        "early-channel-answered",
    );
    log(role, "early-channel-refused");

    // The genuine join: its own epoch, the fresh mesh key.
    let joined = must(
        caller
            .call(&join, &offer(previous, Some(epoch), FRESH_MESH_KEY), true)
            .await,
        "join",
    );
    let Verdict::Joined {
        ledger_revision,
        revocations_through,
    } = joined
    else {
        panic!("lab check failed: join-refused");
    };
    log(role, "joined");

    // Cleanup, as the next incarnation: a report for another incarnation, a
    // stale watermark and a wrong enrolment key are refused.
    caller
        .refused(
            &after,
            &cleanup(previous, &enrolment, ledger_revision, revocations_through),
            "SenderMismatch",
            "sender-cleanup-accepted",
        )
        .await;
    log(role, "sender-cleanup-refused");
    caller
        .refused(
            &after,
            &cleanup(
                next,
                &enrolment,
                ledger_revision,
                revocations_through.saturating_sub(1),
            ),
            "Refused(VersionConflict)",
            "stale-cleanup-accepted",
        )
        .await;
    log(role, "stale-cleanup-refused");
    caller
        .refused(
            &after,
            &cleanup(next, OTHER_ENROLMENT, ledger_revision, revocations_through),
            "Refused(InvalidCredentials)",
            "wrong-enrolment-cleanup-accepted",
        )
        .await;
    log(role, "wrong-enrolment-cleanup-refused");

    // The exact, empty report with the watermark the leader reported.
    let promoted = caller
        .call(
            &after,
            &cleanup(next, &enrolment, ledger_revision, revocations_through),
            true,
        )
        .await;
    check(matches!(promoted, Ok(Verdict::Promoted)), "not-promoted");
    log(role, "promoted");

    // The earlier incarnation can no longer open a channel; the new one
    // reports and is granted nothing.
    check(
        matches!(caller.call(&join, &harmless, false).await,
            Err(error) if error.kind() != io::ErrorKind::TimedOut),
        "earlier-channel-answered",
    );
    log(role, "earlier-channel-refused");
    let applied = caller.call(&after, &Ask::Report { node: next }, true).await;
    check(matches!(applied, Ok(Verdict::Applied)), "report-refused");
    log(role, "report-applied");

    // The survivor's own store stayed what it was: still surrendered.
    assert_old_epoch_refused(&fixture).await;
    check(dump(&fixture.store()) == before, "higher-store-changed");
    log(role, "own-store-unchanged");
    log(role, "returned");
}
