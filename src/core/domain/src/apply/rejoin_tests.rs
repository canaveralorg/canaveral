//! A survivor's return after recovery by approval (D32): `Join`, `Clean`
//! and `Promote` of the lease model's `RecoveryEpoch`, on the real domain
//! records, with stale commands from the earlier incarnation.

use super::*;
use crate::persistence::{
    mesh_fences, promote_rejoined_node, rejoin_node, RejoinCertificate, RejoinCleanup,
    RejoinRequest,
};

const ENROLMENT: &str = "enrolment-host";
const FRESH: &str = "fresh-mesh-key";
const REVOCATION: u64 = 900;
const NEXT: NodeActor = NodeActor {
    node_id: HOST.node_id,
    incarnation: HOST.incarnation + 1,
};

struct Rejoin {
    f: Volumes,
    volume: Object,
    copy_id: Uuid,
    old_key: String,
}

impl Rejoin {
    /// A recovered epoch in which `HOST`, an old-epoch survivor whose
    /// control authority publication removed, holds one volume copy.
    fn new() -> Self {
        let mut f = Volumes::new();
        let (volume, _) = f.create(300, 4096);
        let copy_id = id(400);
        assert!(matches!(
            f.allocate(volume, copy_id, HOST),
            Applied::Resource(_)
        ));
        f.begin(volume, VolumeOperation::Provision);
        let mut host = fixture_node(&f.tx, HOST);
        host.cluster.roles.control = false;
        host.cluster.control_ca = None;
        host.cluster.identity.enrolment_public_key = Some(ENROLMENT.into());
        let old_key = host.cluster.identity.mesh_public_key.clone();
        put_node(&mut f.tx, host);
        let mut second = fixture_node(&f.tx, SECOND);
        second.cluster.roles.control = false;
        second.cluster.control_ca = None;
        put_node(&mut f.tx, second);
        f.tx.put(RecordKey::InstallationEpoch, Record::InstallationEpoch(2))
            .unwrap();
        Self {
            f,
            volume,
            copy_id,
            old_key,
        }
    }

    fn request(&self) -> RejoinRequest {
        RejoinRequest {
            node: HOST,
            epoch: None,
            enrolment_public_key: ENROLMENT.into(),
            mesh_public_key: FRESH.into(),
        }
    }

    fn join(&mut self, request: &RejoinRequest) -> Result<NodeActor, ErrorCode> {
        rejoin_node(&mut self.f.tx, request, REVOCATION).unwrap()
    }

    fn cleanup(&self) -> RejoinCleanup {
        RejoinCleanup {
            node: NEXT,
            mesh_public_key: FRESH.into(),
            enrolment_public_key: ENROLMENT.into(),
            ledger_revision: self.f.ledger(HOST).revision,
            revocations_through: REVOCATION,
            executions: BTreeSet::new(),
            ephemeral: BTreeSet::new(),
            attached: BTreeSet::new(),
            stale_copies: BTreeSet::from([self.copy_id]),
        }
    }

    fn promote(
        &mut self,
        cleanup: &RejoinCleanup,
        certificate: &RejoinCertificate,
    ) -> Result<NodeActor, ErrorCode> {
        promote_rejoined_node(&mut self.f.tx, cleanup, certificate).unwrap()
    }

    /// Applies `change` and requires that it is refused with `code` and
    /// leaves every domain record as it was.
    fn refused(
        &mut self,
        code: ErrorCode,
        change: impl FnOnce(&mut MemoryTransaction) -> Result<NodeActor, ErrorCode>,
    ) {
        let before = self.f.tx.domain_rows();
        assert_eq!(change(&mut self.f.tx), Err(code));
        assert_eq!(self.f.tx.domain_rows(), before);
    }
}

fn certificate() -> RejoinCertificate {
    RejoinCertificate {
        fingerprint: "cert-rejoined".into(),
        issuer: fixture_issuer(),
    }
}

#[test]
fn a_returning_survivor_rejoins_quarantined_and_keeps_stale_copies() {
    let mut r = Rejoin::new();
    let ledger = r.f.ledger(HOST);
    assert_eq!(r.join(&r.request()), Ok(NEXT));

    let node = fixture_node(&r.f.tx, NEXT);
    assert_eq!(node.cluster.state, NodeState::Joining);
    assert_eq!(node.cluster.identity.mesh_public_key, FRESH);
    assert_eq!(node.cluster.identity.certificate_fingerprint, None);
    assert_eq!(node.cluster.identity.certificate_issuer, None);
    assert!(!node.cluster.roles.control);
    assert!(node.cluster.roles.host.contains(&HostRole::Volume));
    assert_eq!(node.cluster.ledger_revision, ledger.revision + 1);
    // The copy stays charged, as a stale copy, never deleted.
    assert_eq!(r.f.ledger(HOST).volume_copies, ledger.volume_copies);
    assert!(r.f.copy(r.volume).stale);
    assert!(r
        .f
        .volume(r.volume)
        .conditions
        .contains(&VolumeCondition::StaleCopy));
    // The earlier incarnation's key is revoked and the new one is not yet
    // admitted.
    let fences = mesh_fences(&r.f.tx).unwrap();
    assert_eq!(
        fences.revocations.get(&REVOCATION.into()),
        Some(&MeshRevocation {
            target: HOST,
            public_key: r.old_key.clone(),
            cleaned: None,
            recovery_incarnation: Some(NEXT.incarnation),
        })
    );
    assert!(!fences.allows(HOST, &r.old_key));
    assert!(!fences.allows(NEXT, FRESH));

    // The same request again changes nothing.
    let before = r.f.tx.domain_rows();
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    assert_eq!(r.f.tx.domain_rows(), before);
    // A second rejoin claiming the earlier incarnation is stale.
    let mut other = r.request();
    other.mesh_public_key = "other-fresh-key".into();
    r.refused(ErrorCode::StaleIncarnation, |tx| {
        rejoin_node(tx, &other, REVOCATION + 1).unwrap()
    });
}

#[test]
fn a_keyless_survivor_is_fenced_by_identity_until_cleanup() {
    let mut r = Rejoin::new();
    let mut host = fixture_node(&r.f.tx, HOST);
    host.cluster.identity.mesh_public_key.clear();
    put_node(&mut r.f.tx, host);
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    let fences = mesh_fences(&r.f.tx).unwrap();
    assert!(fences.revocations[&REVOCATION.into()].public_key.is_empty());
    assert!(!fences.allows(HOST, ""));
    assert!(!fences.allows(NEXT, FRESH));
    assert!(fences.allows(SECOND, ""));
    assert_eq!(r.promote(&r.cleanup(), &certificate()), Ok(NEXT));
    let fences = mesh_fences(&r.f.tx).unwrap();
    assert!(fences.allows(NEXT, FRESH));
    assert!(!fences.allows(HOST, FRESH));
}

#[test]
fn rejoin_marks_an_existing_revocation_and_binds_its_exact_successor() {
    let mut r = Rejoin::new();
    let mut fences = mesh_fences(&r.f.tx).unwrap();
    fences.revocations.insert(
        (REVOCATION - 1).into(),
        MeshRevocation {
            target: HOST,
            public_key: r.old_key.clone(),
            cleaned: None,
            recovery_incarnation: None,
        },
    );
    let encoded = serde_json::to_string(&fences).unwrap();
    assert!(!encoded.contains("recovery_incarnation"));
    r.f.tx
        .put(
            RecordKey::MeshFences,
            Record::MeshFences(serde_json::from_str(&encoded).unwrap()),
        )
        .unwrap();
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    let fences = mesh_fences(&r.f.tx).unwrap();
    assert_eq!(fences.revocations.len(), 1);
    assert_eq!(
        fences.revocations[&(REVOCATION - 1).into()].recovery_incarnation,
        Some(NEXT.incarnation)
    );
    let node = fixture_node(&r.f.tx, NEXT);
    assert!(matches!(
        mutation::cluster_rejoin::quarantined(&r.f.tx, &node),
        Ok(true)
    ));
    let mut later = node;
    later.cluster.incarnation += 1;
    assert!(matches!(
        mutation::cluster_rejoin::quarantined(&r.f.tx, &later),
        Ok(false)
    ));
    let cleanup = r.cleanup();
    assert_eq!(r.promote(&cleanup, &certificate()), Ok(NEXT));
    assert!(mesh_fences(&r.f.tx).unwrap().allows(NEXT, FRESH));
    assert!(!mesh_fences(&r.f.tx).unwrap().allows(NEXT, &r.old_key));
}

#[test]
fn rejoin_closes_only_its_own_fence_in_a_shared_recovery_cut() {
    let mut r = Rejoin::new();
    let mut fences = mesh_fences(&r.f.tx).unwrap();
    let index = REVOCATION - 1;
    let first = crate::MeshRevision::at(index);
    let second = crate::MeshRevision { index, slot: 1 };
    for (revision, target, public_key) in [
        (first, SECOND, "other-revoked-key".into()),
        (second, HOST, r.old_key.clone()),
    ] {
        fences.revocations.insert(
            revision,
            MeshRevocation {
                target,
                public_key,
                cleaned: None,
                recovery_incarnation: None,
            },
        );
    }
    let untouched = fences.revocations[&first].clone();
    r.f.tx
        .put(RecordKey::MeshFences, Record::MeshFences(fences))
        .unwrap();
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    let pending = mesh_fences(&r.f.tx).unwrap();
    assert_eq!(pending.revocations.len(), 2);
    assert_eq!(pending.revocations[&first], untouched);
    assert_eq!(
        pending.revocations[&second].recovery_incarnation,
        Some(NEXT.incarnation)
    );
    assert!(!pending.allows(NEXT, FRESH));

    let mut cleanup = r.cleanup();
    cleanup.revocations_through = index;
    assert_eq!(r.promote(&cleanup, &certificate()), Ok(NEXT));
    let closed = mesh_fences(&r.f.tx).unwrap();
    assert_eq!(closed.revocations[&first], untouched);
    assert_eq!(closed.revocations[&second].cleaned, Some(NEXT));
    assert!(closed.allows(NEXT, FRESH));
    assert!(!closed.allows(SECOND, "unrelated-key"));
    assert!(!closed.allows(NEXT, &r.old_key));
}

#[test]
fn rejoin_refuses_a_rotated_or_cleaned_fence_without_aborting_apply() {
    for cleaned in [None, Some(NEXT)] {
        let mut r = Rejoin::new();
        let mut fences = mesh_fences(&r.f.tx).unwrap();
        fences.revocations.insert(
            (REVOCATION - 1).into(),
            MeshRevocation {
                target: HOST,
                public_key: r.old_key.clone(),
                cleaned,
                recovery_incarnation: None,
            },
        );
        r.f.tx
            .put(RecordKey::MeshFences, Record::MeshFences(fences))
            .unwrap();
        if cleaned.is_none() {
            // The original actor can still rotate its key after revocation.
            let node = fixture_node(&r.f.tx, HOST);
            let mut identity = node.cluster.identity;
            identity.mesh_public_key = "rotated-mesh-key".into();
            assert!(matches!(
                r.f.send(
                    Actor::Node(HOST),
                    Some(node.version),
                    Mutation::RotateNodeIdentity {
                        node: HOST,
                        identity,
                    },
                ),
                Applied::Resource(Resource::Node(_))
            ));
        }
        let request = r.request();
        r.refused(ErrorCode::Forbidden, |tx| {
            rejoin_node(tx, &request, REVOCATION).unwrap()
        });
    }
}

#[test]
fn commands_for_the_earlier_incarnation_or_before_cleanup_are_refused() {
    let mut r = Rejoin::new();
    let late =
        r.f.report(r.volume, VolumeEvent::Provisioned { size_bytes: 4096 });
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    let before = r.f.tx.domain_rows();
    let host = fixture_node(&r.f.tx, NEXT);
    let stale = [
        (
            Actor::Node(HOST),
            None,
            Mutation::ReportVolume {
                object: r.volume,
                report: late,
            },
        ),
        (
            Actor::Node(HOST),
            None,
            Mutation::ReportInventory {
                node_id: HOST.node_id,
                incarnation: HOST.incarnation,
                inventory: host.inventory.clone(),
            },
        ),
        (
            r.f.operator,
            Some(host.version),
            Mutation::ConfigureNode {
                node: HOST,
                name: Some("Old".into()),
                roles: None,
                budgets: None,
                tenancy: None,
            },
        ),
        (
            Actor::Node(CONTROL),
            None,
            Mutation::ActivateNode {
                node: HOST,
                certificate_fingerprint: "cert-old".into(),
                certificate_issuer: fixture_issuer(),
                control_ca: None,
            },
        ),
    ];
    let expected = [
        ErrorCode::VolumeReportAuthority,
        ErrorCode::StaleIncarnation,
        ErrorCode::StaleIncarnation,
        ErrorCode::StaleIncarnation,
    ];
    for ((actor, version, mutation), code) in stale.into_iter().zip(expected) {
        assert_eq!(
            r.f.send(actor, version, mutation.clone()),
            Applied::Rejected(code),
            "{mutation:?}"
        );
    }
    // The ordinary activation cannot skip the cleanup check, and a joining
    // node takes no placement change.
    assert_eq!(
        r.f.send(
            Actor::Node(CONTROL),
            None,
            Mutation::ActivateNode {
                node: NEXT,
                certificate_fingerprint: "cert-rejoined".into(),
                certificate_issuer: fixture_issuer(),
                control_ca: None,
            },
        ),
        Applied::Rejected(ErrorCode::Forbidden)
    );
    assert!(matches!(
        r.f.send(
            r.f.operator,
            Some(host.version),
            Mutation::SetNodeDraining {
                node: NEXT,
                draining: true,
            },
        ),
        Applied::Rejected(ErrorCode::NodeNotActive)
    ));
    assert_eq!(
        fixture_node(&r.f.tx, NEXT).cluster.state,
        NodeState::Joining
    );
    // None of them changed the records that carry the node's authority.
    let after = r.f.tx.domain_rows();
    for key in [
        RecordKey::Subject(Subject::Object(obj(Collection::Nodes, HOST.node_id))),
        RecordKey::CapacityLedger(HOST.node_id),
        RecordKey::MeshFences,
    ] {
        assert_eq!(after.get(&key), before.get(&key), "{key:?}");
    }
}

#[test]
fn promotion_needs_exact_cleanup_at_the_current_revision() {
    let mut r = Rejoin::new();
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    let good = r.cleanup();
    let cert = certificate();
    let cases: Vec<(ErrorCode, RejoinCleanup, RejoinCertificate)> = vec![
        (
            ErrorCode::StaleIncarnation,
            RejoinCleanup {
                node: HOST,
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::InvalidCredentials,
            RejoinCleanup {
                mesh_public_key: r.old_key.clone(),
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::InvalidCredentials,
            RejoinCleanup {
                enrolment_public_key: "someone-else".into(),
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::VersionConflict,
            RejoinCleanup {
                ledger_revision: good.ledger_revision - 1,
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::VersionConflict,
            RejoinCleanup {
                revocations_through: REVOCATION - 1,
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::NodeHasReservations,
            RejoinCleanup {
                executions: BTreeSet::from([id(77)]),
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::NodeHasReservations,
            RejoinCleanup {
                ephemeral: BTreeSet::from([id(78)]),
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::NodeHasReservations,
            RejoinCleanup {
                attached: BTreeSet::from([r.volume.id]),
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::VersionConflict,
            RejoinCleanup {
                stale_copies: BTreeSet::new(),
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::VersionConflict,
            RejoinCleanup {
                stale_copies: BTreeSet::from([r.copy_id, id(401)]),
                ..good.clone()
            },
            cert.clone(),
        ),
        (
            ErrorCode::NodeIdentityInUse,
            good.clone(),
            RejoinCertificate {
                fingerprint: format!("cert-{}", SECOND.node_id),
                ..cert.clone()
            },
        ),
        (
            ErrorCode::UntrustedCertificateIssuer,
            good.clone(),
            RejoinCertificate {
                issuer: ControlCaIssuer {
                    node_id: CONTROL.node_id,
                    ca_fingerprint: fixture_ca(2).fingerprint().to_owned(),
                },
                ..cert.clone()
            },
        ),
        (
            ErrorCode::UntrustedCertificateIssuer,
            good.clone(),
            RejoinCertificate {
                issuer: ControlCaIssuer {
                    node_id: SECOND.node_id,
                    ca_fingerprint: fixture_ca(1).fingerprint().to_owned(),
                },
                ..cert.clone()
            },
        ),
    ];
    for (code, cleanup, certificate) in cases {
        r.refused(code, |tx| {
            promote_rejoined_node(tx, &cleanup, &certificate).unwrap()
        });
    }

    assert_eq!(r.promote(&good, &cert), Ok(NEXT));
    let node = fixture_node(&r.f.tx, NEXT);
    assert_eq!(node.cluster.state, NodeState::Active);
    assert_eq!(
        node.cluster.identity.certificate_fingerprint.as_deref(),
        Some("cert-rejoined")
    );
    assert_eq!(
        node.cluster.identity.certificate_issuer,
        Some(fixture_issuer())
    );
    assert!(node.cluster.roles.host.contains(&HostRole::Volume));
    assert!(!node.cluster.roles.control);
    let fences = mesh_fences(&r.f.tx).unwrap();
    assert_eq!(fences.revocations[&REVOCATION.into()].cleaned, Some(NEXT));
    assert!(fences.allows(NEXT, FRESH));
    assert!(!fences.allows(HOST, &r.old_key));
    assert!(!fences.allows(NEXT, &r.old_key));
    // The stale copy is still kept after promotion.
    assert!(r.f.copy(r.volume).stale);
    assert!(r.f.ledger(HOST).volume_copies.contains_key(&r.copy_id));

    let before = r.f.tx.domain_rows();
    assert_eq!(r.promote(&good, &cert), Ok(NEXT));
    assert_eq!(r.f.tx.domain_rows(), before);
    // The earlier incarnation cannot come back once its successor is in.
    r.refused(ErrorCode::StaleIncarnation, |tx| {
        rejoin_node(
            tx,
            &RejoinRequest {
                mesh_public_key: "late-key".into(),
                ..RejoinRequest {
                    node: HOST,
                    epoch: None,
                    enrolment_public_key: ENROLMENT.into(),
                    mesh_public_key: String::new(),
                }
            },
            REVOCATION + 1,
        )
        .unwrap()
    });
}

#[test]
fn a_cleanup_report_goes_stale_when_the_copies_change() {
    let mut r = Rejoin::new();
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    let report = r.cleanup();
    let epoch = r.f.copy(r.volume).epoch;
    assert_eq!(
        r.f.send(
            r.f.operator,
            None,
            Mutation::DiscardVolumeCopy {
                object: r.volume,
                copy_id: r.copy_id,
                epoch,
            },
        ),
        Applied::Empty
    );
    let cert = certificate();
    r.refused(ErrorCode::VersionConflict, |tx| {
        promote_rejoined_node(tx, &report, &cert).unwrap()
    });
    let fresh = RejoinCleanup {
        stale_copies: BTreeSet::new(),
        ledger_revision: r.f.ledger(HOST).revision,
        ..report
    };
    assert_eq!(r.promote(&fresh, &cert), Ok(NEXT));
}

#[test]
fn rejoin_refuses_without_a_recovery_proof_or_a_clean_ledger() {
    let mut r = Rejoin::new();
    let request = r.request();
    let cases: Vec<(ErrorCode, RejoinRequest, u64)> = vec![
        (
            ErrorCode::Forbidden,
            RejoinRequest {
                epoch: Some(2),
                ..request.clone()
            },
            REVOCATION,
        ),
        (
            ErrorCode::InvalidRequest,
            RejoinRequest {
                epoch: Some(3),
                ..request.clone()
            },
            REVOCATION,
        ),
        (
            ErrorCode::InvalidRequest,
            RejoinRequest {
                epoch: Some(0),
                ..request.clone()
            },
            REVOCATION,
        ),
        (
            ErrorCode::InvalidCredentials,
            RejoinRequest {
                enrolment_public_key: "someone-else".into(),
                ..request.clone()
            },
            REVOCATION,
        ),
        (
            ErrorCode::InvalidCredentials,
            RejoinRequest {
                mesh_public_key: r.old_key.clone(),
                ..request.clone()
            },
            REVOCATION,
        ),
        (
            ErrorCode::NodeIdentityInUse,
            RejoinRequest {
                mesh_public_key: format!("public-{}", SECOND.node_id),
                ..request.clone()
            },
            REVOCATION,
        ),
        (
            ErrorCode::StaleIncarnation,
            RejoinRequest {
                node: NEXT,
                ..request.clone()
            },
            REVOCATION,
        ),
        (ErrorCode::InvalidRequest, request.clone(), 0),
    ];
    for (code, request, revocation) in cases {
        r.refused(code, |tx| rejoin_node(tx, &request, revocation).unwrap());
    }

    // The recovery candidate keeps its control authority and never rejoins.
    let mut control = fixture_node(&r.f.tx, CONTROL);
    control.cluster.identity.enrolment_public_key = Some("enrolment-control".into());
    put_node(&mut r.f.tx, control);
    let candidate = RejoinRequest {
        node: CONTROL,
        epoch: None,
        enrolment_public_key: "enrolment-control".into(),
        mesh_public_key: "candidate-fresh".into(),
    };
    r.refused(ErrorCode::Forbidden, |tx| {
        rejoin_node(tx, &candidate, REVOCATION).unwrap()
    });

    // An earlier revocation at the same position is never overwritten.
    let mut fences = mesh_fences(&r.f.tx).unwrap();
    fences.revocations.insert(
        REVOCATION.into(),
        MeshRevocation {
            target: SECOND,
            public_key: format!("public-{}", SECOND.node_id),
            cleaned: None,
            recovery_incarnation: None,
        },
    );
    r.f.tx
        .put(RecordKey::MeshFences, Record::MeshFences(fences))
        .unwrap();
    r.refused(ErrorCode::InvalidRequest, |tx| {
        rejoin_node(tx, &request, REVOCATION).unwrap()
    });
    r.f.tx.put(RecordKey::MeshFences, Record::Pruned).unwrap();

    // The recovered state must first move what it assigned to the earlier
    // incarnation.
    let mut ledger = r.f.ledger(HOST);
    ledger.reservations.insert(
        id(803),
        ReservationRequest {
            workload_id: id(803),
            failover: false,
            organisation_id: Some(r.f.project.organisation_id),
            workload_kind: WorkloadKind::General,
            preemptible: false,
            bucket: Bucket::Permanent,
            architecture: "aarch64".into(),
            role: HostRole::Vm,
            resources: amounts([10, 10, 10, 0]),
            borrowed: amounts([0, 0, 0, 0]),
        },
    );
    r.f.tx
        .put(
            RecordKey::CapacityLedger(HOST.node_id),
            Record::CapacityLedger(ledger),
        )
        .unwrap();
    r.refused(ErrorCode::NodeHasReservations, |tx| {
        rejoin_node(tx, &request, REVOCATION).unwrap()
    });
}

#[test]
fn rejoin_and_promotion_need_an_epoch_a_recovery_started() {
    let mut r = Rejoin::new();
    r.f.tx
        .put(RecordKey::InstallationEpoch, Record::Pruned)
        .unwrap();
    let request = r.request();
    r.refused(ErrorCode::Forbidden, |tx| {
        rejoin_node(tx, &request, REVOCATION).unwrap()
    });
    let cleanup = r.cleanup();
    let cert = certificate();
    r.refused(ErrorCode::Forbidden, |tx| {
        promote_rejoined_node(tx, &cleanup, &cert).unwrap()
    });
}

#[test]
fn quarantine_survives_a_copy_of_the_records_and_corrupt_fences_fail_closed() {
    let mut r = Rejoin::new();
    let mut replay = r.f.tx.clone();
    assert_eq!(r.join(&r.request()), Ok(NEXT));
    // Replaying the same transition from the same records gives the same
    // records.
    assert_eq!(
        rejoin_node(&mut replay, &r.request(), REVOCATION).unwrap(),
        Ok(NEXT)
    );
    assert_eq!(replay.domain_rows(), r.f.tx.domain_rows());

    // A store rebuilt from the committed records, as after a restart or a
    // snapshot, still holds the node in quarantine.
    let mut restored = MemoryTransaction::from_rows(r.f.tx.rows().clone());
    let node = fixture_node(&restored, NEXT);
    assert_eq!(node.cluster.state, NodeState::Joining);
    assert!(matches!(
        mutation::cluster_rejoin::quarantined(&restored, &node),
        Ok(true)
    ));
    let cleanup = r.cleanup();
    assert_eq!(
        promote_rejoined_node(&mut restored, &cleanup, &certificate()).unwrap(),
        Ok(NEXT)
    );

    let mut skipped = mesh_fences(&r.f.tx).unwrap();
    skipped
        .revocations
        .get_mut(&REVOCATION.into())
        .unwrap()
        .recovery_incarnation = Some(NEXT.incarnation + 1);
    for corrupt in [
        Record::Tombstone,
        Record::InstallationEpoch(2),
        Record::MeshFences(skipped),
    ] {
        let mut broken = r.f.tx.clone();
        broken.put(RecordKey::MeshFences, corrupt).unwrap();
        assert_eq!(
            promote_rejoined_node(&mut broken, &cleanup, &certificate()),
            Err(StoreError::Corrupt)
        );
    }
    let mut broken = r.f.tx.clone();
    broken
        .put(RecordKey::InstallationEpoch, Record::InstallationEpoch(1))
        .unwrap();
    assert_eq!(
        promote_rejoined_node(&mut broken, &cleanup, &certificate()),
        Err(StoreError::Corrupt)
    );
}
