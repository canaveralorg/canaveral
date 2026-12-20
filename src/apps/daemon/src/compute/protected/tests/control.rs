use super::{HOST, INSTALLATION, LEASE_EPOCH};
use crate::{
    control_proof::{attest, Checkpoint, CheckpointEvidence, Position, Proof, Refusal},
    control_renewal::{HostRenewalTrust, RosterHandoff},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use canaveral_domain::PublicControlCa;
use canaveral_supervisor::renewal::{Heartbeat, LogId, Message, RenewalGrant, VerifiedEnvelope};
use rcgen::{
    BasicConstraints, CertificateParams, IsCa, KeyPair, SigningKey, PKCS_ECDSA_P256_SHA256,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(super) struct Control {
    pub(super) trust: HostRenewalTrust,
    checkpoint: Checkpoint,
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
        let trust = HostRenewalTrust::from_verified_checkpoint(
            &checkpoint,
            crate::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        Self {
            trust,
            checkpoint,
            key,
        }
    }

    pub(super) fn grant(&self, heartbeat: Heartbeat) -> VerifiedEnvelope {
        let roster = self.trust.configuration().roster;
        let bytes = Message::Grant(RenewalGrant {
            heartbeat,
            issuer: HOST,
            renewal: LogId {
                term: heartbeat.term_floor + 1,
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

    pub(super) async fn handoff(&self) -> RosterHandoff {
        let joiner = Self::new();
        let joining = Uuid::from_u128(77);
        let mut joint = self.checkpoint.clone();
        joint.position.index = 3;
        joint.position.term = 3;
        joint.predecessor = Some(self.checkpoint.id().unwrap());
        joint
            .authorities
            .insert(joining, joiner.checkpoint.authorities[&HOST].clone());
        joint.voter_sets.push([HOST, joining].into());
        joint.final_disposition = Some(BTreeMap::new());
        let joint_signature = attest(&Applied(&joint), &joint, HOST, &self.key)
            .await
            .unwrap();

        let mut finalized = joint.clone();
        finalized.position.index = 5;
        finalized.position.term = 4;
        finalized.position.leader = joining;
        finalized.predecessor = Some(joint.id().unwrap());
        finalized.voter_sets.remove(0);
        finalized.final_disposition = None;
        let mut signatures = BTreeMap::new();
        for (voter, key) in [(HOST, &self.key), (joining, &joiner.key)] {
            signatures.insert(
                voter,
                attest(&Applied(&finalized), &finalized, voter, key)
                    .await
                    .unwrap(),
            );
        }
        RosterHandoff {
            anchor: self.checkpoint.clone(),
            steps: vec![
                Proof {
                    checkpoint: joint,
                    signatures: [(HOST, joint_signature)].into(),
                },
                Proof {
                    checkpoint: finalized,
                    signatures,
                },
            ],
        }
    }
}

struct Applied<'a>(&'a Checkpoint);

impl CheckpointEvidence for Applied<'_> {
    async fn committed_trust_evidence(
        &self,
        position: Position,
    ) -> Result<Option<Checkpoint>, Refusal> {
        Ok((position == self.0.position).then(|| self.0.clone()))
    }
}
