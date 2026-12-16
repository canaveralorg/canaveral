use super::{HOST, INSTALLATION, LEASE_EPOCH};
use crate::{
    control_proof::{Checkpoint, Position},
    control_renewal::HostRenewalTrust,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use canaveral_domain::PublicControlCa;
use canaveral_supervisor::renewal::{Heartbeat, LogId, Message, RenewalGrant, VerifiedEnvelope};
use rcgen::{
    BasicConstraints, CertificateParams, IsCa, KeyPair, SigningKey, PKCS_ECDSA_P256_SHA256,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Control {
    pub(super) trust: HostRenewalTrust,
    key: KeyPair,
}

impl Control {
    pub(super) fn new() -> Self {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        let certificate = params.self_signed(&key).unwrap();
        let authority = PublicControlCa::from_base64(&STANDARD.encode(certificate.der())).unwrap();
        let checkpoint = Checkpoint {
            installation_id: INSTALLATION,
            epoch: LEASE_EPOCH,
            position: Position {
                term: 1,
                index: 1,
                leader: HOST,
            },
            predecessor: None,
            voter_sets: vec![BTreeSet::from([HOST])],
            authorities: BTreeMap::from([(HOST, authority.clone())]),
            endpoints: Default::default(),
            api_endpoints: Default::default(),
            peers: Default::default(),
            leaf_pins: Default::default(),
            final_disposition: None,
            alternate_leaf_pins: Default::default(),
        };
        assert!(checkpoint.validates_pins(INSTALLATION, &[authority]));
        let trust = HostRenewalTrust::from_verified_checkpoint(&checkpoint).unwrap();
        Self { trust, key }
    }

    pub(super) fn grant(&self, heartbeat: Heartbeat) -> VerifiedEnvelope {
        let roster = self.trust.configuration().roster;
        let bytes = Message::Grant(RenewalGrant {
            heartbeat,
            issuer: HOST,
            renewal: LogId {
                term: heartbeat.term_floor.max(2),
                index: roster.id.index + 1,
                leader: HOST,
            },
            required_revocation: 0,
        })
        .encode()
        .unwrap();
        let signature = self.key.sign(&Message::signing_bytes(&bytes)).unwrap();
        VerifiedEnvelope::verify(&bytes, &signature, roster).unwrap()
    }
}
