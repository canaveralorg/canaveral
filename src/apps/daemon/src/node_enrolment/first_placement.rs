use super::*;
use canaveral_store::{replication::LogPosition, SqliteStore};
use canaveral_supervisor::{
    renewal::{Heartbeat, LeaseDuration, Message, VerifiedEnvelope},
    Admission, AppliedPlacement, Grant as SupervisorGrant, PlacementAuthority,
};
use canaverald::{
    compute::spec::vm_launch_digest,
    control_renewal::{roster_from_verified_checkpoint, AuthorityEpoch},
};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Claim {
    pub nonce: Uuid,
    pub work: PermanentWork,
    /// `container_launch_digest` of the supervisor's own intent. Control
    /// admits it only if it matches the committed spec and image pins.
    pub launch: Fingerprint,
    pub heartbeat: Heartbeat,
    pub retry: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    nonce: Uuid,
    recipient: SubjectId,
    admission: LeaseAdmission,
    pub(super) envelope: String,
    signature: String,
}

// Each wire operation fixes its binding kind. A VM request can never
// substitute for a container claim or omit its pinned launch digest.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VmClaim {
    pub nonce: Uuid,
    pub work: PermanentWork,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Fingerprint>,
    pub heartbeat: Heartbeat,
    pub retry: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Start {
    nonce: Uuid,
    work: PermanentWork,
    heartbeat: Heartbeat,
    retry: bool,
    binding: LeaseBinding,
    vm_launch: Option<Fingerprint>,
}

impl From<Claim> for Start {
    fn from(claim: Claim) -> Self {
        Self {
            nonce: claim.nonce,
            work: claim.work,
            heartbeat: claim.heartbeat,
            retry: claim.retry,
            vm_launch: None,
            binding: LeaseBinding::Container {
                work: claim.work,
                launch: claim.launch,
            },
        }
    }
}

impl From<VmClaim> for Start {
    fn from(claim: VmClaim) -> Self {
        Self {
            nonce: claim.nonce,
            work: claim.work,
            heartbeat: claim.heartbeat,
            retry: claim.retry,
            binding: LeaseBinding::Vm,
            vm_launch: claim.launch,
        }
    }
}

impl Start {
    fn protected_vm(self) -> bool {
        self.binding == LeaseBinding::Vm
            && self.work.permit.protection == PermanentProtection::FailoverProtected
    }

    fn accepts_revocation(self, admission: LeaseAdmission) -> bool {
        if self.protected_vm() {
            (1..=admission.admission.index).contains(&admission.required_revocation)
        } else {
            admission.required_revocation == 0
        }
    }

    fn check_vm_permit(self, view: &canaveral_domain::PermanentExecution) -> Result<(), Failure> {
        let exact = current_vm_permit(self.work, view);
        let launch_matches = if self.protected_vm() {
            matches!(
                &view.resource.spec.workload,
                canaveral_domain::PermanentConfig::Vm(spec)
                    if view.resource.spec.cluster_vm() && Some(vm_launch_digest(spec)) == self.vm_launch
            )
        } else {
            self.vm_launch.is_none()
        };
        (exact && launch_matches)
            .then_some(())
            .ok_or(Failure::Api(ErrorCode::PermanentReportAuthority))
    }

    async fn read_vm_permit(self, store: &SqliteStore, subject: SubjectId) -> Result<(), Failure> {
        let view = vm_permit(store, subject, self.work).await?;
        self.check_vm_permit(&view)
    }

    /// Refuses a malformed claim before asking `local_epoch`, then requires
    /// the execution to carry exactly the epoch that source returns. The
    /// source is the caller's own trusted pin for the decision, never an
    /// epoch the claim or its reply names.
    fn validate(
        self,
        subject: SubjectId,
        local_epoch: impl FnOnce() -> Result<AuthorityEpoch, Failure>,
    ) -> Result<AuthorityEpoch, Failure> {
        let execution = renewal::execution(self.heartbeat);
        if self.binding == LeaseBinding::Vm
            && (!matches!(
                self.work.object.collection,
                Collection::Permanent {
                    resource_kind: PermanentKind::Vm,
                    ..
                }
            ) || self.work.replica != 0
                || self.work.permit.reservation_revision.is_none()
                || self.work.permit.id == 0
                || self.protected_vm() != self.vm_launch.is_some()
                || execution.boot_origin.is_nil()
                || execution.supervisor_origin == 0)
        {
            return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
        }
        if self.nonce.is_nil()
            || self.work.node() != subject.actor()
            || execution.node != subject.actor()
            || execution.installation_id != subject.installation_id
            || execution.workload_id != permanent_assignment(self.work.object, self.work.replica)
            || execution.generation != self.work.generation()
            || execution.execution_generation.is_nil()
            || self.heartbeat.request.challenge == 0
            || self.heartbeat.policy.duration != LeaseDuration(LEASE_DURATION_NS)
        {
            return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
        }
        let epoch = local_epoch()?;
        if !epoch.admits(execution.epoch) {
            return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
        }
        Ok(epoch)
    }

    fn matches(self, admission: LeaseAdmission) -> bool {
        admission.execution == renewal::execution(self.heartbeat)
            && admission.binding == self.binding
            && admission.permit_id == self.work.permit.id
            && admission.voter_keys_digest == self.heartbeat.policy.voter_keys_digest
            && admission.roster == position(self.heartbeat.policy.roster)
    }
}

async fn vm_permit(
    store: &SqliteStore,
    subject: SubjectId,
    work: PermanentWork,
) -> Result<Box<PermanentExecution>, Failure> {
    let reply = store
        .read(Query {
            actor: Actor::Node(subject.actor()),
            at: 0,
            kind: QueryKind::PermanentExecution {
                object: work.object,
                replica: work.replica,
            },
        })
        .await
        .map_err(|error| store_unavailable("read_vm_permit", error))?
        .map_err(Failure::Api)?;
    match reply.value {
        View::PermanentExecution(view) => Ok(view),
        _ => Err(crypto_error()),
    }
}

pub(super) async fn committed_vm_spec(
    store: &SqliteStore,
    subject: SubjectId,
    work: PermanentWork,
) -> Result<VmSpec, Failure> {
    let view = vm_permit(store, subject, work).await?;
    if work.node() != subject.actor()
        || work.replica != 0
        || work.permit.protection != PermanentProtection::FailoverProtected
        || !current_vm_permit(work, &view)
        || !view.resource.spec.cluster_vm()
    {
        return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
    }
    match view.resource.spec.workload {
        PermanentConfig::Vm(spec) => Ok(spec),
        _ => Err(crypto_error()),
    }
}

fn current_vm_permit(work: PermanentWork, view: &PermanentExecution) -> bool {
    view.runnable
        && view.resource.generation == work.generation()
        && view.permit == Some(work.permit)
        && view.reservation_revision == work.permit.reservation_revision
}

fn position(id: canaveral_supervisor::renewal::LogId) -> LeasePosition {
    LeasePosition {
        term: id.term,
        index: id.index,
        leader: id.leader,
    }
}

fn applied(position: LogPosition) -> LeasePosition {
    LeasePosition {
        term: position.term,
        index: position.index,
        leader: position.leader,
    }
}

impl Grant {
    fn verify_signed(
        &self,
        claim: Start,
        subject: SubjectId,
        issuer: NodeActor,
        checkpoint: &Checkpoint,
    ) -> Result<VerifiedEnvelope, Failure> {
        // The member's own verified chain fixes the epoch it accepts grants in.
        let epoch = claim.validate(subject, || {
            AuthorityEpoch::of_verified_checkpoint(checkpoint).ok_or_else(crypto_error)
        })?;
        let roster = roster_from_verified_checkpoint(checkpoint, epoch).ok_or_else(crypto_error)?;
        let decode = |value: &str| STANDARD.decode(value).map_err(|_| crypto_error());
        let verified =
            VerifiedEnvelope::verify(&decode(&self.envelope)?, &decode(&self.signature)?, &roster)
                .map_err(|_| crypto_error())?;
        let Message::Grant(grant) = verified.message() else {
            return Err(crypto_error());
        };
        if self.nonce != claim.nonce
            || self.recipient != subject
            || !claim.matches(self.admission)
            || grant.heartbeat != claim.heartbeat
            || grant.issuer != issuer.node_id
            || grant.renewal.index <= self.admission.admission.index
            || grant.renewal.term < self.admission.admission.term
            || grant.required_revocation != self.admission.required_revocation
            || !claim.accepts_revocation(self.admission)
        {
            return Err(crypto_error());
        }
        Ok(verified)
    }

    pub(super) fn verified_vm(
        &self,
        claim: VmClaim,
        subject: SubjectId,
        issuer: NodeActor,
        checkpoint: &Checkpoint,
    ) -> Result<(LeaseAdmission, VerifiedEnvelope), Failure> {
        let reply = self.verify_signed(claim.into(), subject, issuer, checkpoint)?;
        Ok((self.admission, reply))
    }

    /// Relay the exact wire grant returned by the authenticated placement client.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn vm_start_wire(
        self,
    ) -> Result<(LeaseAdmission, Uuid, super::supervisor::SignedRenewal), Failure> {
        let decode = |bytes| STANDARD.decode(bytes).map_err(|_| crypto_error());
        let envelope = decode(self.envelope)?;
        let signature = decode(self.signature)?;
        let Message::Grant(grant) = Message::decode(&envelope).map_err(|_| crypto_error())? else {
            return Err(crypto_error());
        };
        Ok((
            self.admission,
            grant.issuer,
            super::supervisor::SignedRenewal {
                envelope,
                signature,
            },
        ))
    }

    /// The caller obtained this complete reply from the pinned placement
    /// server. The horizon additionally needs a fresh signed store grant.
    pub(super) fn verify(
        &self,
        claim: Claim,
        subject: SubjectId,
        issuer: NodeActor,
        checkpoint: &Checkpoint,
    ) -> Result<PlacementAuthority, Failure> {
        let verified = self.verify_signed(claim.into(), subject, issuer, checkpoint)?;
        let Message::Grant(grant) = verified.message() else {
            return Err(crypto_error());
        };
        let target = grant.heartbeat.execution.target;
        let placement = grant.heartbeat.execution.placement;
        Ok(PlacementAuthority::from_verified(
            SupervisorGrant {
                target,
                placement,
                request: grant.heartbeat.request,
                duration_ns: grant.heartbeat.policy.duration.0,
            },
            AppliedPlacement { target, placement },
            Admission {
                target,
                placement,
                admitted: true,
                required_revocation: 0,
                applied_revocation: 0,
            },
        ))
    }
}

fn store_unavailable(operation: &'static str, error: impl std::fmt::Debug) -> Failure {
    tracing::warn!(
        request = "authorize",
        path = "placement_v1/authorize",
        operation,
        ?error,
        "first-placement authority unavailable"
    );
    Failure::Api(ErrorCode::Unavailable)
}

pub(super) async fn issue(
    store: &Arc<SqliteStore>,
    checkpoint: &Checkpoint,
    subject: SubjectId,
    credentials: (&PublicControlCa, &str),
    lane: &Arc<renewal::Lane>,
    claim: impl Into<Start>,
) -> Result<Grant, Failure> {
    let claim = claim.into();
    // The lane's pin, which its store marker must still match, is the only
    // epoch this control serves placements in.
    let epoch = claim.validate(subject, || {
        lane.authority_epoch(store)
            .map_err(|reason| store_unavailable("check_fixed_renewal_roster", reason))
    })?;
    if lane
        .check_membership(store)
        .await
        .map_err(|reason| store_unavailable("check_fixed_renewal_roster", reason))?
        != epoch
    {
        return Err(store_unavailable(
            "check_fixed_renewal_roster",
            "lane epoch changed",
        ));
    }
    let roster = roster_from_verified_checkpoint(checkpoint, epoch).ok_or_else(crypto_error)?;
    let authority = store
        .leader_command_authority()
        .await
        .map_err(|error| store_unavailable("leader_command_authority", error))?;
    lane.check_position(authority.membership)
        .map_err(|reason| store_unavailable("check_fixed_renewal_roster", reason))?;
    if !lane.permits_placement(&roster, claim.binding)
        || !roster.keys.contains_key(&authority.leader.node_id)
        || claim.heartbeat.policy != roster.policy(LeaseDuration(LEASE_DURATION_NS))
        || roster.id.index != authority.membership.index
        || roster.id.term != authority.membership.term
        || roster.id.leader != authority.membership.leader
    {
        tracing::debug!(leader = %authority.leader.node_id, term = authority.term, "placement roster or policy disagrees with current authority");
        return Err(Failure::Api(ErrorCode::Unavailable));
    }
    // Bind the entire permit and launch configuration to one committed view.
    // Apply rechecks the exact admission and the runnable binding.
    if claim.binding == LeaseBinding::Vm {
        if claim.protected_vm() {
            let enabled = store
                .vm_dispatch_enabled()
                .await
                .map_err(|error| store_unavailable("check_vm_dispatch_gate", error))?;
            if !enabled {
                return Err(Failure::Api(ErrorCode::Unavailable));
            }
        } else if !cfg!(any(test, feature = "native-host-fixture")) {
            return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
        }
        claim.read_vm_permit(store, subject).await?;
    }
    let response = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: claim.heartbeat.execution.generation,
            },
        })
        .await
        .map_err(|error| store_unavailable("read_lease_admission", error))?
        .map_err(Failure::Api)?;
    let View::LeaseAdmission(existing) = response.value else {
        return Err(crypto_error());
    };
    let admission = if let Some(admission) = existing {
        if !claim.matches(admission) || !claim.accepts_revocation(admission) {
            return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
        }
        admission
    } else {
        let barrier = store
            .leader_barrier()
            .await
            .map_err(|error| store_unavailable("leader_barrier", error))?;
        if barrier.leader != authority.leader || barrier.through.term != authority.term {
            tracing::debug!(
                expected_leader = %authority.leader.node_id,
                expected_term = authority.term,
                leader = %barrier.leader.node_id,
                term = barrier.through.term,
                index = barrier.through.index,
                "leadership changed at the admission barrier"
            );
            return Err(Failure::Api(ErrorCode::Unavailable));
        }
        let admission = LeaseAdmission {
            execution: renewal::execution(claim.heartbeat),
            binding: claim.binding,
            permit_id: claim.work.permit.id,
            admission: applied(barrier.through),
            required_revocation: if claim.protected_vm() {
                barrier.through.index
            } else {
                0
            },
            roster: position(roster.id),
            voter_keys_digest: claim.heartbeat.policy.voter_keys_digest,
        };
        let (_, receipt) = store
            .propose_leader_command_with_guard(
                authority,
                Command::V2(CommandV2 {
                    actor: Actor::Internal,
                    at: 0,
                    operation: None,
                    if_match: None,
                    mutation: Mutation::AdmitProtectedExecution { admission },
                }),
                (),
            )
            .await
            .map_err(|error| store_unavailable("propose_lease_admission", error))?;
        match receipt.outcome {
            Outcome::V1(Applied::Empty) => admission,
            Outcome::V1(Applied::Rejected(ErrorCode::Unavailable)) => {
                return Err(store_unavailable(
                    "apply_lease_admission",
                    ErrorCode::Unavailable,
                ));
            }
            Outcome::V1(Applied::Rejected(code)) => return Err(Failure::Api(code)),
            _ => {
                return Err(store_unavailable(
                    "apply_lease_admission",
                    "unexpected outcome",
                ))
            }
        }
    };
    // Admission may commit while a spec change or stop passes the first read.
    // Recheck the same launch digest against current committed work before issuing Start.
    if claim.protected_vm() {
        claim.read_vm_permit(store, subject).await?;
    }
    // Both initial and continuing horizons use the store's issuer obligation.
    // The host treats this result as first-placement authority only via this
    // authenticated route and its outstanding start request.
    let reply = renewal::grant(
        store,
        checkpoint,
        claim.heartbeat,
        credentials,
        renewal::Attempt::with_budget(authority.term, claim.retry, renewal::contact_budget()),
        lane,
    )
    .await
    .map_err(|error| store_unavailable("issue_initial_renewal", error))?;
    let (envelope, signature) = match reply {
        Reply::Renewal {
            envelope,
            signature,
        } => (envelope, signature),
        Reply::RenewalRefused {
            reason,
            not_submitted,
            ..
        } => {
            return Err(store_unavailable(
                "issue_initial_renewal",
                (reason, not_submitted),
            ));
        }
        _ => {
            return Err(store_unavailable(
                "issue_initial_renewal",
                "unexpected reply",
            ))
        }
    };
    Ok(Grant {
        nonce: claim.nonce,
        recipient: subject,
        admission,
        envelope,
        signature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_supervisor::{
        renewal::{Execution, LogId, RenewalGrant},
        ClockOrigin, Instant, Request,
    };
    use std::collections::{BTreeMap, BTreeSet};

    fn checkpoint_for(subject: SubjectId) -> (NodeActor, KeyPair, Checkpoint) {
        checkpoint_at(subject, EPOCH)
    }

    fn checkpoint_at(subject: SubjectId, epoch: u64) -> (NodeActor, KeyPair, Checkpoint) {
        let issuer = NodeActor {
            node_id: Uuid::from_u128(55),
            incarnation: 1,
        };
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        let ca = params.self_signed(&key).unwrap();
        let public = PublicControlCa::from_base64(&STANDARD.encode(ca.der())).unwrap();
        let checkpoint = Checkpoint {
            installation_id: subject.installation_id,
            epoch,
            position: Position {
                term: 1,
                index: 10,
                leader: issuer.node_id,
            },
            predecessor: None,
            voter_sets: vec![BTreeSet::from([issuer.node_id])],
            authorities: BTreeMap::from([(issuer.node_id, public)]),
            endpoints: Default::default(),
            api_endpoints: Default::default(),
            peers: Default::default(),
            leaf_pins: Default::default(),
            final_disposition: None,
            alternate_leaf_pins: Default::default(),
        };
        (issuer, key, checkpoint)
    }

    #[test]
    fn first_placement_checks_signed_horizon_and_full_committed_binding() {
        let (subject, dispatch) = super::super::executor::tests::fixture();
        let (issuer, key, checkpoint) = checkpoint_for(subject);
        let roster = roster_from_verified_checkpoint(
            &checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let work = dispatch.work;
        let heartbeat = Heartbeat {
            execution: Execution {
                target: canaveral_supervisor::Target {
                    installation: subject.installation_id,
                    host: subject.node_id,
                    workload: dispatch.assignment_id,
                },
                placement: canaveral_supervisor::Placement {
                    epoch: EPOCH,
                    incarnation: subject.incarnation,
                    generation: work.generation(),
                },
                generation: Uuid::from_u128(9),
            },
            request: Request {
                origin: ClockOrigin {
                    boot: Uuid::from_u128(19),
                    supervisor: 1,
                },
                challenge: 11,
                sent: Instant(500),
            },
            policy: roster.policy(LeaseDuration(LEASE_DURATION_NS)),
            term_floor: 1,
        };
        let claim = Claim {
            nonce: Uuid::from_u128(10),
            work,
            launch: container_launch_digest(&dispatch.spec, &dispatch.images),
            heartbeat,
            retry: false,
        };
        let signed = Message::Grant(RenewalGrant {
            heartbeat,
            issuer: issuer.node_id,
            renewal: LogId {
                term: 1,
                index: 15,
                leader: issuer.node_id,
            },
            required_revocation: 0,
        })
        .encode()
        .unwrap();
        let mut grant = Grant {
            nonce: claim.nonce,
            recipient: subject,
            admission: LeaseAdmission {
                execution: renewal::execution(heartbeat),
                binding: LeaseBinding::Container {
                    work,
                    launch: claim.launch,
                },
                permit_id: work.permit.id,
                admission: LeasePosition {
                    index: 11,
                    ..position(roster.id)
                },
                required_revocation: 0,
                roster: position(roster.id),
                voter_keys_digest: heartbeat.policy.voter_keys_digest,
            },
            envelope: STANDARD.encode(&signed),
            signature: STANDARD.encode(key.sign(&Message::signing_bytes(&signed)).unwrap()),
        };
        assert!(grant.verify(claim, subject, issuer, &checkpoint).is_ok());
        assert!(grant
            .verify(
                Claim {
                    nonce: Uuid::from_u128(23),
                    ..claim
                },
                subject,
                issuer,
                &checkpoint
            )
            .is_err());
        assert!(grant
            .verify(
                Claim {
                    heartbeat: Heartbeat {
                        request: Request {
                            challenge: 12,
                            ..heartbeat.request
                        },
                        ..heartbeat
                    },
                    ..claim
                },
                subject,
                issuer,
                &checkpoint
            )
            .is_err());
        grant.recipient.incarnation += 1;
        assert!(grant.verify(claim, subject, issuer, &checkpoint).is_err());
        grant.recipient = subject;
        grant.admission.admission.index = 15;
        assert!(grant.verify(claim, subject, issuer, &checkpoint).is_err());
        grant.admission.admission.index = 11;
        let exact = grant.admission.binding;
        grant.admission.binding = LeaseBinding::Vm;
        assert!(grant.verify(claim, subject, issuer, &checkpoint).is_err());
        let mut changed = work;
        changed.permit.reservation_revision = Some(19);
        grant.admission.binding = LeaseBinding::Container {
            work: changed,
            launch: claim.launch,
        };
        assert!(grant.verify(claim, subject, issuer, &checkpoint).is_err());
        // An admission for a different spec, such as another command, or pins.
        let mut substituted = dispatch.spec.clone();
        let PermanentConfig::Service(service) = &mut substituted.workload else {
            unreachable!()
        };
        service.containers.push(ServiceContainer {
            name: "client".into(),
            image: ImageRef {
                id: Uuid::from_u128(5),
            },
            resources: Resources::default(),
            ports: Vec::new(),
            health_check: None,
            restart_policy: RestartPolicy::Never,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: Some(vec!["/bin/sh".into()]),
            args: None,
        });
        grant.admission.binding = LeaseBinding::Container {
            work,
            launch: container_launch_digest(&substituted, &dispatch.images),
        };
        assert!(grant.verify(claim, subject, issuer, &checkpoint).is_err());
        grant.admission.binding = exact;
        grant.signature = STANDARD.encode([1; 64]);
        assert!(grant.verify(claim, subject, issuer, &checkpoint).is_err());
    }
    #[test]
    fn protected_vm_admission_requires_the_committed_launch_and_signed_revocation() {
        use canaveral_domain::testing::compute::{vm_object, vm_spec};

        let (subject, dispatch) = super::super::executor::tests::fixture();
        let Collection::Permanent { project, .. } = dispatch.work.object.collection else {
            unreachable!();
        };
        let work = PermanentWork {
            object: vm_object(project, Uuid::from_u128(77)),
            replica: 0,
            permit: ReportPermit {
                protection: PermanentProtection::FailoverProtected,
                ..dispatch.work.permit
            },
        };
        let spec = vm_spec("x86_64");
        let PermanentConfig::Vm(vm) = &spec.workload else {
            unreachable!();
        };
        let launch = vm_launch_digest(vm);
        let (issuer, key, checkpoint) = checkpoint_for(subject);
        let roster = roster_from_verified_checkpoint(
            &checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let heartbeat = Heartbeat {
            execution: Execution {
                target: canaveral_supervisor::Target {
                    installation: subject.installation_id,
                    host: subject.node_id,
                    workload: permanent_assignment(work.object, work.replica),
                },
                placement: canaveral_supervisor::Placement {
                    epoch: EPOCH,
                    incarnation: subject.incarnation,
                    generation: work.generation(),
                },
                generation: Uuid::from_u128(9),
            },
            request: Request {
                origin: ClockOrigin {
                    boot: Uuid::from_u128(19),
                    supervisor: 1,
                },
                challenge: 11,
                sent: Instant(500),
            },
            policy: roster.policy(LeaseDuration(LEASE_DURATION_NS)),
            term_floor: 1,
        };
        let claim = VmClaim {
            nonce: Uuid::from_u128(11),
            work,
            launch: Some(launch),
            heartbeat,
            retry: false,
        };
        let start = Start::from(claim);
        let mut view = PermanentExecution {
            resource: PermanentResource {
                id: work.object.id,
                project,
                spec,
                version: work.generation(),
                generation: work.generation(),
                state: PermanentState::Desired,
                managed_by: PermanentManager::Direct,
                drift: None,
                observed: vec![],
                conditions: vec![],
                replica_steps: vec![],
                ingress_routes: vec![],
            },
            permit: Some(work.permit),
            runnable: true,
            reservation: None,
            reservation_revision: work.permit.reservation_revision,
            protection: PermanentProtection::FailoverProtected,
            runs: vec![],
            restart_blocked: false,
            restart_reserved: false,
            refresh_service_readiness: false,
            retiring_replica: None,
            volumes: VolumeRequirements {
                node: None,
                access: VolumeAccess::Ready,
            },
            restart_due: false,
            granted_volumes: vec![],
        };
        let bootstrap = || Ok(AuthorityEpoch::BOOTSTRAP);
        assert!(start.validate(subject, bootstrap).is_ok());
        assert!(start.check_vm_permit(&view).is_ok());
        assert!(Start::from(VmClaim {
            launch: None,
            ..claim
        })
        .validate(subject, bootstrap)
        .is_err());
        let PermanentConfig::Vm(vm) = &mut view.resource.spec.workload else {
            unreachable!();
        };
        vm.architecture = "aarch64".into();
        assert!(start.check_vm_permit(&view).is_err());
        let PermanentConfig::Vm(vm) = &mut view.resource.spec.workload else {
            unreachable!();
        };
        vm.architecture = "x86_64".into();
        view.resource.generation += 1;
        assert!(start.check_vm_permit(&view).is_err());
        view.resource.generation -= 1;
        view.permit.as_mut().unwrap().id += 1;
        assert!(start.check_vm_permit(&view).is_err());

        let grant = |committed, signed_revocation| {
            let signed = Message::Grant(RenewalGrant {
                heartbeat,
                issuer: issuer.node_id,
                renewal: LogId {
                    index: 15,
                    ..roster.id
                },
                required_revocation: signed_revocation,
            })
            .encode()
            .unwrap();
            Grant {
                nonce: claim.nonce,
                recipient: subject,
                admission: LeaseAdmission {
                    execution: renewal::execution(heartbeat),
                    binding: LeaseBinding::Vm,
                    permit_id: work.permit.id,
                    admission: LeasePosition {
                        index: 11,
                        ..position(roster.id)
                    },
                    required_revocation: committed,
                    roster: position(roster.id),
                    voter_keys_digest: heartbeat.policy.voter_keys_digest,
                },
                envelope: STANDARD.encode(&signed),
                signature: STANDARD.encode(key.sign(&Message::signing_bytes(&signed)).unwrap()),
            }
        };
        assert!(grant(11, 11)
            .verified_vm(claim, subject, issuer, &checkpoint)
            .is_ok());
        for (committed, signed) in [(0, 0), (12, 12), (11, 10)] {
            assert!(grant(committed, signed)
                .verified_vm(claim, subject, issuer, &checkpoint)
                .is_err());
        }
    }

    /// The member accepts a grant only for an execution of the epoch its own
    /// verified checkpoint fixes. The claim's epoch never selects it.
    #[test]
    fn first_placement_verifies_the_epoch_of_the_local_checkpoint() {
        let (subject, dispatch) = super::super::executor::tests::fixture();
        let work = dispatch.work;
        let attempt = |local: u64, claimed: u64| {
            let (issuer, key, checkpoint) = checkpoint_at(subject, local);
            let roster =
                roster_from_verified_checkpoint(&checkpoint, AuthorityEpoch::new(local).unwrap())
                    .unwrap();
            let heartbeat = Heartbeat {
                execution: Execution {
                    target: canaveral_supervisor::Target {
                        installation: subject.installation_id,
                        host: subject.node_id,
                        workload: dispatch.assignment_id,
                    },
                    placement: canaveral_supervisor::Placement {
                        epoch: claimed,
                        incarnation: subject.incarnation,
                        generation: work.generation(),
                    },
                    generation: Uuid::from_u128(9),
                },
                request: Request {
                    origin: ClockOrigin {
                        boot: Uuid::from_u128(19),
                        supervisor: 1,
                    },
                    challenge: 11,
                    sent: Instant(500),
                },
                policy: roster.policy(LeaseDuration(LEASE_DURATION_NS)),
                term_floor: 1,
            };
            let claim = Claim {
                nonce: Uuid::from_u128(10),
                work,
                launch: container_launch_digest(&dispatch.spec, &dispatch.images),
                heartbeat,
                retry: false,
            };
            let signed = Message::Grant(RenewalGrant {
                heartbeat,
                issuer: issuer.node_id,
                renewal: LogId {
                    index: 15,
                    ..roster.id
                },
                required_revocation: 0,
            })
            .encode()
            .unwrap();
            let grant = Grant {
                nonce: claim.nonce,
                recipient: subject,
                admission: LeaseAdmission {
                    execution: renewal::execution(heartbeat),
                    binding: LeaseBinding::Container {
                        work,
                        launch: claim.launch,
                    },
                    permit_id: work.permit.id,
                    admission: LeasePosition {
                        index: 11,
                        ..position(roster.id)
                    },
                    required_revocation: 0,
                    roster: position(roster.id),
                    voter_keys_digest: heartbeat.policy.voter_keys_digest,
                },
                envelope: STANDARD.encode(&signed),
                signature: STANDARD.encode(key.sign(&Message::signing_bytes(&signed)).unwrap()),
            };
            grant.verify(claim, subject, issuer, &checkpoint).map(drop)
        };
        for local in [1, 2, 3] {
            assert!(attempt(local, local).is_ok(), "epoch {local}");
        }
        for (local, claimed) in [(1, 2), (2, 1), (2, 3), (3, 2)] {
            assert!(
                matches!(
                    attempt(local, claimed),
                    Err(Failure::Api(ErrorCode::PermanentReportAuthority))
                ),
                "local {local}, claimed {claimed}"
            );
        }
    }

    /// Validation compares with the epoch its caller trusts, and asks for it
    /// only after the claim is well formed: a malformed claim is refused as
    /// such even while the local epoch is unavailable.
    #[test]
    fn claim_validation_takes_the_epoch_from_its_caller_after_the_shape() {
        let (subject, dispatch) = super::super::executor::tests::fixture();
        let (_, _, checkpoint) = checkpoint_for(subject);
        let roster =
            roster_from_verified_checkpoint(&checkpoint, AuthorityEpoch::BOOTSTRAP).unwrap();
        let claim = |claimed: u64, nonce: u128| {
            Start::from(Claim {
                nonce: Uuid::from_u128(nonce),
                work: dispatch.work,
                launch: container_launch_digest(&dispatch.spec, &dispatch.images),
                heartbeat: Heartbeat {
                    execution: Execution {
                        target: canaveral_supervisor::Target {
                            installation: subject.installation_id,
                            host: subject.node_id,
                            workload: dispatch.assignment_id,
                        },
                        placement: canaveral_supervisor::Placement {
                            epoch: claimed,
                            incarnation: subject.incarnation,
                            generation: dispatch.work.generation(),
                        },
                        generation: Uuid::from_u128(9),
                    },
                    request: Request {
                        origin: ClockOrigin {
                            boot: Uuid::from_u128(19),
                            supervisor: 1,
                        },
                        challenge: 11,
                        sent: Instant(500),
                    },
                    policy: roster.policy(LeaseDuration(LEASE_DURATION_NS)),
                    term_floor: 1,
                },
                retry: false,
            })
        };
        let at = |epoch| move || Ok(AuthorityEpoch::new(epoch).unwrap());
        assert_eq!(
            claim(2, 10).validate(subject, at(2)).ok(),
            AuthorityEpoch::new(2)
        );
        assert!(matches!(
            claim(1, 10).validate(subject, at(2)),
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
        assert!(matches!(
            claim(2, 10).validate(subject, at(1)),
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
        // An unavailable local epoch keeps its own refusal for a sound claim.
        let unavailable = || Err(Failure::Api(ErrorCode::Unavailable));
        assert!(matches!(
            claim(1, 10).validate(subject, unavailable),
            Err(Failure::Api(ErrorCode::Unavailable))
        ));
        // A malformed claim is refused before the source is asked.
        let asked = std::cell::Cell::new(false);
        assert!(matches!(
            claim(1, 0).validate(subject, || {
                asked.set(true);
                Err(Failure::Api(ErrorCode::Unavailable))
            }),
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
        assert!(!asked.get());
    }
}
