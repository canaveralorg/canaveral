use super::*;
use crate::{renewal::Execution, ClockOrigin, Placement, Target};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING},
};

struct Fixture {
    roster: Roster,
    signing: Vec<(Uuid, EcdsaKeyPair)>,
    heartbeat: Heartbeat,
    active: ActivationProof,
}

impl Fixture {
    fn new(lists: &[&[u128]]) -> Self {
        let rng = SystemRandom::new();
        let signing: Vec<_> = lists
            .iter()
            .flat_map(|ids| ids.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|id| {
                let key =
                    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
                (
                    Uuid::from_u128(id),
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, key.as_ref(), &rng)
                        .unwrap(),
                )
            })
            .collect();
        let roster = Roster {
            installation: Uuid::from_u128(10),
            epoch: 5,
            id: LogId {
                index: 10,
                term: 2,
                leader: signing[0].0,
            },
            voter_sets: lists
                .iter()
                .map(|list| list.iter().copied().map(Uuid::from_u128).collect())
                .collect(),
            keys: signing
                .iter()
                .map(|(id, key)| (*id, key.public_key().as_ref().to_vec()))
                .collect(),
        };
        let duration = LeaseDuration(40);
        let heartbeat = Heartbeat {
            execution: Execution {
                target: Target {
                    installation: roster.installation,
                    host: Uuid::from_u128(20),
                    workload: Uuid::from_u128(21),
                },
                placement: Placement {
                    epoch: roster.epoch,
                    incarnation: 2,
                    generation: 1,
                },
                generation: Uuid::from_u128(22),
            },
            request: crate::Request {
                origin: ClockOrigin {
                    boot: Uuid::from_u128(23),
                    supervisor: 2,
                },
                sent: Instant(100),
                challenge: 3,
            },
            policy: roster.policy(duration),
            term_floor: roster.id.term,
        };
        let mut activations = vec![LogId {
            index: 9,
            ..roster.id
        }];
        if lists.len() > 1 {
            activations.push(roster.id);
        }
        let active = ActivationProof {
            installation: roster.installation,
            epoch: roster.epoch,
            policy: heartbeat.policy,
            activations,
        };
        Self {
            roster,
            signing,
            heartbeat,
            active,
        }
    }

    fn sign(&self, voter: usize, statement: Statement) -> Signed {
        let (issuer, key) = &self.signing[voter];
        let bytes = Signed::signing_bytes(*issuer, &statement).unwrap();
        let signature = key
            .sign(&SystemRandom::new(), &bytes)
            .unwrap()
            .as_ref()
            .to_vec();
        Signed {
            issuer: *issuer,
            statement,
            signature,
        }
    }

    fn attestations(&self) -> Vec<Signed> {
        (0..self.signing.len())
            .map(|voter| self.sign(voter, Statement::Roster(self.active.clone())))
            .collect()
    }

    fn verify<'a>(&'a self, attestations: &'a [Signed]) -> Option<VerifiedRoster<'a>> {
        VerifiedRoster::verify(&self.roster, self.heartbeat.policy.duration, attestations)
    }
}

#[test]
fn stable_pair_requires_applied_activations_and_original_send_time() {
    let pair = Fixture::new(&[&[1, 2]]);
    let attestations = pair.attestations();
    assert!(pair.verify(&attestations[..1]).is_none());
    let mut stale = pair.active.clone();
    stale.policy.roster.leader = Uuid::from_u128(2);
    assert!(pair
        .verify(&[
            pair.sign(0, Statement::Roster(stale.clone())),
            pair.sign(1, Statement::Roster(stale)),
        ])
        .is_none());
    let triple = Fixture::new(&[&[1, 2, 3]]);
    assert!(triple.verify(&triple.attestations()).is_none());
    let mut invalid_pair = triple.roster.clone();
    invalid_pair.voter_sets[0].remove(&Uuid::from_u128(3));
    assert!(VerifiedRoster::verify(
        &invalid_pair,
        triple.heartbeat.policy.duration,
        &triple.attestations()
    )
    .is_none());

    let roster = pair.verify(&attestations).unwrap();
    let heartbeat = pair.heartbeat;
    let request = roster.requests(heartbeat).unwrap().next().unwrap();
    let promise = pair.sign(0, Statement::Reserved(request));
    let boot = heartbeat.request.origin.boot;
    assert_eq!(
        roster.deadline(
            heartbeat,
            boot,
            Instant(130),
            std::slice::from_ref(&promise)
        ),
        Some(Instant(140))
    );
    assert_eq!(
        roster.deadline(
            heartbeat,
            boot,
            Instant(139),
            &[promise.clone(), promise.clone()]
        ),
        Some(Instant(140))
    );
    assert_eq!(
        roster.deadline(
            heartbeat,
            boot,
            Instant(140),
            std::slice::from_ref(&promise)
        ),
        None
    );
    assert_eq!(
        roster.deadline(heartbeat, boot, Instant(99), std::slice::from_ref(&promise)),
        None
    );
    assert_eq!(
        roster.deadline(heartbeat, Uuid::from_u128(24), Instant(130), &[promise]),
        None
    );
}

#[test]
fn promise_rejects_mismatched_execution_scope_clock_and_challenge() {
    let pair = Fixture::new(&[&[1, 2]]);
    let attestations = pair.attestations();
    let roster = pair.verify(&attestations).unwrap();
    let heartbeat = pair.heartbeat;
    let request = roster.requests(heartbeat).unwrap().next().unwrap();
    let mutations: &[fn(&mut Request)] = &[
        |reply| reply.activation.leader = Uuid::from_u128(2),
        |reply| reply.heartbeat.execution.target.installation = Uuid::from_u128(24),
        |reply| reply.heartbeat.execution.target.host = Uuid::from_u128(24),
        |reply| reply.heartbeat.execution.target.workload = Uuid::from_u128(24),
        |reply| reply.heartbeat.execution.placement.epoch += 1,
        |reply| reply.heartbeat.execution.placement.incarnation += 1,
        |reply| reply.heartbeat.execution.generation = Uuid::from_u128(24),
        |reply| reply.heartbeat.request.origin.boot = Uuid::from_u128(24),
        |reply| reply.heartbeat.request.origin.supervisor += 1,
        |reply| reply.heartbeat.request.challenge -= 1,
        |reply| reply.heartbeat.request.sent = Instant(110),
    ];
    let deadline = |reply| {
        roster.deadline(
            heartbeat,
            heartbeat.request.origin.boot,
            Instant(130),
            &[reply],
        )
    };
    for change in mutations {
        let mut different = request;
        change(&mut different);
        assert_eq!(
            deadline(pair.sign(0, Statement::Reserved(different))),
            None,
            "{different:?}"
        );
    }
    let mut tampered = pair.sign(0, Statement::Reserved(request));
    tampered.issuer = pair.signing[1].0;
    assert_eq!(deadline(tampered), None);
}

#[test]
fn joint_promises_count_each_signer_once_and_only_in_its_list() {
    let joint = Fixture::new(&[&[1, 2], &[2, 3]]);
    let attestations = joint.attestations();
    let roster = joint.verify(&attestations).unwrap();
    let heartbeat = joint.heartbeat;
    let (old, new) = {
        let mut requests = roster.requests(heartbeat).unwrap();
        (requests.next().unwrap(), requests.next().unwrap())
    };
    let old_votes = [
        joint.sign(0, Statement::Reserved(old)),
        joint.sign(1, Statement::Reserved(old)),
    ];
    let new_vote = joint.sign(1, Statement::Reserved(new));
    let deadline = |replies: &[Signed]| {
        roster.deadline(
            heartbeat,
            heartbeat.request.origin.boot,
            Instant(130),
            replies,
        )
    };
    let [first, second] = old_votes;
    assert_eq!(
        deadline(&[
            first.clone(),
            second.clone(),
            new_vote.clone(),
            new_vote.clone()
        ]),
        None
    );
    assert_eq!(
        deadline(&[
            first.clone(),
            second.clone(),
            new_vote.clone(),
            joint.sign(0, Statement::Reserved(new))
        ]),
        None
    );
    assert_eq!(
        deadline(&[
            new_vote,
            first,
            joint.sign(2, Statement::Reserved(new)),
            second
        ]),
        Some(Instant(140))
    );
}

#[test]
fn issuers_name_only_verified_signers_of_the_outstanding_heartbeat() {
    let joint = Fixture::new(&[&[1, 2], &[2, 3]]);
    let attestations = joint.attestations();
    let roster = joint.verify(&attestations).unwrap();
    let heartbeat = joint.heartbeat;
    let (old, new) = {
        let mut requests = roster.requests(heartbeat).unwrap();
        (requests.next().unwrap(), requests.next().unwrap())
    };
    let ids =
        |ids: &[usize]| -> BTreeSet<Uuid> { ids.iter().map(|&i| joint.signing[i].0).collect() };
    let mut other = old;
    other.heartbeat.request.challenge += 1;
    let mut tampered = joint.sign(0, Statement::Reserved(new));
    tampered.issuer = joint.signing[2].0;
    // A signer outside the request's list, a reply for another challenge, a
    // reply under another issuer and a roster attestation all count nowhere.
    let ignored = [
        joint.sign(2, Statement::Reserved(old)),
        joint.sign(1, Statement::Reserved(other)),
        tampered,
        attestations[0].clone(),
    ];
    assert!(roster.issuers(heartbeat, &ignored).is_empty());
    let replies = [
        ignored.to_vec(),
        vec![
            joint.sign(0, Statement::Reserved(old)),
            joint.sign(1, Statement::Reserved(new)),
            joint.sign(1, Statement::Reserved(new)),
        ],
    ]
    .concat();
    // The set names whoever signed, even without the majorities that
    // continuation needs in each list.
    assert_eq!(roster.issuers(heartbeat, &replies), ids(&[0, 1]));
    assert!(roster.continuation(heartbeat, &replies).is_none());
    let replies = [
        replies,
        vec![
            joint.sign(1, Statement::Reserved(old)),
            joint.sign(2, Statement::Reserved(new)),
        ],
    ]
    .concat();
    assert_eq!(roster.issuers(heartbeat, &replies), ids(&[0, 1, 2]));
    assert!(roster.continuation(heartbeat, &replies).is_some());
    let mut foreign = heartbeat;
    foreign.request.challenge = 0;
    assert!(roster.issuers(foreign, &replies).is_empty());
}
