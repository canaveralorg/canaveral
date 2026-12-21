//! Recovery receipts bound to enrolled TLS peers (D119, D120, D123, D124).
//!
//! Two survivors of four, each with its own store file, listener, key and
//! enrolled pin of the other, run the `peer_exchange` protocol over real
//! sockets. The listeners are bound by the fixture and handed to the
//! endpoints, together with the peer's address, so the protocol itself
//! assumes no loopback. Recovery is entered through the test-only
//! [`RecoveryEntry::Enabled`] gate; [`RECOVERY_ENTRY`] stays disabled.
//!
//! Each survivor pledges to itself under its own signed approval before any
//! claim leaves. The two claims then race over the sockets. The tests check
//! that both claims reach the receiving side, that only the lower ID can
//! collect receipts and publish, that the higher survivor stays surrendered
//! after its store is reopened, that a peer whose identity, key or issuer
//! is not the pinned one never reaches the store, and that a lost
//! acknowledgement is recovered by a fresh authenticated replay.
//!
//! Every wait is bounded and nothing prints a key, signature, receipt or
//! approval body. The CA and each leaf key are generated here, per survivor.

use super::*;
use crate::recovery::peer_exchange::{
    enrolled_transport, leaf_key, marker, Claim, Endpoint, ExchangeError, Reply, ReplyFate,
    Request, Served,
};
use crate::replication::{Peer, TlsTransport, Transport};
use canaveral_domain::SignedRecoveryApproval;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::{net::SocketAddr, time::Duration};
use tokio::net::TcpListener;

const TIMEOUT: Duration = Duration::from_secs(15);
const LOWER_INCARNATION: u64 = 3;
const HIGHER_INCARNATION: u64 = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Side {
    Lower,
    Higher,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Lower => Self::Higher,
            Self::Higher => Self::Lower,
        }
    }
}

/// What is wrong with a peer that is not the enrolled one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
    /// Nothing: the control that proves the harness can succeed.
    None,
    /// The right identity and key, issued by another CA.
    OtherAuthority,
    /// The right identity and CA, another key than the pinned one.
    OtherKey,
    Incarnation,
    Epoch,
    Installation,
}

fn issuer(name: &str) -> CertifiedIssuer<'static, KeyPair> {
    let mut parameters = CertificateParams::default();
    parameters.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    parameters
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    CertifiedIssuer::self_signed(parameters, KeyPair::generate().unwrap()).unwrap()
}

fn certificate(
    authority: &CertifiedIssuer<'_, KeyPair>,
    identity: PeerIdentity,
    key: &KeyPair,
) -> CertificateDer<'static> {
    let mut parameters = CertificateParams::new(vec![identity.certificate_dns_name()]).unwrap();
    parameters
        .subject_alt_names
        .push(SanType::URI(identity.certificate_uri().try_into().unwrap()));
    parameters.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ClientAuth,
        ExtendedKeyUsagePurpose::ServerAuth,
    ];
    parameters.signed_by(key, authority).unwrap().der().clone()
}

fn private(key: &KeyPair) -> PrivateKeyDer<'static> {
    PrivatePkcs8KeyDer::from(key.serialize_der()).into()
}

async fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

/// Two survivors with independently generated old-epoch identities, keys
/// and enrolled pins under one fixture CA.
struct Rig {
    lower: Survivor,
    higher: Survivor,
    chosen: SignedRecoveryApproval,
    competing: SignedRecoveryApproval,
    authority: CertifiedIssuer<'static, KeyPair>,
    lower_key: KeyPair,
    higher_key: KeyPair,
    lower_leaf: CertificateDer<'static>,
    higher_leaf: CertificateDer<'static>,
}

impl Rig {
    async fn new() -> Self {
        let (lower, higher, intent) = pair().await;
        let mut competing = intent.clone();
        competing.candidate = higher.local.node_id;
        competing.approval_id = Uuid::from_u128(78);
        let authority = issuer("Canaveral recovery exchange CA");
        let (lower_key, higher_key) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let lower_leaf = certificate(
            &authority,
            PeerIdentity::from_marker(lower.local, LOWER_INCARNATION),
            &lower_key,
        );
        let higher_leaf = certificate(
            &authority,
            PeerIdentity::from_marker(higher.local, HIGHER_INCARNATION),
            &higher_key,
        );
        Self {
            chosen: sign(approval(&intent)),
            competing: sign(approval(&competing)),
            lower,
            higher,
            authority,
            lower_key,
            higher_key,
            lower_leaf,
            higher_leaf,
        }
    }

    fn survivor(&self, side: Side) -> &Survivor {
        match side {
            Side::Lower => &self.lower,
            Side::Higher => &self.higher,
        }
    }

    fn identity(&self, side: Side) -> PeerIdentity {
        let incarnation = match side {
            Side::Lower => LOWER_INCARNATION,
            Side::Higher => HIGHER_INCARNATION,
        };
        PeerIdentity::from_marker(self.survivor(side).local, incarnation)
    }

    fn key(&self, side: Side) -> &KeyPair {
        match side {
            Side::Lower => &self.lower_key,
            Side::Higher => &self.higher_key,
        }
    }

    fn leaf(&self, side: Side) -> &CertificateDer<'static> {
        match side {
            Side::Lower => &self.lower_leaf,
            Side::Higher => &self.higher_leaf,
        }
    }

    fn approval(&self, side: Side) -> SignedRecoveryApproval {
        match side {
            Side::Lower => self.chosen.clone(),
            Side::Higher => self.competing.clone(),
        }
    }

    /// The genuine endpoint of `side`, on a listener the caller bound, that
    /// dials `peer_address` for the other survivor.
    fn endpoint(&self, side: Side, listener: TcpListener, peer_address: SocketAddr) -> Endpoint {
        let transport = enrolled_transport(
            listener,
            self.authority.der().clone(),
            self.leaf(side).clone(),
            private(self.key(side)),
            self.identity(side.other()),
            leaf_key(self.leaf(side.other())).unwrap(),
        )
        .unwrap();
        let survivor = self.survivor(side);
        Endpoint::new(
            transport,
            survivor.path.clone(),
            survivor.local,
            Peer {
                identity: self.identity(side.other()),
                addresses: vec![peer_address],
            },
            TIMEOUT,
            NOW,
        )
        .unwrap()
    }

    /// Both genuine endpoints, each dialing the other's listener.
    async fn endpoints(&self) -> (Endpoint, Endpoint) {
        let (lower_listener, lower_address) = listener().await;
        let (higher_listener, higher_address) = listener().await;
        (
            self.endpoint(Side::Lower, lower_listener, higher_address),
            self.endpoint(Side::Higher, higher_listener, lower_address),
        )
    }

    /// The identity `target` has to be dialed as to stay within the
    /// intruder's own installation and epoch group.
    fn dialed(&self, fault: Fault, target: Side) -> PeerIdentity {
        match fault {
            Fault::Epoch | Fault::Installation => altered(self.identity(target), fault),
            _ => self.identity(target),
        }
    }

    /// A peer pretending to be `side`, which trusts only the fixture CA and
    /// enrols exactly `enrolled` under the genuine key of the other side.
    fn intruder(
        &self,
        fault: Fault,
        side: Side,
        listener: TcpListener,
        enrolled: PeerIdentity,
    ) -> TlsTransport {
        let identity = altered(self.identity(side), fault);
        let other_authority = issuer("Canaveral recovery exchange other CA");
        let other_key = KeyPair::generate().unwrap();
        let (authority, key) = match fault {
            Fault::OtherAuthority => (&other_authority, self.key(side)),
            Fault::OtherKey => (&self.authority, &other_key),
            _ => (&self.authority, self.key(side)),
        };
        enrolled_transport(
            listener,
            self.authority.der().clone(),
            certificate(authority, identity, key),
            private(key),
            enrolled,
            leaf_key(self.leaf(side.other())).unwrap(),
        )
        .unwrap()
    }

    /// A claim from the lower survivor, as its pledge would carry.
    fn claim(&self, receipt: &Receipt) -> Claim {
        Claim {
            approval: self.chosen.clone(),
            receipt: receipt.clone(),
        }
    }

    /// Both survivors take in their own approval before any claim leaves.
    async fn pledge(&self, lower: &Endpoint, higher: &Endpoint) -> (Receipt, Receipt) {
        let (lower_pledge, higher_pledge) = tokio::join!(
            lower.pledge(self.approval(Side::Lower)),
            higher.pledge(self.approval(Side::Higher))
        );
        let (lower_pledge, higher_pledge) = (lower_pledge.unwrap(), higher_pledge.unwrap());
        assert_eq!(lower_pledge.intent.candidate, self.lower.local.node_id);
        assert_eq!(higher_pledge.intent.candidate, self.higher.local.node_id);
        (lower_pledge, higher_pledge)
    }

    /// What the higher survivor's durable receipt holds once it converted.
    fn converted(lower_pledge: &Receipt, higher_pledge: &Receipt) -> Receipt {
        Receipt {
            intent: lower_pledge.intent.clone(),
            ..higher_pledge.clone()
        }
    }
}

fn altered(identity: PeerIdentity, fault: Fault) -> PeerIdentity {
    let mut identity = identity;
    match fault {
        Fault::Incarnation => identity.incarnation += 1,
        Fault::Epoch => identity.epoch += 1,
        Fault::Installation => identity.installation_id = Uuid::from_u128(11),
        Fault::None | Fault::OtherAuthority | Fault::OtherKey => {}
    }
    identity
}

/// The old voter's ordinary entry refuses it, and so does the plain open.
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
    assert_eq!(dump(&survivor.path), before);
}

fn is_transport(result: &Result<impl std::fmt::Debug, ExchangeError>) -> bool {
    matches!(result, Err(ExchangeError::Transport(_)))
}

#[tokio::test]
async fn competing_claims_race_over_enrolled_tls_and_only_the_lower_candidate_publishes() {
    let rig = Rig::new().await;
    let (lower, higher) = rig.endpoints().await;
    // A claim needs a durable pledge first.
    assert_eq!(lower.claim().await, Err(ExchangeError::NotPledged));
    let (lower_pledge, higher_pledge) = rig.pledge(&lower, &higher).await;
    let converted = Rig::converted(&lower_pledge, &higher_pledge);

    // Both claims race over the sockets; each side serves the other's.
    let ((lower_claim, higher_claim), (lower_served, higher_served)) = tokio::join!(
        async { tokio::join!(lower.claim(), higher.claim()) },
        async {
            tokio::join!(
                lower.serve_one(ReplyFate::Send),
                higher.serve_one(ReplyFate::Send)
            )
        }
    );

    // Both competing requests reached the receiving side, under the
    // identity each channel proved.
    assert_eq!(
        lower_served.unwrap(),
        Served {
            peer: rig.higher.local,
            reply: Reply::Refused("already-surrendered".to_owned()),
            delivered: true,
        }
    );
    assert_eq!(
        higher_served.unwrap(),
        Served {
            peer: rig.lower.local,
            reply: Reply::Converted(converted.clone()),
            delivered: true,
        }
    );
    // Only the lower ID gathers the receipts.
    assert_eq!(
        lower_claim.unwrap(),
        [lower_pledge.clone(), converted.clone()]
    );
    assert_eq!(
        higher_claim,
        Err(ExchangeError::Refused("already-surrendered".to_owned()))
    );
    assert_eq!(
        collected_receipts(&rig.lower.path, rig.lower.local)
            .await
            .unwrap(),
        [lower_pledge.clone(), converted.clone()]
    );
    assert_eq!(
        collected_receipts(&rig.higher.path, rig.higher.local).await,
        Err(SurrenderError::ReceiptMismatch)
    );
    // The lower survivor recorded the refusal of the higher claim durably.
    let refusals = approval_refusals(&rig.lower.path, rig.lower.local)
        .await
        .unwrap();
    assert_eq!(
        refusals
            .iter()
            .map(|refusal| (refusal.nonce, refusal.reason.as_str(), refusal.refusals))
            .collect::<Vec<_>>(),
        [(rig.competing.approval.nonce, "already-surrendered", 1)]
    );

    // The higher survivor is durably surrendered to the lower candidate,
    // also after its store is opened again by later calls.
    assert!(has_surrendered(&rig.higher.db()).unwrap());
    assert_eq!(
        intake(
            RecoveryEntry::Enabled,
            &rig.higher.path,
            rig.higher.local,
            rig.chosen.clone(),
            Some(CandidateProof {
                authenticated_candidate: rig.lower.local,
                receipt: lower_pledge.clone(),
            }),
            NOW,
        )
        .await,
        Ok(converted.clone())
    );
    assert_eq!(
        intake(
            RecoveryEntry::Enabled,
            &rig.higher.path,
            rig.higher.local,
            rig.competing.clone(),
            None,
            NOW,
        )
        .await,
        Err(SurrenderError::ApprovalReplayed)
    );
    assert_eq!(
        record_receipt(
            &rig.higher.path,
            rig.higher.local,
            rig.lower.local,
            lower_pledge
        )
        .await,
        Err(SurrenderError::ReceiptMismatch)
    );
    assert_old_epoch_refused(&rig.higher).await;
    assert_old_epoch_refused(&rig.lower).await;

    // Only the lower candidate seeds from the other survivor's log and
    // publishes, once; the converted survivor never does.
    let seeded = seed(&rig.lower, &rig.higher).await;
    assert_eq!(seeded.selected.local, rig.higher.local);
    let published = publish_to(&rig.lower).await.unwrap();
    assert_eq!(publish_to(&rig.lower).await.unwrap(), published);
    assert_eq!(
        publish(
            RecoveryEntry::Enabled,
            &rig.higher.path,
            rig.higher.local,
            effect()
        )
        .await,
        Err(SurrenderError::ReceiptMismatch)
    );
    assert!(!targeted(&rig.higher));
    let (_network, store) = start(&target(&rig.lower), published.marker).await;
    assert!(store.is_sole_voter().await.unwrap());
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_lost_acknowledgement_is_recovered_by_a_fresh_authenticated_replay() {
    let rig = Rig::new().await;
    let (lower, higher) = rig.endpoints().await;
    let (lower_pledge, higher_pledge) = rig.pledge(&lower, &higher).await;
    let converted = Rig::converted(&lower_pledge, &higher_pledge);

    // The higher survivor converts durably, but its reply never arrives.
    let (claim, served) = tokio::join!(lower.claim(), higher.serve_one(ReplyFate::Lose));
    assert!(is_transport(&claim), "the claimant got no reply");
    assert_eq!(
        served.unwrap(),
        Served {
            peer: rig.lower.local,
            reply: Reply::Converted(converted.clone()),
            delivered: false,
        }
    );
    assert!(has_surrendered(&rig.higher.db()).unwrap());
    // The candidate has nothing to publish with yet.
    assert_eq!(
        collected_receipts(&rig.lower.path, rig.lower.local).await,
        Err(SurrenderError::IncompleteSurrenders)
    );

    // A fresh authenticated connection replays the same claim and gets the
    // same receipt, again and again.
    for _ in 0..2 {
        let (claim, served) = tokio::join!(lower.claim(), higher.serve_one(ReplyFate::Send));
        assert_eq!(claim.unwrap(), [lower_pledge.clone(), converted.clone()]);
        assert_eq!(
            served.unwrap(),
            Served {
                peer: rig.lower.local,
                reply: Reply::Converted(converted.clone()),
                delivered: true,
            }
        );
    }
    assert_eq!(
        collected_receipts(&rig.lower.path, rig.lower.local)
            .await
            .unwrap(),
        [lower_pledge, converted]
    );
}

#[tokio::test]
async fn a_recorded_receipt_is_confirmed_by_its_issuer_only_when_exact() {
    let rig = Rig::new().await;
    let (lower, higher) = rig.endpoints().await;
    let (lower_pledge, higher_pledge) = rig.pledge(&lower, &higher).await;
    let converted = Rig::converted(&lower_pledge, &higher_pledge);

    // Nothing is recorded yet, so there is nothing to confirm and nothing
    // reaches the wire.
    assert_eq!(
        lower.confirm().await,
        Err(ExchangeError::Surrender(
            SurrenderError::IncompleteSurrenders
        ))
    );

    let (claim, served) = tokio::join!(lower.claim(), higher.serve_one(ReplyFate::Send));
    assert_eq!(claim.unwrap(), [lower_pledge.clone(), converted.clone()]);
    assert!(served.unwrap().delivered);

    // The issuer holds exactly this receipt and confirms exactly it.
    let (confirmed, served) = tokio::join!(
        lower.confirm(),
        higher.serve_with(ReplyFate::Send, Some(&converted))
    );
    assert_eq!(confirmed.unwrap(), converted);
    assert_eq!(
        served.unwrap(),
        Served {
            peer: rig.lower.local,
            reply: Reply::Confirmed(converted.clone()),
            delivered: true,
        }
    );

    // An issuer that holds another receipt, or none, refuses, and the
    // claimant learns it as a refusal.
    for held in [Some(&lower_pledge), None] {
        let (confirmed, served) =
            tokio::join!(lower.confirm(), higher.serve_with(ReplyFate::Send, held));
        assert_eq!(
            confirmed,
            Err(ExchangeError::Refused(
                refusal_reason(SurrenderError::ReceiptMismatch).to_owned()
            ))
        );
        assert!(matches!(served.unwrap().reply, Reply::Refused(_)));
    }

    // A plain serve never confirms, and the record stays as it was.
    let (confirmed, _) = tokio::join!(lower.confirm(), higher.serve_one(ReplyFate::Send));
    assert!(matches!(confirmed, Err(ExchangeError::Refused(_))));
    assert_eq!(
        collected_receipts(&rig.lower.path, rig.lower.local)
            .await
            .unwrap(),
        [lower_pledge, converted]
    );
}

#[tokio::test]
async fn a_body_that_disagrees_with_the_authenticated_peer_is_refused_and_changes_nothing() {
    let rig = Rig::new().await;
    let (lower, higher) = rig.endpoints().await;
    let (lower_pledge, higher_pledge) = rig.pledge(&lower, &higher).await;
    let lower_before = dump(&rig.lower.path);
    let higher_before = dump(&rig.higher.path);

    // The lower survivor's channel authenticates it as itself. Each body
    // below names someone or something else.
    let mut other_node = lower_pledge.clone();
    other_node.local.node_id = Uuid::from_u128(3);
    let mut other_epoch = lower_pledge.clone();
    other_epoch.local.epoch += 1;
    let mut other_installation = lower_pledge.clone();
    other_installation.local.installation_id = Uuid::from_u128(11);
    let mut as_receiver = lower_pledge.clone();
    as_receiver.local = rig.higher.local;
    let mut other_candidate = lower_pledge.clone();
    other_candidate.intent.candidate = rig.higher.local.node_id;
    let claims = [
        other_node,
        other_epoch,
        other_installation,
        as_receiver,
        other_candidate,
    ]
    .map(|body| rig.claim(&body));
    // Keep the genuine lower pledge, but substitute a genuine signed
    // approval naming the other candidate.
    let other_approval = Claim {
        approval: rig.competing.clone(),
        receipt: lower_pledge.clone(),
    };
    for body in claims.into_iter().chain([other_approval]) {
        let request = Request::Claim(body);
        let (sent, served) =
            tokio::join!(lower.exchange(&request), higher.serve_one(ReplyFate::Send));
        let refusal = Reply::Refused("receipt-mismatch".to_owned());
        assert_eq!(sent.unwrap(), (rig.higher.local, refusal.clone()));
        assert_eq!(
            served.unwrap(),
            Served {
                peer: rig.lower.local,
                reply: refusal,
                delivered: true,
            }
        );
    }
    assert_eq!(dump(&rig.lower.path), lower_before);
    assert_eq!(dump(&rig.higher.path), higher_before);

    // A reply whose receipt belongs to someone else, or to another intent,
    // is refused by the claimant too. The receiver still converted for real.
    let converted = Rig::converted(&lower_pledge, &higher_pledge);
    let mut other_node = converted.clone();
    other_node.local.node_id = Uuid::from_u128(3);
    let mut as_claimant = converted.clone();
    as_claimant.local = rig.lower.local;
    let mut other_intent = converted.clone();
    other_intent.intent.approval_id = Uuid::from_u128(79);
    let lower_before = dump(&rig.lower.path);
    for forged in [other_node, as_claimant, other_intent] {
        let (claim, served) = tokio::join!(
            lower.claim(),
            higher.serve_one(ReplyFate::Replace(Reply::Converted(forged)))
        );
        assert_eq!(
            claim,
            Err(ExchangeError::Surrender(SurrenderError::ReceiptMismatch))
        );
        assert_eq!(served.unwrap().reply, Reply::Converted(converted.clone()));
        assert_eq!(dump(&rig.lower.path), lower_before);
    }
    assert_eq!(
        collected_receipts(&rig.lower.path, rig.lower.local).await,
        Err(SurrenderError::IncompleteSurrenders)
    );

    // The honest reply completes the set.
    let (claim, _) = tokio::join!(lower.claim(), higher.serve_one(ReplyFate::Send));
    assert_eq!(claim.unwrap(), [lower_pledge, converted]);
}

/// A claim in the wire form, for peers that are not genuine.
fn claim_frame(rig: &Rig) -> Request {
    let receipt = Receipt {
        local: rig.lower.local,
        intent: Intent {
            approval_id: rig.chosen.approval.nonce,
            installation_id: rig.chosen.approval.installation_id,
            epoch: rig.chosen.approval.epoch,
            candidate: rig.chosen.approval.candidate,
            activation: LogPosition {
                term: rig.chosen.approval.activation.term,
                leader: rig.chosen.approval.activation.leader,
                index: rig.chosen.approval.activation.index,
            },
            voters: rig.chosen.approval.voters.clone(),
            fenced: rig.chosen.approval.lost.clone(),
            fenced_hosts: rig.chosen.approval.lost_hosts.clone(),
        },
        last_log: LogPosition {
            term: rig.chosen.approval.activation.term,
            leader: rig.chosen.approval.activation.leader,
            index: rig.chosen.approval.activation.index,
        },
        snapshot_base: None,
    };
    Request::Claim(rig.claim(&receipt))
}

/// Dial with a raw transport, send one request and read one reply.
async fn attempt(
    transport: &TlsTransport,
    peer: &Peer,
    request: &Request,
) -> Result<Reply, ExchangeError> {
    fn io<T>(result: std::io::Result<T>) -> Result<T, ExchangeError> {
        result.map_err(|error| ExchangeError::Transport(error.kind()))
    }
    tokio::time::timeout(TIMEOUT, async {
        let mut channel = io(transport.open(peer).await)?;
        io(channel
            .send
            .send(serde_json::to_vec(request).unwrap())
            .await)?;
        let frame = io(channel.receive.receive().await)?;
        serde_json::from_slice(&frame).map_err(|_| ExchangeError::Malformed)
    })
    .await
    .map_err(|_| ExchangeError::Timeout)?
}

#[tokio::test]
async fn only_the_pinned_issuer_key_and_exact_identity_reach_the_store() {
    let rig = Rig::new().await;
    let request = claim_frame(&rig);

    // Check genuine credentials in both directions. An altered identity
    // may fail the name or enrolment check before any key comparison.
    {
        let (higher_listener, higher_address) = listener().await;
        let (intruder_listener, _) = listener().await;
        let higher = rig.endpoint(Side::Higher, higher_listener, higher_address);
        let genuine = rig.intruder(
            Fault::None,
            Side::Lower,
            intruder_listener,
            rig.identity(Side::Higher),
        );
        let peer = Peer {
            identity: rig.identity(Side::Higher),
            addresses: vec![higher_address],
        };
        let (served, reply) = tokio::join!(
            higher.serve_one(ReplyFate::Send),
            attempt(&genuine, &peer, &request)
        );
        assert_eq!(served.unwrap().peer, rig.lower.local);
        assert!(reply.is_ok());
    }

    for fault in [
        Fault::None,
        Fault::OtherAuthority,
        Fault::OtherKey,
        Fault::Incarnation,
        Fault::Epoch,
        Fault::Installation,
    ] {
        let lower_before = dump(&rig.lower.path);
        let higher_before = dump(&rig.higher.path);

        // The successful inbound control ran above, before the state sample.
        if fault != Fault::None {
            let (higher_listener, higher_address) = listener().await;
            let (intruder_listener, _) = listener().await;
            let higher = rig.endpoint(Side::Higher, higher_listener, higher_address);
            let dialed = rig.dialed(fault, Side::Higher);
            let intruder = rig.intruder(fault, Side::Lower, intruder_listener, dialed);
            let peer = Peer {
                identity: dialed,
                addresses: vec![higher_address],
            };
            let (served, reply) = tokio::join!(
                higher.serve_one(ReplyFate::Send),
                attempt(&intruder, &peer, &request)
            );
            assert!(is_transport(&served), "{fault:?}: the claim got in");
            assert!(reply.is_err(), "{fault:?}: the intruder got a reply");
        }

        // Always answer if the lower survivor sends a claim. Merely
        // dropping an accepted channel would fabricate a transport error.
        {
            let (lower_listener, _) = listener().await;
            let (intruder_listener, intruder_address) = listener().await;
            let lower = rig.endpoint(Side::Lower, lower_listener, intruder_address);
            let intruder = rig.intruder(
                fault,
                Side::Higher,
                intruder_listener,
                rig.identity(Side::Lower),
            );
            let reply = Reply::Refused("test-response".into());
            let answer = async {
                let Ok(mut channel) = intruder.accept().await else {
                    return false;
                };
                let Ok(frame) = channel.receive.receive().await else {
                    return false;
                };
                assert_eq!(channel.peer, rig.identity(Side::Lower));
                assert_eq!(serde_json::from_slice::<Request>(&frame).unwrap(), request);
                channel
                    .send
                    .send(serde_json::to_vec(&reply).unwrap())
                    .await
                    .unwrap();
                true
            };
            let (sent, received) = tokio::join!(
                lower.exchange(&request),
                tokio::time::timeout(TIMEOUT, answer)
            );
            assert_eq!(received.unwrap(), fault == Fault::None, "{fault:?}");
            if fault == Fault::None {
                assert_eq!(sent.unwrap(), (rig.higher.local, reply));
            } else {
                assert!(is_transport(&sent), "{fault:?}: the claimant trusted it");
            }
        }

        assert_eq!(dump(&rig.lower.path), lower_before, "{fault:?}");
        assert_eq!(dump(&rig.higher.path), higher_before, "{fault:?}");
    }
}

#[tokio::test]
async fn an_endpoint_refuses_an_identity_that_does_not_fit_its_survivor() {
    let rig = Rig::new().await;
    let build = |side: Side, local: StoreMarker, peer: PeerIdentity, addresses: Vec<SocketAddr>| {
        let (listener, address) = futures_free_listener();
        let transport = enrolled_transport(
            listener,
            rig.authority.der().clone(),
            rig.leaf(side).clone(),
            private(rig.key(side)),
            rig.identity(side.other()),
            leaf_key(rig.leaf(side.other())).unwrap(),
        )
        .unwrap();
        let addresses = if addresses.is_empty() {
            addresses
        } else {
            vec![address]
        };
        Endpoint::new(
            transport,
            rig.survivor(side).path.clone(),
            local,
            Peer {
                identity: peer,
                addresses,
            },
            TIMEOUT,
            NOW,
        )
        .map(|_| ())
    };
    let lower = rig.lower.local;
    let peer = rig.identity(Side::Higher);
    let address = vec![SocketAddr::from(([127, 0, 0, 1], 9))];
    assert_eq!(build(Side::Lower, lower, peer, address.clone()), Ok(()));
    let mut other_local = lower;
    other_local.epoch += 1;
    for (local, peer, addresses) in [
        (other_local, peer, address.clone()),
        (rig.higher.local, peer, address.clone()),
        (lower, rig.identity(Side::Lower), address.clone()),
        (lower, altered(peer, Fault::Epoch), address.clone()),
        (lower, altered(peer, Fault::Installation), address.clone()),
        (lower, peer, Vec::new()),
    ] {
        assert_eq!(
            build(Side::Lower, local, peer, addresses),
            Err(ExchangeError::Misconfigured)
        );
    }
}

/// A listener bound without awaiting, for synchronous setup.
fn futures_free_listener() -> (TcpListener, SocketAddr) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    (TcpListener::from_std(listener).unwrap(), address)
}

#[test]
fn the_authenticated_identity_carries_no_incarnation_into_the_store() {
    let identity = PeerIdentity {
        installation_id: Uuid::from_u128(10),
        node_id: Uuid::from_u128(2),
        incarnation: 9,
        epoch: canaveral_domain::INITIAL_EPOCH,
    };
    assert_eq!(
        marker(identity),
        StoreMarker {
            installation_id: identity.installation_id,
            node_id: identity.node_id,
            epoch: identity.epoch,
        }
    );
}
