use super::*;

impl Partition<'_> {
    pub(super) async fn wait_for_replicas(&self) {
        let leader = &self.stores[self.old];
        let barrier = leader.leader_barrier().await.unwrap();
        assert_eq!(barrier.leader, self.authority.leader);
        tokio::time::timeout(DEADLINE, async {
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            for store in self.stores {
                while store.health().await.unwrap().last_applied.unwrap() < barrier.through.index {
                    tick.tick().await;
                }
            }
        })
        .await
        .expect("all four voters must catch up between cuts");
        assert_eq!(
            leader.leader_command_authority().await.unwrap(),
            self.authority
        );
    }

    pub(super) async fn renew_after_election(
        &self,
        clock: &BootClock,
        request: Heartbeat,
        admitted: LeaseAdmission,
    ) -> VerifiedEnvelope {
        self.wait_for_replicas().await;
        let store = &self.stores[self.old];
        assert_eq!(
            self.authority.leader,
            self.voters[self.old].subject.replication_identity()
        );
        let calls = &self.lane.signing_calls;

        let verified = tokio::time::timeout(DEADLINE, async {
            drop(self.connect().await);
            // The mailbox uses the simulated driver clock. Preserve its send
            // stamp and wait until the member's boot clock can age the request.
            loop {
                let (boot, now) = clock
                    .sample_non_decreasing()
                    .expect("boot clock unavailable");
                assert_eq!(boot, request.request.origin.boot);
                if now.0 >= request.request.sent.0 {
                    break;
                }
                tokio::time::sleep(Duration::from_nanos(request.request.sent.0 - now.0)).await;
            }

            let state = MemberState::vm_lab(self.endpoint, self.source.1.clone(), self.checkpoint);
            let before = calls.load(Ordering::SeqCst);
            let verified = renew_with_quorum(store, &state, self.source.0, request, clock).await;
            assert_eq!(calls.load(Ordering::SeqCst), before + 1);
            verified
        })
        .await
        .expect("listener and boot clock did not permit renewal within the deadline");
        self.confirm_renewal(request, admitted, verified).await
    }

    /// The renewal as the host's supervisor receives it: the elected leader's
    /// reply over the real mTLS listener, checked against the checkpoint's
    /// roster. No boot-clock gate, so a simulated request stamp is accepted as
    /// in `until_halt`.
    pub(super) async fn renew_over_wire(
        &self,
        request: Heartbeat,
        admitted: LeaseAdmission,
    ) -> Reply {
        self.wait_for_replicas().await;
        let calls = &self.lane.signing_calls;
        let before = calls.load(Ordering::SeqCst);
        let ca = &self.voters[self.old].ca.certificate;
        let reply = renew_over_mtls(self.endpoint, ca, self.source, request, None).await;
        let Reply::Renewal {
            envelope,
            signature,
        } = &reply
        else {
            panic!("elected leader refused renewal");
        };
        let verified = VerifiedEnvelope::verify(
            &STANDARD.decode(envelope).unwrap(),
            &STANDARD.decode(signature).unwrap(),
            self.roster,
        )
        .expect("the elected leader's grant verifies against the checkpoint roster");
        assert_eq!(calls.load(Ordering::SeqCst), before + 1);
        self.confirm_renewal(request, admitted, verified).await;
        reply
    }

    /// What must hold of a grant from the elected leader, however it arrived:
    /// its issuer and term, its committed confirmation, and every voter
    /// having applied it.
    async fn confirm_renewal(
        &self,
        request: Heartbeat,
        admitted: LeaseAdmission,
        verified: VerifiedEnvelope,
    ) -> VerifiedEnvelope {
        let store = &self.stores[self.old];
        let issuer = self.voters[self.old].subject.replication_identity();
        assert_eq!(self.authority.leader, issuer);
        let command = renewal::prepare(request, self.roster, admitted, self.authority).unwrap();

        let Message::Grant(grant) = verified.message() else {
            panic!("elected leader refused renewal");
        };
        assert_eq!(grant.heartbeat, request);
        assert_eq!(grant.heartbeat.policy.roster, self.roster.id);
        assert_eq!(grant.issuer, issuer.node_id);
        assert_eq!(grant.required_revocation, admitted.required_revocation);

        let receipt = store
            .lookup_renewal_confirmation(self.authority.term, &command)
            .await
            .expect("elected leader did not retain the exact renewal confirmation");
        assert_eq!(receipt.authority, self.authority);
        assert_eq!(grant.renewal.leader, receipt.applied.leader);
        assert_eq!(grant.renewal.term, receipt.applied.term);
        assert_eq!(grant.renewal.index, receipt.applied.index);

        let evidence = store
            .renewal_commit_evidence(receipt.applied)
            .await
            .unwrap()
            .expect("elected leader lacks local commit evidence for the grant");
        assert_eq!(evidence.confirmation, receipt.applied);
        assert_eq!(evidence.issuer, issuer);
        assert_eq!(evidence.committing_term, self.authority.term);
        assert_eq!(grant.renewal.term, evidence.committing_term);
        assert_eq!(evidence.membership, self.authority.membership);
        assert_eq!(evidence.committed_through.leader, issuer.node_id);
        assert_eq!(evidence.committed_through.term, self.authority.term);
        assert!(evidence.committed_through.index >= receipt.applied.index);

        // The first isolated voter can take part in the next majority.
        // Require it and both other followers to have applied this grant.
        self.wait_for_replicas().await;
        for replica in self.stores {
            let cutoff = replica.renewal_cutoff().await.unwrap().unwrap();
            assert_eq!(cutoff.through, receipt.applied);
        }
        verified
    }
}
