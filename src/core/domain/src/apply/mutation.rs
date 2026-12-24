use super::*;

mod cluster;
pub(super) mod recovery_key;
#[cfg(test)]
pub(super) use super::compose::cluster::prepare as prepare_cluster;
pub(super) use super::compose::cluster::{ephemeral_assign, ephemeral_unassign};
use super::identity::setup::put_bootstrap_setup;
pub(super) use cluster::{
    assignment_reserved, assignment_target, bump_ledger, cluster_guard, lease_revision,
    newly_fences, node_defaults, remove_node, reserve, set_placement_hold, unassign,
    PlacementHolds,
};
// Cluster's typed view: peers read nodes and ledgers through it.
pub(super) use cluster::view as cluster_view;
// Cluster's half of a survivor's return after recovery (D32).
pub(super) use cluster::rejoin as cluster_rejoin;
// Cluster's reservation port for Environment, with `cluster_view::node_at`,
// `assignment_reserved` and `compose::cluster`'s assignment handoff.
pub(super) use cluster::{
    could_ever_place, drain_target, expect_ledger_revision, fence_vm_permit, placement_nodes,
    replacement_reservation,
};
// Only `compose::cluster` calls Cluster's own command handler.
pub(super) use cluster::prepare as cluster_commands;
// Cluster's handlers still find objects through Identity's tenant lookup.
use super::identity::tenant::any_object;

pub(super) struct Access {
    pub action: Action,
    pub target: Target,
    pub method: Option<&'static str>,
    pub path: String,
}

/// A lease generation Environment publishes in a plan. Environment alone
/// advances a request's generation; composition hands each event to
/// Identity, which stages the request's `LeaseCredential` from it, so neither
/// owner imports the other.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum LeaseGeneration {
    /// A waiting request was submitted at `generation`.
    Started { object: Object, generation: u64 },
    /// The request left the waiting and running states.
    Ended { object: Object },
}

pub(super) struct Plan {
    pub outcome: Applied,
    pub writes: Vec<(RecordKey, Record)>,
    pub events: Vec<(Subject, Change)>,
    /// Lease generations Environment published, in emission order.
    /// Composition applies them after the writes.
    pub lease_generations: Vec<LeaseGeneration>,
    /// Keys staged through an owner's typed port. The ownership check in
    /// test builds accepts them without an inventory row.
    #[cfg(any(test, feature = "testing"))]
    pub ported: Vec<RecordKey>,
}

impl Plan {
    pub fn new(outcome: Applied) -> Self {
        Self {
            outcome,
            writes: Vec::new(),
            events: Vec::new(),
            lease_generations: Vec::new(),
            #[cfg(any(test, feature = "testing"))]
            ported: Vec::new(),
        }
    }

    /// Publishes a lease generation event for composition to hand to
    /// Identity.
    pub(super) fn lease_generation(&mut self, event: LeaseGeneration) {
        self.lease_generations.push(event);
    }

    pub(super) fn get(
        &self,
        reader: &impl Reader,
        key: &RecordKey,
    ) -> StorageResult<Option<Record>> {
        match self
            .writes
            .iter()
            .rev()
            .find(|(candidate, _)| candidate == key)
        {
            Some((_, Record::Pruned)) => Ok(None),
            Some((_, row)) => Ok(Some(row.clone())),
            None => reader.get(key),
        }
    }

    /// The adapter for handlers whose owner has no typed port yet.
    pub(super) fn put(&mut self, key: RecordKey, row: Record) {
        self.writes.push((key, row));
    }

    /// Stages a write an owner's port built from its typed key.
    pub(super) fn stage(&mut self, staged: super::scope::Staged) {
        let (key, record) = staged.into_write();
        #[cfg(any(test, feature = "testing"))]
        self.ported.push(key.clone());
        self.writes.push((key, record));
    }

    /// An owner's typed view of `reader` with this plan's writes laid over it.
    pub(super) fn view<'a>(&'a self, reader: &'a dyn Reader) -> super::scope::OwnerView<'a> {
        super::scope::OwnerView::new(reader, &self.writes)
    }

    pub(super) fn upsert(&mut self, subject: Subject, value: Resource) {
        self.put(RecordKey::Subject(subject), Record::Resource(value.clone()));
        if !matches!(subject, Subject::Account(_)) {
            self.events
                .push((subject, Change::Upsert { resource: value }));
        }
    }

    pub(super) fn returning(subject: Subject, value: Resource) -> Self {
        let mut plan = Self::new(Applied::Resource(value.clone()));
        plan.upsert(subject, value);
        plan
    }

    pub(super) fn delete(&mut self, object: Object, version: Version) -> Decision<()> {
        let subject = Subject::Object(object);
        self.put(RecordKey::Subject(subject), Record::Tombstone);
        let version = version.checked_add(1).ok_or(StoreError::Corrupt)?;
        self.events.push((subject, Change::Delete { version }));
        Ok(())
    }
}

pub(super) fn mutation_access(mutation: &Mutation) -> Decision<Access> {
    if let Some(access) = network::access(mutation) {
        return access;
    }
    use Mutation::*;
    let (route, target, ids): (HttpRoute, Target, &[Uuid]) = match *mutation {
        IssueIngressProjection { .. } => {
            return Ok(Access {
                action: Action::Internal,
                target: Target::Public,
                method: None,
                path: String::new(),
            })
        }
        SetHostnameLimits { .. } => (
            route(OperationId::SetHostnameLimits),
            Target::Installation,
            &[],
        ),
        SetSharedWebListeners { ref node_id, .. } => (
            route(OperationId::SetSharedWebListeners),
            Target::Installation,
            std::slice::from_ref(node_id),
        ),
        // Network describes these through `network::access` above.
        ClaimHostname { .. } | VerifyHostname { .. } | WithdrawHostname { .. } => {
            return Err(StoreError::Corrupt.into())
        }
        AuthorizeHostnameServing { route, .. } => {
            return permanent::internal_path(route, "hostname-serving")
        }
        ObserveHostnameNode { route, .. } => {
            return permanent::internal_path(route, "hostname-observe")
        }
        CheckHostnameWrappingKey { .. } | UpdateHostnameAcmeAccount { .. } => {
            return Ok(Access {
                action: Action::Internal,
                target: Target::Public,
                method: None,
                path: String::new(),
            });
        }
        RefreshHostnameProof { .. } | BeginHostnameOrder { .. } | UpdateHostnameOrder { .. } => {
            // Claim generations and order revisions guard these internal
            // commands. The controller polls without public operation receipts.
            return Ok(Access {
                action: Action::Internal,
                target: Target::Public,
                method: None,
                path: String::new(),
            });
        }
        FinishHostnameOrder { route, .. } => {
            return permanent::internal_path(route, "hostname-finish-order")
        }
        SetIngressLimits { .. } => (
            route(OperationId::SetIngressLimits),
            Target::Installation,
            &[],
        ),
        SetIngressAddresses { ref node_id, .. } => (
            route(OperationId::SetIngressAddresses),
            Target::Installation,
            &[*node_id],
        ),
        SetIngressDelegation { project, .. } => (
            route(OperationId::SetIngressDelegation),
            Target::Installation,
            &[project.organisation_id, project.project_id],
        ),
        SetIngressPermission { .. } | PublishIngress { .. } | WithdrawIngress { .. } => {
            return Err(StoreError::Corrupt.into())
        }
        ConfirmIngressWithdrawal { route, .. } => {
            return permanent::internal_path(route, "ingress-withdrawn")
        }
        RemotePlacement { .. } => {
            return Ok(Access {
                action: Action::Internal,
                target: Target::Public,
                method: None,
                path: String::new(),
            })
        }
        CreateDatabase { object, .. } => {
            return database::access(object, route(OperationId::CreateDatabase), true)
        }
        BindDatabase { object, .. } => {
            return database::access(object, route(OperationId::BindDatabase), false)
        }
        CreateVolume { object, .. } => {
            return storage::access(object, route(OperationId::CreateVolume), true)
        }
        GrowVolume { object, .. } => {
            return storage::access(object, route(OperationId::GrowVolume), false)
        }
        DeleteVolume { object } => {
            return storage::access(object, route(OperationId::DeleteVolume), false)
        }
        AllocateVolume { object, .. } => return storage::internal_access(object, "allocate"),
        ReportVolume { object, .. } => return storage::internal_access(object, "report"),
        BeginVolumeOperation { object, .. } => return storage::internal_access(object, "dispatch"),
        ClearVolumeHold { object, .. } => {
            return storage::access(object, route(OperationId::ClearVolumeHold), false)
        }
        DiscardVolumeCopy { object, .. } => {
            return storage::access(object, route(OperationId::DiscardVolumeCopy), false)
        }
        GrantVolumeAttachments { work } => {
            return permanent::internal_path(work.object, "grant-volumes")
        }
        RefreshPermanentVolumes { object, .. } => {
            return permanent::internal_path(object, "volume-status")
        }
        CreatePermanent { object, .. } | CreateClusterVm { object, .. } => {
            return permanent::path(object, "PUT", Action::WritePermanent)
        }
        EditPermanent { object, .. } => {
            return permanent::path(object, "PATCH", Action::WritePermanent)
        }
        DeletePermanent { object } => {
            return permanent::path(object, "DELETE", Action::WritePermanent)
        }
        ManagePermanent { object, .. } => {
            return permanent::path(object, "PUT", Action::ManagePermanent)
        }
        PermitPermanentReport { object, .. } => return permanent::internal_path(object, "permit"),
        ReportPermanent { object, .. } => return permanent::internal_path(object, "report"),
        SetPermanentProtection { object, .. } => {
            return permanent::internal_path(object, "protection")
        }
        ReportServiceProbe { work, .. } => return permanent::internal_path(work.object, "probe"),
        RefreshServiceReadiness { work } => {
            return permanent::internal_path(work.object, "readiness")
        }
        UpdatePermanentRun { work, .. } => {
            return permanent::internal_path(work.object, "execution")
        }
        FencePermanentExecution { object, .. } => return permanent::internal_path(object, "fence"),
        FinishServiceScaleDown { object, .. } => {
            return permanent::internal_path(object, "finish-scale-down")
        }
        ConfirmPermanentRemoval { object } => {
            return permanent::internal_path(object, "confirm-removal")
        }
        Initialise { .. }
        | RefreshOperatorSetup { .. }
        | AdmitProtectedExecution { .. }
        | RenewProtectedExecution { .. }
        | ObserveProtectedHostSilence { .. }
        | SetLossTimingProfile { .. }
        | DeclareProtectedHostLost { .. }
        | RetireProtectedExecution { .. } => {
            return Ok(Access {
                action: Action::Internal,
                target: Target::Public,
                method: None,
                path: String::new(),
            });
        }
        ObserveHost { .. } | ReportInventory { .. } | ConfirmControlSet { .. } => {
            return Ok(Access {
                action: Action::Internal,
                target: Target::Public,
                method: None,
                path: String::new(),
            })
        }
        EnrolNode { node_id, .. } => return Ok(cluster::internal_access("enrol", node_id)),
        ActivateNode { node, .. } => return Ok(cluster::internal_access("activate", node.node_id)),
        PublishControlCa { node, .. } => {
            return Ok(cluster::internal_access("publish-control-ca", node.node_id))
        }
        AssignPermanent { object, .. } => return permanent::internal_path(object, "assign"),
        WithdrawUnadmittedVm { work } => return permanent::internal_path(work.object, "withdraw"),
        Assign { .. } | Unassign { .. } => {
            return Ok(cluster::internal_access("scheduler", Uuid::nil()))
        }
        SetPlacementHold { node, .. } => {
            return Ok(cluster::internal_access("placement-hold", node.node_id))
        }
        ReplaceNodeEnrolmentKey { node, .. } => {
            return Ok(cluster::internal_access(
                "replace-node-enrolment-key",
                node.node_id,
            ))
        }
        ConfigureNode { node, .. } => (
            route(OperationId::EditNode),
            Target::Object(obj(Collection::Nodes, node.node_id)),
            &[node.node_id],
        ),
        RemoveNode { node, .. } => (
            route(OperationId::RemoveNode),
            Target::Installation,
            &[node.node_id],
        ),
        SetNodeDraining { node, .. } => (
            route(OperationId::SetNodePlacement),
            Target::Installation,
            &[node.node_id],
        ),
        RotateNodeIdentity { node, .. } => (
            route(OperationId::RotateNodeIdentity),
            Target::Installation,
            &[node.node_id],
        ),
        SetNodeDefaults { .. } => (
            route(OperationId::SetNodeDefaults),
            Target::Installation,
            &[],
        ),
        CreateJoinToken { id, .. } => (
            route(OperationId::CreateJoinToken),
            Target::Installation,
            &[id],
        ),
        RevokeJoinToken { id } => (
            route(OperationId::RevokeJoinToken),
            Target::Installation,
            &[id],
        ),
        EditInstallation { .. } => (
            route(OperationId::EditInstallation),
            Target::Installation,
            &[],
        ),
        RegisterRecoveryKey { .. } => (
            route(OperationId::RegisterRecoveryKey),
            Target::Installation,
            &[],
        ),
        RotateRecoveryKey { .. } => (
            route(OperationId::RotateRecoveryKey),
            Target::Installation,
            &[],
        ),
        EditNode { node_id, .. } => (
            route(OperationId::EditNode),
            Target::Object(obj(Collection::Nodes, node_id)),
            &[node_id],
        ),
        RelativeTime {
            mutation: ref inner,
            ..
        } if matches!(
            **inner,
            CreateOrganisation { setup: Some(_), .. }
                | CreateOrganisationMember { .. }
                | IssueSetup { .. }
                | IssueFirstOwnerSetup { .. }
                | SignIn { .. }
                | SubmitEphemeral { .. }
                | RenewEphemeral { .. }
        ) =>
        {
            return mutation_access(inner)
        }
        RelativeTime { .. } => return Err(ErrorCode::InvalidRequest.into()),
        AdvanceClock { .. } => return Err(StoreError::Corrupt.into()),
        SetEphemeralCeiling {
            organisation_id, ..
        } => (
            route(OperationId::SetOrganisationEphemeralCeiling),
            Target::Organisation(organisation_id),
            &[organisation_id],
        ),
        SetEphemeralPolicy { scope, .. } => match scope {
            EphemeralScope::Organisation { organisation_id } => (
                route(OperationId::SetOrganisationEphemeralPolicy),
                Target::Organisation(organisation_id),
                &[organisation_id],
            ),
            EphemeralScope::Project { project } => (
                route(OperationId::SetProjectEphemeralPolicy),
                Target::Project(project),
                &[project.organisation_id, project.project_id],
            ),
        },
        SubmitEphemeral {
            project,
            request_id,
            ..
        } => (
            route(OperationId::SubmitEphemeral),
            Target::Project(project),
            &[project.organisation_id, project.project_id, request_id],
        ),
        CancelEphemeral {
            project,
            request_id,
            ..
        } => (
            route(OperationId::CancelEphemeral),
            Target::Project(project),
            &[project.organisation_id, project.project_id, request_id],
        ),
        RenewEphemeral {
            project,
            request_id,
            ..
        } => (
            route(OperationId::RenewEphemeral),
            Target::Project(project),
            &[project.organisation_id, project.project_id, request_id],
        ),
        ReleaseEphemeral {
            project,
            request_id,
            ..
        } => (
            route(OperationId::ReleaseEphemeral),
            Target::Project(project),
            &[project.organisation_id, project.project_id, request_id],
        ),
        IssueLeaseKey { scope, .. } => (
            route(OperationId::IssueLeaseKey),
            Target::Project(scope.project),
            &[
                scope.project.organisation_id,
                scope.project.project_id,
                scope.request_id,
                scope.lease_id,
            ],
        ),
        AdmitEphemeral { .. }
        | ReadyEphemeral { .. }
        | ExpireEphemeral { .. }
        | NoticeEphemeralPreemption { .. }
        | CancelEphemeralPreemption { .. }
        | FinishEphemeralPreemption { .. }
        | FailEphemeral { .. }
        | DestroyEphemeral { .. } => return Ok(cluster::internal_access("ephemeral", Uuid::nil())),
        CreateOrganisation {
            organisation_id, ..
        } => (
            route(OperationId::CreateOrganisation),
            Target::Installation,
            &[organisation_id],
        ),
        EditOrganisation {
            organisation_id, ..
        } => (
            route(OperationId::EditOrganisation),
            Target::Object(obj(Collection::Organisations, organisation_id)),
            &[organisation_id],
        ),
        CreateOrganisationMember {
            organisation_id,
            member_id,
            ..
        } => (
            route(OperationId::CreateOrganisationMember),
            Target::Organisation(organisation_id),
            &[organisation_id, member_id],
        ),
        EditOrganisationMember {
            organisation_id,
            member_id,
            ..
        } => (
            route(OperationId::EditOrganisationMember),
            Target::Object(obj(
                Collection::OrganisationMembers { organisation_id },
                member_id,
            )),
            &[organisation_id, member_id],
        ),
        IssueSetup {
            organisation_id,
            member_id,
            ref setup,
            ..
        } => (
            route(OperationId::IssueSetupCredential),
            Target::Object(obj(
                Collection::OrganisationMembers { organisation_id },
                member_id,
            )),
            &[organisation_id, setup.id],
        ),
        IssueFirstOwnerSetup {
            organisation_id, ..
        } => (
            route(OperationId::IssueFirstOwnerSetup),
            Target::Organisation(organisation_id),
            &[organisation_id],
        ),
        CreateProject { project, .. } => (
            route(OperationId::CreateProject),
            Target::Organisation(project.organisation_id),
            &[project.organisation_id, project.project_id],
        ),
        EditProject { project, .. } => (
            route(OperationId::EditProject),
            Target::Object(project_object(project)),
            &[project.organisation_id, project.project_id],
        ),
        CreateProjectMember {
            project, member_id, ..
        } => (
            route(OperationId::CreateProjectMember),
            Target::Project(project),
            &[project.organisation_id, project.project_id, member_id],
        ),
        EditProjectMember {
            project, member_id, ..
        } => (
            route(OperationId::EditProjectMember),
            Target::Object(obj(Collection::ProjectMembers { project }, member_id)),
            &[project.organisation_id, project.project_id, member_id],
        ),
        CreateProjectKey {
            project, key_id, ..
        } => (
            route(OperationId::CreateProjectKey),
            Target::Project(project),
            &[project.organisation_id, project.project_id, key_id],
        ),
        Delete { object } => {
            let (route, ids): (HttpRoute, &[Uuid]) = match object.collection {
                Collection::Projects { organisation_id } => (
                    route(OperationId::DeleteProject),
                    &[organisation_id, object.id],
                ),
                Collection::OrganisationMembers { organisation_id } => (
                    route(OperationId::DeleteOrganisationMember),
                    &[organisation_id, object.id],
                ),
                Collection::ProjectMembers { project } => (
                    route(OperationId::DeleteProjectMember),
                    &[project.organisation_id, project.project_id, object.id],
                ),
                Collection::ProjectKeys { project } => (
                    route(OperationId::DeleteProjectKey),
                    &[project.organisation_id, project.project_id, object.id],
                ),
                _ => return Err(ErrorCode::NotFound.into()),
            };
            return Ok(Access {
                action: route.action(),
                target: Target::Object(object),
                method: Some(route.method),
                path: route.path(ids),
            });
        }
        EditMe { .. } => (route(OperationId::EditMe), Target::Public, &[]),
        RedeemSetup { .. } | AcceptSetup { .. } => {
            (route(OperationId::RedeemSetup), Target::Public, &[])
        }
        SignIn { session_id, .. } => (route(OperationId::SignIn), Target::Public, &[session_id]),
        SignOut => (route(OperationId::SignOut), Target::Public, &[]),
    };
    let action = if route == operation::route(OperationId::SignIn) {
        Action::Internal
    } else {
        route.action()
    };
    Ok(Access {
        action,
        target,
        method: Some(route.method),
        path: route.path(ids),
    })
}

pub(super) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    prepare_under(
        reader,
        identity,
        command,
        CommandRules::for_mutation(command),
    )
}

pub(super) fn prepare_under(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    rules: CommandRules,
) -> Decision<Plan> {
    let at = command.at;
    let version = command.if_match;
    match &command.mutation {
        mutation if network::owns(mutation) => network::prepare(
            reader,
            identity,
            command,
            &super::endpoint_projection::ComposedEndpoints { reader },
        ),
        Mutation::RemotePlacement {
            controller,
            time,
            action,
        } => container::placement::prepare(
            reader,
            &environment::Quota,
            &environment::Holds,
            identity,
            command,
            *controller,
            *time,
            action,
        ),
        Mutation::CreateDatabase { .. } | Mutation::BindDatabase { .. } => {
            database::prepare(reader, command)
        }
        Mutation::CreateVolume { .. }
        | Mutation::GrowVolume { .. }
        | Mutation::DeleteVolume { .. }
        | Mutation::AllocateVolume { .. }
        | Mutation::BeginVolumeOperation { .. }
        | Mutation::ReportVolume { .. }
        | Mutation::ClearVolumeHold { .. }
        | Mutation::DiscardVolumeCopy { .. }
        | Mutation::GrantVolumeAttachments { .. }
        | Mutation::RefreshPermanentVolumes { .. } => storage::prepare(reader, identity, command),
        Mutation::CreatePermanent { .. }
        | Mutation::CreateClusterVm { .. }
        | Mutation::EditPermanent { .. }
        | Mutation::DeletePermanent { .. }
        | Mutation::ManagePermanent { .. }
        | Mutation::PermitPermanentReport { .. }
        | Mutation::ReportPermanent { .. }
        | Mutation::SetPermanentProtection { .. }
        | Mutation::ReportServiceProbe { .. }
        | Mutation::RefreshServiceReadiness { .. }
        | Mutation::UpdatePermanentRun { .. }
        | Mutation::FencePermanentExecution { .. }
        | Mutation::FinishServiceScaleDown { .. }
        | Mutation::ConfirmPermanentRemoval { .. } => {
            permanent::prepare_under(reader, &environment::Quota, identity, command, rules)
        }
        Mutation::RelativeTime { .. } | Mutation::AdvanceClock { .. } => {
            Err(StoreError::Corrupt.into())
        }
        Mutation::Initialise {
            control_only,
            lab_loss_timing,
            protected_host_failover,
            installation_id,
            node_id,
            installation_name,
            node_name,
            inventory,
            operator_setup,
        } => {
            if resource(reader, Subject::Installation)?.is_some() {
                return Ok(Plan::new(Applied::Empty));
            }
            name(installation_name)?;
            name(node_name)?;
            expiry(at, operator_setup.expires_at, MAX_SETUP_LIFETIME)?;
            let mut plan = Plan::new(Applied::Empty);
            plan.put(
                RecordKey::Maintenance,
                Record::Maintenance(Maintenance {
                    at,
                    ..maintenance::clock(reader)?
                }),
            );
            if *lab_loss_timing {
                plan.put(RecordKey::LabLossTiming, Record::LabLossTiming);
            }
            if *protected_host_failover {
                plan.put(
                    RecordKey::ProtectedHostFailover,
                    Record::ProtectedHostFailover,
                );
            }
            plan.upsert(
                Subject::Installation,
                Resource::Installation(Installation {
                    id: *installation_id,
                    name: installation_name.clone(),
                    created_at: at,
                    version: 1,
                }),
            );
            let node = obj(Collection::Nodes, *node_id);
            let mut cluster = NodeCluster {
                joined_at: at,
                updated_at: at,
                ..NodeCluster::default()
            };
            if *control_only {
                cluster.roles.host.clear();
            }
            let resource = Resource::Node(Node {
                id: *node_id,
                name: node_name.clone(),
                created_at: at,
                version: 1,
                inventory: inventory.clone(),
                cluster: Box::new(cluster),
            });
            plan.outcome = Applied::Resource(resource.clone());
            plan.upsert(Subject::Object(node), resource);
            put_bootstrap_setup(&mut plan, operator_setup);
            Ok(plan)
        }
        Mutation::RegisterRecoveryKey { public_key } => {
            recovery_key::register(reader, at, public_key)
        }
        Mutation::RotateRecoveryKey {
            public_key,
            nonce,
            signature,
        } => recovery_key::rotate(reader, at, version, public_key, *nonce, signature),
        Mutation::EditInstallation { name: new_name } => {
            name(new_name)?;
            let Some(Resource::Installation(mut value)) = resource(reader, Subject::Installation)?
            else {
                return Err(ErrorCode::NotFound.into());
            };
            expect_version(value.version, version)?;
            value.name.clone_from(new_name);
            Ok(Plan::returning(
                Subject::Installation,
                bumped(Resource::Installation(value))?,
            ))
        }
        Mutation::EditNode {
            node_id,
            incarnation,
            name: new_name,
        } => {
            name(new_name)?;
            let object = obj(Collection::Nodes, *node_id);
            let mut value = cluster_view::node_at(
                reader,
                NodeActor {
                    node_id: *node_id,
                    incarnation: *incarnation,
                },
            )?;
            expect_version(value.version, version)?;
            if value.cluster.state == NodeState::Removed {
                return Err(ErrorCode::NodeNotActive.into());
            }
            value.name.clone_from(new_name);
            value.cluster.updated_at = at;
            Ok(Plan::returning(
                Subject::Object(object),
                bumped(Resource::Node(value))?,
            ))
        }
        Mutation::RefreshOperatorSetup { .. }
        | Mutation::IssueSetup { .. }
        | Mutation::IssueFirstOwnerSetup { .. }
        | Mutation::RedeemSetup { .. }
        | Mutation::AcceptSetup { .. } => identity::setup::prepare(reader, identity, command),
        Mutation::SignIn { .. } | Mutation::SignOut | Mutation::EditMe { .. } => {
            identity::session::prepare(reader, identity, command)
        }
        Mutation::CreateOrganisation { .. }
        | Mutation::EditOrganisation { .. }
        | Mutation::CreateOrganisationMember { .. }
        | Mutation::EditOrganisationMember { .. }
        | Mutation::CreateProject { .. }
        | Mutation::EditProject { .. }
        | Mutation::CreateProjectMember { .. }
        | Mutation::EditProjectMember { .. }
        | Mutation::CreateProjectKey { .. }
        | Mutation::Delete { .. }
        | Mutation::IssueLeaseKey { .. } => tenant(reader, identity, command),
        mutation
            if environment::internal_command(mutation)
                || matches!(
                    mutation,
                    Mutation::SetEphemeralCeiling { .. }
                        | Mutation::SetEphemeralPolicy { .. }
                        | Mutation::SubmitEphemeral { .. }
                        | Mutation::CancelEphemeral { .. }
                        | Mutation::RenewEphemeral { .. }
                        | Mutation::ReleaseEphemeral { .. }
                ) =>
        {
            environment::prepare(reader, identity, command)
        }
        mutation => super::compose::cluster::prepare(
            reader,
            &environment::Holds,
            identity,
            command,
            mutation,
        ),
    }
}

pub(super) fn name(name: &str) -> Decision<()> {
    if name.trim().is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(())
}

pub(super) fn expiry(at: Timestamp, expires_at: Timestamp, max_lifetime: u64) -> Decision<()> {
    if expires_at <= at || issuer_deadline(at, max_lifetime).is_some_and(|upper| expires_at > upper)
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(())
}

pub(super) fn free(reader: &impl Reader, object: Object) -> Decision<()> {
    if reader
        .get(&RecordKey::Subject(Subject::Object(object)))?
        .is_some()
    {
        return Err(ErrorCode::AlreadyExists.into());
    }
    Ok(())
}

pub(super) fn expect_version(actual: Version, given: Option<Version>) -> Decision<()> {
    match given {
        None => Err(ErrorCode::PreconditionRequired.into()),
        Some(expected) if expected != actual => Err(ErrorCode::VersionConflict.into()),
        Some(_) => Ok(()),
    }
}

pub(super) fn bumped(mut value: Resource) -> Decision<Resource> {
    let version = value.version().checked_add(1).ok_or(StoreError::Corrupt)?;
    value.set_version(version);
    Ok(value)
}

/// Composition for Identity's tenant commands: other owners' facts go in,
/// and their records about a removed project or member are forgotten in the
/// same plan, after Identity's own writes.
fn tenant(reader: &impl Reader, identity: Identity, command: &CommandV2) -> Decision<Plan> {
    use identity::tenant::{ProjectEmpty, TenantEffects};
    let emptiness = match command.mutation {
        Mutation::Delete {
            object:
                Object {
                    collection: Collection::Projects { organisation_id },
                    id,
                },
        } => {
            let project = ProjectScope {
                organisation_id,
                project_id: id,
            };
            let scope = EphemeralScope::Project { project };
            let usage = environment::usage(reader, scope)?;
            if usage.waiting.count != 0
                || usage.held.count != 0
                || storage::project_volume_usage(&super::scope::OwnerView::reader(reader), scope)?
                    != 0
                || permanent::usage(reader, scope)?.count != 0
                || database::project_has_databases(reader, project)?
            {
                ProjectEmpty::InUse
            } else {
                ProjectEmpty::Empty
            }
        }
        _ => ProjectEmpty::NotAsked,
    };
    let (mut plan, effects) = identity::tenant::prepare(reader, identity, command, emptiness)?;
    let TenantEffects {
        removed_project,
        removed_members,
        no_longer_publisher,
    } = effects;
    if let Some(member) = no_longer_publisher {
        network::forget_member_permission(&mut plan, member);
    }
    match removed_project {
        Some(project) => {
            network::forget_project(&mut plan, project, &removed_members);
            environment::drop_project(&mut plan, reader, project)?;
        }
        None => {
            for member in removed_members {
                network::forget_member_permission(&mut plan, member);
            }
        }
    }
    Ok(plan)
}

/// Receipts recorded before the domain read its routes from the contract
/// still replay: the frozen first-release records hold their keys, today's
/// routes give the same method and path for each, and proposing the
/// command again against those records returns what the frozen transcript
/// pins, without changing a row.
#[cfg(test)]
mod receipt_golden_tests {
    use super::*;
    use crate::store::MemoryTransaction;
    use crate::testing::journal::{first_release_journal, load_transcript};
    use serde_json::Value;

    /// The `records` table of the frozen first-release store golden.
    const RECORDS: &str =
        include_str!("../../../cluster/store/src/tests/first-release-records.jsonl");

    #[test]
    fn first_release_receipts_replay_under_contract_routes() {
        let rows: Vec<(RecordKey, Record)> = RECORDS
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["table"] == "records")
            .map(|line| {
                (
                    serde_json::from_value(line["key"].clone()).unwrap(),
                    serde_json::from_value(line["value"].clone()).unwrap(),
                )
            })
            .collect();
        let receipts: Vec<(ReceiptKey, Outcome)> = rows
            .iter()
            .filter_map(|(key, record)| match (key, record) {
                (RecordKey::Receipt(key), Record::Receipt { outcome, .. }) => {
                    Some((key.clone(), outcome.clone()))
                }
                _ => None,
            })
            .collect();
        assert!(!receipts.is_empty(), "the golden holds no receipt");
        let journal = first_release_journal();
        let golden = MemoryTransaction::from_rows(rows);
        let transcript = load_transcript();
        let mut replayed = 0;
        for (key, recorded) in receipts {
            let index = journal
                .iter()
                .position(|step| {
                    let Command::V2(command) = &step.command;
                    command.operation.as_ref().map(|operation| operation.id)
                        == Some(key.operation_id)
                })
                .unwrap_or_else(|| panic!("no journal step for {key:?}"));
            let step = &journal[index];
            let Command::V2(command) = &step.command;
            let Ok(access) = mutation_access(&command.mutation) else {
                panic!("{key:?} has no route");
            };
            assert_eq!(access.method, Some(key.method.as_str()), "{key:?}");
            assert_eq!(access.path, key.path, "{key:?}");

            let mut tx = golden.clone();
            let outcome = apply(&mut tx, step.command.clone()).unwrap();
            // The frozen transcript pins what proposing the command again
            // returns. Setup redemption keeps its first-release answer
            // (invalid_credentials once redeemed); every other receipt
            // answers with its recorded outcome.
            assert_eq!(outcome, transcript.replays[index], "{key:?}");
            if outcome == recorded {
                replayed += 1;
            } else {
                assert!(
                    matches!(command.mutation, Mutation::RedeemSetup { .. }),
                    "{key:?} did not replay its receipt"
                );
            }
            assert_eq!(tx.rows(), golden.rows(), "{key:?} changed the store");
        }
        assert!(replayed > 0);
    }
}
