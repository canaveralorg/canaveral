use super::*;

#[test]
fn an_exited_qemu_with_a_process_in_the_scope_remains_uncertain() {
    assert_eq!(terminal_state(true, false, true, || true), None);
    assert_eq!(terminal_state(true, true, true, || false), None);
    assert_eq!(
        terminal_state(true, true, false, || panic!(
            "a launch may still be in flight"
        )),
        None
    );
    assert_eq!(
        terminal_state(true, true, true, || true),
        Some(State::Stopped)
    );
}

#[tokio::test]
async fn worker_negotiates_and_lists_without_a_provisioned_manifest() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let journal = Journal::recover(
        &root.path().join("sessions"),
        FencedSlice::from_startup_broker(),
    )
    .unwrap();
    let worker = Worker::spawn(root.path(), journal).unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let uid = client.peer_cred().unwrap().uid();
    let send = async {
        let request = Uuid::new_v4();
        let frame = Frame::V2(Box::new(Versioned {
            version: VERSION,
            request,
            operation: Operation::List { after: None },
        }));
        write_frame(&mut client, &frame, FRAME_LIMIT).await.unwrap();
        let reply: Response = crate::node_enrolment::read_frame(&mut client, FRAME_LIMIT)
            .await
            .unwrap();
        assert_eq!(reply.request, Some(request));
        assert!(
            matches!(reply.reply, Reply::Sessions { sessions, next: None } if sessions.is_empty())
        );
    };
    let (answer, ()) = tokio::join!(worker.answer(server, uid), send);
    answer.unwrap();
}

#[test]
fn start_requires_the_pinned_roster_signature_exact_challenge_and_new_watermark() {
    use canaveral_domain::LeasePosition;
    use canaveral_supervisor::renewal::{LeaseDuration, LogId, RenewalGrant};
    use ring::{
        rand::SystemRandom,
        signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING},
    };
    let entry = super::super::tests::fixture(8, Uuid::new_v4(), State::Prepared);
    let exact = entry.exact;
    let mut heartbeat = entry.heartbeat;
    let position = heartbeat.policy.roster;
    let rng = SystemRandom::new();
    let keys = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, keys.as_ref(), &rng).unwrap();
    let roster = Roster {
        id: position,
        installation: exact.key.installation,
        epoch: exact.key.epoch,
        voter_sets: vec![[position.leader].into()],
        keys: [(position.leader, key.public_key().as_ref().to_vec())].into(),
    };
    heartbeat.policy = roster.policy(LeaseDuration(LEASE_DURATION_NS));
    let admission = LeaseAdmission {
        execution: exact.execution,
        binding: LeaseBinding::Vm,
        permit_id: exact.key.work.permit.id,
        admission: LeasePosition {
            term: position.term,
            index: 10,
            leader: position.leader,
        },
        required_revocation: 9,
        roster: LeasePosition {
            term: position.term,
            index: position.index,
            leader: position.leader,
        },
        voter_keys_digest: heartbeat.policy.voter_keys_digest,
    };
    let sign = |heartbeat: Heartbeat, required_revocation: u64| {
        let envelope = Message::Grant(RenewalGrant {
            heartbeat,
            required_revocation,
            issuer: position.leader,
            renewal: LogId {
                index: 11,
                ..position
            },
        })
        .encode()
        .unwrap();
        let signature = key
            .sign(&rng, &Message::signing_bytes(&envelope))
            .unwrap()
            .as_ref()
            .to_vec();
        SignedRenewal {
            envelope,
            signature,
        }
    };
    let accepted = sign(heartbeat, 9);
    assert!(initial_grant(exact, admission, heartbeat, &accepted, &roster).is_some());
    let mut forged = sign(heartbeat, 9);
    forged.signature[7] ^= 1;
    assert!(initial_grant(exact, admission, heartbeat, &forged, &roster).is_none());
    let mut old = heartbeat;
    old.request.challenge -= 1;
    assert!(initial_grant(exact, admission, heartbeat, &sign(old, 9), &roster).is_none());
    let zero = LeaseAdmission {
        required_revocation: 0,
        ..admission
    };
    assert!(initial_grant(exact, zero, heartbeat, &sign(heartbeat, 0), &roster).is_none());
}
