//! A test-only exchange of recovery claims between two survivors over
//! enrolled mutual TLS (D119, D120, D124).
//!
//! Each [`Endpoint`] owns one survivor's stopped store file, a prebound
//! [`TlsTransport`] and the exact identity and address of the one peer it
//! talks to. Nothing here binds, resolves or assumes loopback: the caller
//! hands in the listener, the credentials and the peer's address, so a
//! rehearsal on separate machines uses the same code with a different
//! listener and peer address.
//!
//! What a frame says never names anyone. The transport authenticates the
//! peer's certificate chain, its pinned key and its exact installation,
//! node, incarnation and epoch. The exchange then compares that identity
//! with the one it expected and gives the store the identity the channel
//! proved, never one the body claims. The store's own checks do the rest:
//! [`intake`] with a candidate proof (D120) and [`record_receipt`].
//!
//! The protocol is one request and one reply per connection:
//!
//! - `Claim`: the sender's signed approval naming itself as candidate and
//!   its durable self-pledge. The receiver takes the approval in with that
//!   pledge as the candidate proof. Only a receiver that has not pledged to
//!   a lower candidate can convert, and the store decides that.
//! - `Converted`: the receiver's durable receipt, which the claimant
//!   records under the identity the channel authenticated.
//! - `Received`: the claimant's statement that it durably recorded this
//!   exact receipt of the peer. The peer answers `Confirmed` with the same
//!   receipt only if it is the one it holds (its caller says which), and
//!   refuses any other. The claimant sends it only from its own durable
//!   receipt set, so it cannot precede the record.
//! - `Refused`: a fixed code from the store's refusal table. No payload.
//!
//! Every wait is bounded by the endpoint's timeout. Errors carry fixed
//! codes only: no key, signature, receipt or approval body.
//!
//! Only test builds compile this module, and it reaches the store only
//! through [`RecoveryEntry::Enabled`], which only test builds have.

use super::{
    collected_receipts, intake, record_receipt, refusal_reason, CandidateProof, Receipt,
    RecoveryEntry, StoreMarker, SurrenderError,
};
use crate::replication::{EnrolledPeers, Peer, PeerIdentity, TlsTransport, Transport};
use canaveral_domain::SignedRecoveryApproval;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer},
    RootCertStore,
};
use serde::{Deserialize, Serialize};
use std::{future::Future, io, path::PathBuf, sync::Mutex, time::Duration};
use tokio::net::TcpListener;

/// A survivor's claim to be the candidate.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Claim {
    /// The operator's signed approval naming the sender as candidate.
    pub(super) approval: SignedRecoveryApproval,
    /// The sender's durable self-pledge for that approval.
    pub(super) receipt: Receipt,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
// A test-only message that is built once per exchange.
#[allow(clippy::large_enum_variant)]
pub(super) enum Request {
    Claim(Claim),
    /// The sender durably recorded this receipt, which the receiver issued.
    Received(Receipt),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
// A test-only message that is built once per exchange.
#[allow(clippy::large_enum_variant)]
pub(super) enum Reply {
    /// The receiver's durable receipt after it took the claimant's approval.
    Converted(Receipt),
    /// The receiver's own receipt, echoed: the sender's record is exact.
    Confirmed(Receipt),
    /// A fixed refusal code, such as `already-surrendered`.
    Refused(String),
}

/// What the receiving side does with its reply. Only tests inject a fault.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub(super) enum ReplyFate {
    Send,
    /// The reply is lost: the store has acted and the channel closes.
    Lose,
    /// Send this instead of the true reply.
    Replace(Reply),
}

/// One claim the receiving side handled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Served {
    /// The identity the channel authenticated, not one from the body.
    pub(super) peer: StoreMarker,
    /// What the store decided, before any injected fault.
    pub(super) reply: Reply,
    pub(super) delivered: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum ExchangeError {
    /// The transport's identity or the peer's does not fit this survivor.
    Misconfigured,
    NotPledged,
    Timeout,
    /// The transport refused or lost the channel.
    Transport(io::ErrorKind),
    /// The channel authenticated as someone other than the expected peer.
    WrongPeer,
    Malformed,
    /// The peer refused with this code.
    Refused(String),
    /// This survivor's own store refused.
    Surrender(SurrenderError),
}

pub(super) struct Endpoint {
    transport: TlsTransport,
    store: PathBuf,
    local: StoreMarker,
    peer: Peer,
    timeout: Duration,
    /// This node's wall clock in Unix seconds, for approval windows.
    now: u64,
    pledge: Mutex<Option<Claim>>,
    // Each offline store operation opens the file exclusively. A claim's
    // reply and the peer's rival claim can arrive at the same endpoint in
    // either order. Serialize only local opens, never the network exchange.
    local_open: tokio::sync::Mutex<()>,
}

/// The store identity a channel proved.
pub(super) fn marker(identity: PeerIdentity) -> StoreMarker {
    StoreMarker {
        installation_id: identity.installation_id,
        node_id: identity.node_id,
        epoch: identity.epoch,
    }
}

/// The DER SubjectPublicKeyInfo a leaf certificate carries, as pinned in
/// [`EnrolledPeers`].
pub(super) fn leaf_key(leaf: &CertificateDer<'_>) -> io::Result<Vec<u8>> {
    let (_, parsed) = x509_parser::parse_x509_certificate(leaf.as_ref())
        .map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(parsed.public_key().raw.to_vec())
}

/// A transport on a prebound listener that trusts exactly one CA and lets
/// exactly one peer identity, under exactly one key, open a channel.
pub(super) fn enrolled_transport(
    listener: TcpListener,
    authority: CertificateDer<'static>,
    leaf: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    peer: PeerIdentity,
    peer_key: Vec<u8>,
) -> io::Result<TlsTransport> {
    let mut authorities = RootCertStore::empty();
    authorities
        .add(authority)
        .map_err(|_| io::ErrorKind::InvalidData)?;
    let enrolled: EnrolledPeers = [(peer, peer_key)].into_iter().collect();
    TlsTransport::from_enrolled_listener(listener, authorities, leaf, key, enrolled)
}

impl Endpoint {
    /// `peer` is the expected installation, node, incarnation and epoch of
    /// the other survivor and the address to dial it at.
    pub(super) fn new(
        transport: TlsTransport,
        store: PathBuf,
        local: StoreMarker,
        peer: Peer,
        timeout: Duration,
        now: u64,
    ) -> Result<Self, ExchangeError> {
        let own = transport.identity();
        if own.installation_id != local.installation_id
            || own.node_id != local.node_id
            || own.epoch != local.epoch
            || own.incarnation == 0
            || peer.identity.installation_id != local.installation_id
            || peer.identity.epoch != local.epoch
            || peer.identity.node_id == local.node_id
            || peer.identity.incarnation == 0
            || peer.addresses.is_empty()
        {
            return Err(ExchangeError::Misconfigured);
        }
        Ok(Self {
            transport,
            store,
            local,
            peer,
            timeout,
            now,
            pledge: Mutex::new(None),
            local_open: tokio::sync::Mutex::new(()),
        })
    }

    /// Take this survivor's own approval in and keep the durable pledge to
    /// claim with. It is persisted before any claim leaves or arrives.
    pub(super) async fn pledge(
        &self,
        approval: SignedRecoveryApproval,
    ) -> Result<Receipt, SurrenderError> {
        let _open = self.local_open.lock().await;
        let receipt = intake(
            RecoveryEntry::Enabled,
            &self.store,
            self.local,
            approval.clone(),
            None,
            self.now,
        )
        .await?;
        *self.pledge.lock().unwrap() = Some(Claim {
            approval,
            receipt: receipt.clone(),
        });
        Ok(receipt)
    }

    async fn within<T>(
        &self,
        operation: impl Future<Output = io::Result<T>>,
    ) -> Result<T, ExchangeError> {
        tokio::time::timeout(self.timeout, operation)
            .await
            .map_err(|_| ExchangeError::Timeout)?
            .map_err(|error| ExchangeError::Transport(error.kind()))
    }

    /// Send any request to the peer and read its reply. Returns the
    /// identity the channel authenticated beside the reply.
    pub(super) async fn exchange(
        &self,
        request: &Request,
    ) -> Result<(StoreMarker, Reply), ExchangeError> {
        let mut channel = self.within(self.transport.open(&self.peer)).await?;
        if channel.peer != self.peer.identity {
            return Err(ExchangeError::WrongPeer);
        }
        let frame = serde_json::to_vec(request).map_err(|_| ExchangeError::Malformed)?;
        self.within(channel.send.send(frame)).await?;
        let frame = self.within(channel.receive.receive()).await?;
        let reply = serde_json::from_slice(&frame).map_err(|_| ExchangeError::Malformed)?;
        Ok((marker(channel.peer), reply))
    }

    /// Claim with the durable pledge and, when the peer converted, record
    /// its receipt under the identity the channel proved. Returns the
    /// complete receipt set for two survivors.
    pub(super) async fn claim(&self) -> Result<[Receipt; 2], ExchangeError> {
        let claim = self
            .pledge
            .lock()
            .unwrap()
            .clone()
            .ok_or(ExchangeError::NotPledged)?;
        let (peer, reply) = self.exchange(&Request::Claim(claim)).await?;
        self.collect(peer, reply).await
    }

    /// Tell the peer which of its receipts this survivor has durably
    /// recorded, and require it to confirm that exact receipt. The receipt
    /// is read back from this survivor's own store, never from memory, so
    /// the confirmation cannot precede the record.
    pub(super) async fn confirm(&self) -> Result<Receipt, ExchangeError> {
        let receipts = {
            let _open = self.local_open.lock().await;
            collected_receipts(&self.store, self.local)
                .await
                .map_err(ExchangeError::Surrender)?
        };
        let receipt = match receipts.as_slice() {
            [_, receipt] if receipt.local == marker(self.peer.identity) => receipt.clone(),
            _ => {
                return Err(ExchangeError::Surrender(
                    SurrenderError::IncompleteSurrenders,
                ))
            }
        };
        match self.exchange(&Request::Received(receipt.clone())).await? {
            (_, Reply::Confirmed(echo)) if echo == receipt => Ok(receipt),
            (_, Reply::Refused(code)) => Err(ExchangeError::Refused(code)),
            _ => Err(ExchangeError::Malformed),
        }
    }

    /// Record a reply from an authenticated peer.
    pub(super) async fn collect(
        &self,
        peer: StoreMarker,
        reply: Reply,
    ) -> Result<[Receipt; 2], ExchangeError> {
        let _open = self.local_open.lock().await;
        match reply {
            Reply::Converted(receipt) => record_receipt(&self.store, self.local, peer, receipt)
                .await
                .map_err(ExchangeError::Surrender),
            Reply::Refused(code) => Err(ExchangeError::Refused(code)),
            Reply::Confirmed(_) => Err(ExchangeError::Malformed),
        }
    }

    /// Accept one connection, require it to authenticate as the expected
    /// peer, handle its one request and answer as `fate` says.
    pub(super) async fn serve_one(&self, fate: ReplyFate) -> Result<Served, ExchangeError> {
        self.serve_with(fate, None).await
    }

    /// As [`Self::serve_one`]. A `Received` statement is confirmed only for
    /// the `held` receipt, and refused when none is held or it differs.
    pub(super) async fn serve_with(
        &self,
        fate: ReplyFate,
        held: Option<&Receipt>,
    ) -> Result<Served, ExchangeError> {
        let mut channel = self.within(self.transport.accept()).await?;
        if channel.peer != self.peer.identity {
            return Err(ExchangeError::WrongPeer);
        }
        let peer = marker(channel.peer);
        let frame = self.within(channel.receive.receive()).await?;
        let reply = match serde_json::from_slice(&frame) {
            Ok(Request::Claim(claim)) => self.convert(peer, claim).await,
            Ok(Request::Received(receipt)) => match held {
                Some(held) if *held == receipt && receipt.local == self.local => {
                    Reply::Confirmed(receipt)
                }
                _ => Reply::Refused(refusal_reason(SurrenderError::ReceiptMismatch).to_owned()),
            },
            Err(_) => Reply::Refused("malformed".to_owned()),
        };
        let sent = match fate {
            ReplyFate::Lose => None,
            ReplyFate::Send => Some(reply.clone()),
            ReplyFate::Replace(other) => Some(other),
        };
        let delivered = match sent {
            None => false,
            Some(sent) => match serde_json::to_vec(&sent) {
                Ok(frame) => self.within(channel.send.send(frame)).await.is_ok(),
                Err(_) => false,
            },
        };
        Ok(Served {
            peer,
            reply,
            delivered,
        })
    }

    /// Take the claimant's approval in with its pledge as the candidate
    /// proof. The proof's identity is the channel's.
    async fn convert(&self, authenticated: StoreMarker, claim: Claim) -> Reply {
        // Intake intentionally returns the existing receipt for an exact
        // retry of a local approval. Do not let a caller pair that approval
        // with a different pledge and receive a supposed conversion.
        if claim.receipt.intent != super::approval_intent(&claim.approval.approval) {
            return Reply::Refused(refusal_reason(SurrenderError::ReceiptMismatch).to_owned());
        }
        let _open = self.local_open.lock().await;
        match intake(
            RecoveryEntry::Enabled,
            &self.store,
            self.local,
            claim.approval,
            Some(CandidateProof {
                authenticated_candidate: authenticated,
                receipt: claim.receipt,
            }),
            self.now,
        )
        .await
        {
            Ok(receipt) => Reply::Converted(receipt),
            Err(error) => Reply::Refused(refusal_reason(error).to_owned()),
        }
    }
}
