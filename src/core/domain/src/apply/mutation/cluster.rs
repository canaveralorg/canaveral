use super::*;

pub(in crate::apply) mod rejoin;
pub(in crate::apply) mod view;

// Ports Cluster consumes.

/// Environment's preemption holds, as Cluster sees them. Cluster defines the
/// port and Environment implements it (Environment's `Holds`); composition
/// passes the implementation in. Calls stay generic so placement and
/// admission remain monomorphic.
pub(in crate::apply) trait PlacementHolds {
    /// A hold Cluster consumes together with the assignment it was taken for.
    type Hold;
    /// Leases fenced so far in one command, written once at the end.
    type Fenced: Default;

    /// Whether `workload` may be placed on `node` at `at` despite any hold.
    fn allows(
        &self,
        reader: &impl Reader,
        node: Uuid,
        at: Timestamp,
        workload: Uuid,
        request: &PlacementRequest,
    ) -> StorageResult<bool>;

    /// The hold an assignment consumes, `Unavailable` when a hold forbids it.
    fn for_assignment(
        &self,
        reader: &impl Reader,
        node: Uuid,
        at: Timestamp,
        command: &Mutation,
    ) -> Decision<Option<Self::Hold>>;

    /// Withdraws the hold the assignment consumed.
    fn consume(
        &self,
        plan: &mut Plan,
        reader: &impl Reader,
        node: Uuid,
        hold: Self::Hold,
    ) -> Decision<()>;

    /// Fences the lease of `workload` held on `node`, if it is a lease.
    fn fence(
        &self,
        plan: &mut Plan,
        fenced: &mut Self::Fenced,
        reader: &impl Reader,
        workload: Uuid,
        node: NodeActor,
    ) -> Decision<()>;

    /// Writes what the fences returned, once per command.
    fn finish_fence(&self, plan: &mut Plan, fenced: Self::Fenced);

    /// Whether `workload` is an ephemeral lease.
    fn is_lease(&self, reader: &impl Reader, workload: Uuid) -> StorageResult<bool>;
}

pub(super) fn internal_access(action: &str, id: Uuid) -> Access {
    Access {
        action: Action::Internal,
        target: Target::Public,
        method: Some("INTERNAL"),
        path: format!("/{action}/{id}"),
    }
}

fn node_object(id: Uuid) -> Object {
    obj(Collection::Nodes, id)
}
fn token_object(id: Uuid) -> Object {
    obj(Collection::JoinTokens, id)
}

fn read_node(reader: &impl Reader, id: Uuid) -> Decision<Node> {
    match required(reader, node_object(id))? {
        Resource::Node(value) => Ok(value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// Cluster's handlers read nodes here; peers read [`view::node_at`].
fn current_node(reader: &impl Reader, node: NodeActor) -> Decision<Node> {
    view::node_at(reader, node)
}

pub(in crate::apply) fn node_defaults(reader: &impl Reader) -> StorageResult<NodeDefaults> {
    match reader.get(&RecordKey::NodeDefaults)? {
        None => Ok(NodeDefaults::default()),
        Some(Record::Resource(Resource::NodeDefaults(value))) => Ok(value),
        _ => Err(StoreError::Corrupt),
    }
}

/// Cluster's handlers read ledgers here; peers read [`view::ledger`].
fn node_ledger(reader: &impl Reader, id: Uuid) -> StorageResult<CapacityLedger> {
    view::ledger(&crate::apply::scope::OwnerView::reader(reader), id)
}

fn read_token(reader: &impl Reader, id: Uuid) -> Decision<JoinToken> {
    match required(reader, token_object(id))? {
        Resource::JoinToken(value) => Ok(value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn authenticate_join(
    reader: &impl Reader,
    identity: Identity,
    at: Timestamp,
    node_id: Uuid,
    mesh_public_key: &str,
    enrolment_public_key: Option<&str>,
) -> Decision<(JoinToken, Option<Node>)> {
    let Identity::Join(verifier) = identity else {
        return Err(ErrorCode::InvalidCredentials.into());
    };
    let grant = reader.get(&RecordKey::JoinVerifier(verifier))?;
    let token_id = match grant {
        Some(Record::Grant(object)) => Some(object.id),
        _ => None,
    };
    // These are exact-key lookups, including when the verifier has no index row.
    // A real nil-ID token still requires its own authenticated verifier.
    let lookup_id = token_id.unwrap_or(Uuid::nil());
    let token = reader.get(&RecordKey::Subject(Subject::Object(token_object(
        lookup_id,
    ))))?;

    let bound = reader.get(&RecordKey::JoinBinding(lookup_id))?;
    let target = object_resource(reader, node_object(node_id))?;

    let decision = match (token_id, token, bound) {
        (Some(_), Some(Record::Resource(Resource::JoinToken(token))), bound) => {
            let unexpired = at < token.expires_at;
            match (token.state, bound) {
                (JoinTokenState::Available, None)
                    if unexpired
                        && (target.is_none()
                            || matches!(&target, Some(Resource::Node(value)) if value.cluster.state == NodeState::Removed)) =>
                {
                    Some((token, None))
                }
                // Expiry limits new claims only. A replay of a claim that was
                // bound before expiry must recover a lost reply, so after
                // expiry it needs the bound enrolment key, whose possession
                // the transport proves over the TLS session.
                (JoinTokenState::Used, Some(Record::JoinBinding(node)))
                    if node.id == node_id
                        && (unexpired || enrolment_public_key.is_some())
                        && node.cluster.identity.mesh_public_key == mesh_public_key
                        && node.cluster.identity.enrolment_public_key.as_deref()
                            == enrolment_public_key =>
                {
                    match target {
                        Some(Resource::Node(current))
                            if current.cluster.incarnation == node.cluster.incarnation
                                && current.cluster.state == NodeState::Joining =>
                        {
                            Some((token, Some(node)))
                        }
                        Some(Resource::Node(current))
                            if current.cluster.incarnation == node.cluster.incarnation
                                && current.cluster.state == NodeState::Active
                                && enrolment_public_key.is_some()
                                && current.cluster.identity.enrolment_public_key.as_deref()
                                    == enrolment_public_key =>
                        {
                            Some((token, Some(current)))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        _ => None,
    };
    decision.ok_or(ErrorCode::InvalidCredentials.into())
}

fn guard_node(
    reader: &impl Reader,
    identity: Identity,
    expected: NodeActor,
    control: bool,
) -> Decision<Node> {
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    if !control && actor.node_id != expected.node_id {
        return Err(ErrorCode::NotFound.into());
    }
    let source = view::node_at(reader, actor)?;
    if source.cluster.state != NodeState::Active || (control && !source.cluster.roles.control) {
        return Err(ErrorCode::Forbidden.into());
    }
    if actor != expected {
        view::node_at(reader, expected)?;
    }
    Ok(source)
}

pub(in crate::apply) fn cluster_guard(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Option<Outcome>> {
    match &command.mutation {
        Mutation::ObserveHost { node, .. } => {
            guard_node(reader, identity, *node, false)?;
        }
        Mutation::ReportInventory {
            node_id,
            incarnation,
            ..
        } => {
            guard_node(
                reader,
                identity,
                NodeActor {
                    node_id: *node_id,
                    incarnation: *incarnation,
                },
                false,
            )?;
        }
        Mutation::ActivateNode {
            node,
            certificate_issuer,
            ..
        } => {
            let source = guard_node(reader, identity, *node, true)?;
            if source.id != certificate_issuer.node_id
                || !source
                    .cluster
                    .control_ca
                    .as_ref()
                    .is_some_and(|ca| ca.fingerprint() == certificate_issuer.ca_fingerprint)
            {
                return Err(ErrorCode::UntrustedCertificateIssuer.into());
            }
        }
        Mutation::PublishControlCa { node, .. } => {
            if !guard_node(reader, identity, *node, false)?
                .cluster
                .roles
                .control
            {
                return Err(ErrorCode::Forbidden.into());
            }
        }
        Mutation::ReplaceNodeEnrolmentKey { node, .. } => {
            guard_node(reader, identity, *node, true)?;
        }
        Mutation::ConfirmControlSet { node, .. } => {
            guard_node(reader, identity, *node, false)?;
        }
        Mutation::RotateNodeIdentity { node, .. } if matches!(identity, Identity::Node(_)) => {
            guard_node(reader, identity, *node, false)?;
        }
        Mutation::WithdrawUnadmittedVm { work } => {
            guard_node(reader, identity, work.node(), true)?;
        }
        Mutation::AssignPermanent { node, .. }
        | Mutation::Assign { node, .. }
        | Mutation::Unassign { node, .. }
        | Mutation::SetPlacementHold { node, .. } => {
            guard_node(reader, identity, *node, true)?;
        }
        Mutation::EditNode {
            node_id,
            incarnation,
            ..
        } => {
            if identity.is_operator() {
                view::node_at(
                    reader,
                    NodeActor {
                        node_id: *node_id,
                        incarnation: *incarnation,
                    },
                )?;
            }
        }
        Mutation::ConfigureNode { node, .. }
        | Mutation::RemoveNode { node, .. }
        | Mutation::RotateNodeIdentity { node, .. }
        | Mutation::SetNodeDraining { node, .. } => {
            if identity.is_operator() {
                view::node_at(reader, *node)?;
            }
        }
        Mutation::EnrolNode {
            node_id,
            mesh_public_key,
            enrolment_public_key,
            ..
        } => {
            let (_, bound) = authenticate_join(
                reader,
                identity,
                command.at,
                *node_id,
                mesh_public_key,
                enrolment_public_key.as_deref(),
            )?;
            return Ok(bound.map(|node| Applied::Resource(Resource::Node(node)).into()));
        }
        _ => {}
    }
    Ok(None)
}

fn unique_identity(
    reader: &impl Reader,
    id: Uuid,
    key: Option<&str>,
    fingerprint: Option<&str>,
) -> Decision<()> {
    if any_object(reader, Collection::Nodes, |object, resource| {
        Ok(object.id != id
            && matches!(resource, Resource::Node(node)
            if node.cluster.state != NodeState::Removed
                && (key == Some(node.cluster.identity.mesh_public_key.as_str())
                    || fingerprint.is_some_and(|candidate|
                        node.cluster.identity.certificate_fingerprint.as_deref() == Some(candidate)))))
    })? {
        return Err(ErrorCode::NodeIdentityInUse.into());
    }
    Ok(())
}

fn unique_ca(reader: &impl Reader, id: Uuid, ca: &PublicControlCa) -> Decision<()> {
    if any_object(reader, Collection::Nodes, |object, resource| {
        Ok(object.id != id
            && matches!(resource, Resource::Node(other)
            if other.cluster.control_ca.as_ref().is_some_and(|other| other.shares_key_with(ca))))
    })? {
        return Err(ErrorCode::NodeIdentityInUse.into());
    }
    Ok(())
}

fn unique_enrolment_key(reader: &impl Reader, id: Uuid, key: &str) -> Decision<()> {
    validate_public(key)?;
    if any_object(reader, Collection::Nodes, |object, resource| {
        Ok(object.id != id
            && matches!(resource, Resource::Node(other)
            if other.cluster.state != NodeState::Removed
                && other.cluster.identity.enrolment_public_key.as_deref() == Some(key)))
    })? {
        return Err(ErrorCode::NodeIdentityInUse.into());
    }
    Ok(())
}

fn validate_public(value: &str) -> Decision<()> {
    if value.is_empty() || value.len() > 2_048 || value.chars().any(char::is_control) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(())
}

fn validate_endpoints(values: &[String]) -> Decision<()> {
    if values.len() > 16 {
        return Err(ErrorCode::InvalidRequest.into());
    }
    for value in values {
        validate_public(value)?;
    }
    Ok(())
}

fn validate_mesh_publication(
    reader: &impl Reader,
    node: Uuid,
    identity: &PublicNodeIdentity,
) -> Decision<()> {
    use std::net::SocketAddr;

    let ordinary = |endpoint: &str| endpoint.parse::<SocketAddr>().ok();
    let addresses: Vec<_> = identity
        .endpoints
        .iter()
        .filter_map(|endpoint| ordinary(endpoint))
        .collect();
    let has_mesh = identity
        .endpoints
        .iter()
        .any(|endpoint| endpoint.starts_with(MESH_ENDPOINT_PREFIX));
    let mesh = identity.mesh_endpoint();
    if has_mesh && mesh.is_none_or(|address| addresses.contains(&address)) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let collision = any_object(reader, Collection::Nodes, |object, resource| {
        let Resource::Node(other) = resource else {
            return Ok(false);
        };
        if object.id == node || other.cluster.state != NodeState::Active {
            return Ok(false);
        }
        let other = &other.cluster.identity;
        Ok(mesh.is_some_and(|address| {
            other.endpoints.iter().any(|endpoint| {
                endpoint
                    .strip_prefix(MESH_ENDPOINT_PREFIX)
                    .unwrap_or(endpoint)
                    .parse::<SocketAddr>()
                    .ok()
                    == Some(address)
            })
        }) || other
            .mesh_endpoint()
            .is_some_and(|address| addresses.contains(&address)))
    })?;
    if collision {
        return Err(ErrorCode::NodeIdentityInUse.into());
    }
    Ok(())
}

fn protect_control(reader: &impl Reader, node: &Node) -> Decision<()> {
    if node.cluster.state != NodeState::Active || !node.cluster.roles.control {
        return Ok(());
    }
    let another = any_object(reader, Collection::Nodes, |object, resource| {
        Ok(object.id != node.id
            && matches!(resource, Resource::Node(other)
            if other.cluster.state == NodeState::Active && other.cluster.roles.control))
    })?;
    if another {
        Ok(())
    } else {
        Err(ErrorCode::LastControlNode.into())
    }
}

fn write_node(mut node: Node, at: Timestamp) -> Decision<Plan> {
    node.cluster.updated_at = at;
    Ok(Plan::returning(
        Subject::Object(node_object(node.id)),
        bumped(Resource::Node(node))?,
    ))
}

fn wire_budget_limit() -> Resources {
    Resources {
        cpu_millicores: MAX_API_INTEGER,
        memory_bytes: MAX_API_INTEGER,
        disk_bytes: MAX_API_INTEGER,
        gpu_memory_bytes: MAX_API_INTEGER,
    }
}

fn report_inventory(
    reader: &impl Reader,
    node_id: Uuid,
    inventory: &NodeInventory,
    at: Timestamp,
) -> Decision<Plan> {
    let mut node = read_node(reader, node_id)?;
    if inventory.reported_at <= node.inventory.reported_at {
        return Ok(Plan::new(Applied::Empty));
    }
    if node.inventory.architecture != inventory.architecture
        || node.inventory.platform != inventory.platform
    {
        return Err(ErrorCode::ArchitectureMismatch.into());
    }
    let capacity_changed = node.inventory.capacity() != inventory.capacity();
    node.inventory = inventory.clone();
    if capacity_changed {
        let mut ledger = node_ledger(reader, node_id)?;
        ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
        write_ledger(node, ledger, at)
    } else {
        write_node(node, at)
    }
}

/// Cluster's own commands. Commands that reach other owners go through
/// `compose::cluster`, which calls Cluster's halves below. `host_networks`
/// is Network's fact that the node still owns committed host networks; only
/// a tenancy change and a re-enrolment read it.
pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    mutation: &Mutation,
    host_networks: bool,
) -> Decision<Plan> {
    let at = command.at;
    let version = command.if_match;
    match mutation {
        Mutation::ObserveHost {
            node,
            received_at,
            previous_revision,
            inventory,
        } => {
            let contact = crate::cluster_records::host_contact::observe(
                &super::super::scope::OwnerView::reader(reader),
                *node,
                Some((*previous_revision, *received_at)),
            )??;
            let mut plan = report_inventory(reader, node.node_id, inventory, at)?;
            plan.stage(crate::cluster_records::protected::stage_host_contact(
                contact,
            ));
            Ok(plan)
        }
        Mutation::ReportInventory {
            node_id, inventory, ..
        } => report_inventory(reader, *node_id, inventory, at),
        Mutation::ConfigureNode {
            node,
            name: new_name,
            roles,
            budgets,
            tenancy,
        } => {
            let mut value = view::node_at(reader, *node)?;
            expect_version(value.version, version)?;
            if value.cluster.state == NodeState::Removed {
                return Err(ErrorCode::NodeNotActive.into());
            }
            if new_name.is_none() && roles.is_none() && budgets.is_none() && tenancy.is_none() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if let Some(new_name) = new_name {
                name(new_name)?;
                value.name.clone_from(new_name);
            }
            let mut ledger = node_ledger(reader, node.node_id)?;
            if let Some(roles) = roles {
                if roles.control && !value.cluster.roles.control {
                    for (&workload, reservation) in &ledger.reservations {
                        if reservation.role != HostRole::Vm {
                            continue;
                        }
                        let Some(slot) = replacement_reservation(reader, workload)? else {
                            continue;
                        };
                        if matches!(
                            slot.object.collection,
                            Collection::Permanent {
                                resource_kind: PermanentKind::Vm,
                                ..
                            }
                        ) && permanent::protection(reader, slot.object)?
                            == PermanentProtection::FailoverProtected
                        {
                            return Err(ErrorCode::RoleHasReservations.into());
                        }
                    }
                }
                if !roles.control {
                    protect_control(reader, &value)?;
                    value.cluster.control_ca = None;
                }
                if (ledger.has_volume_copies() && !roles.host.contains(&HostRole::Volume))
                    || ledger
                        .reservations
                        .values()
                        .any(|request| !roles.host.contains(&request.role))
                {
                    return Err(ErrorCode::RoleHasReservations.into());
                }
                value.cluster.roles = roles.clone();
            }
            if let Some(tenancy) = tenancy {
                if let NodeTenancy::Dedicated { organisation_id } = *tenancy {
                    organisation(reader, organisation_id)?.ok_or(ErrorCode::NotFound)?;
                }
                if (*tenancy != value.cluster.tenancy
                    && (ledger.has_volume_copies() || host_networks))
                    || ledger.reservations.values().any(|request| {
                        !tenancy.permits(request.organisation_id, request.workload_kind)
                    })
                {
                    return Err(ErrorCode::NodeHasReservations.into());
                }
                // A4: containers run directly only on a node dedicated to
                // their organisation. Sharing the node would let another
                // organisation land beside them, so the operator drains first.
                if *tenancy == NodeTenancy::Shared
                    && ledger.reservations.values().any(|request| {
                        crate::cluster::runs_direct(request.role, request.workload_kind)
                    })
                {
                    return Err(ErrorCode::NodeHasDirectReservations.into());
                }
                value.cluster.tenancy = *tenancy;
            }
            if let Some(budgets) = budgets {
                budgets.validate(value.inventory.capacity())?;
                ledger.check_reserve_cap(*budgets)?;
                value.cluster.budgets = *budgets;
            }
            ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
            value.cluster.ledger_revision = ledger.revision;
            value.cluster.over_committed =
                ledger.over_committed(value.cluster.budgets, value.inventory.capacity());
            let mut plan = write_node(value, at)?;
            plan.put(
                RecordKey::CapacityLedger(node.node_id),
                Record::CapacityLedger(ledger),
            );
            Ok(plan)
        }
        Mutation::SetNodeDefaults { roles, budgets } => {
            let previous = node_defaults(reader)?;
            expect_version(previous.version, version)?;
            budgets.validate(wire_budget_limit())?;
            let resource = bumped(Resource::NodeDefaults(NodeDefaults {
                roles: roles.clone(),
                budgets: *budgets,
                version: previous.version,
            }))?;
            let mut plan = Plan::new(Applied::Resource(resource.clone()));
            plan.put(RecordKey::NodeDefaults, Record::Resource(resource));
            Ok(plan)
        }
        Mutation::CreateJoinToken {
            id,
            verifier,
            ttl_seconds,
            name: token_name,
            roles,
        } => {
            if let Some(token_name) = token_name {
                name(token_name)?;
            }
            let ttl = ttl_seconds.unwrap_or(DEFAULT_JOIN_TTL_SECONDS);
            if !(MIN_JOIN_TTL_SECONDS..=MAX_JOIN_TTL_SECONDS).contains(&ttl) {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let object = token_object(*id);
            free(reader, object)?;
            let index = RecordKey::JoinVerifier(*verifier);
            if reader.get(&index)?.is_some() {
                return Err(ErrorCode::AlreadyExists.into());
            }
            let value = Resource::JoinToken(JoinToken {
                id: *id,
                name: token_name.clone(),
                roles: roles.clone(),
                state: JoinTokenState::Available,
                used_by: None,
                created_at: at,
                expires_at: issuer_deadline(at, u64::from(ttl)).ok_or(ErrorCode::InvalidRequest)?,
                version: 1,
            });
            let mut plan = Plan::new(Applied::Resource(value.clone()));
            plan.put(
                RecordKey::Subject(Subject::Object(object)),
                Record::Resource(value),
            );
            plan.put(index, Record::Grant(object));
            Ok(plan)
        }
        Mutation::RevokeJoinToken { id } => {
            let mut token = read_token(reader, *id)?;
            expect_version(token.version, version)?;
            let mut plan = Plan::new(Applied::Empty);
            if token.state != JoinTokenState::Revoked {
                token.state = JoinTokenState::Revoked;
                plan.put(
                    RecordKey::Subject(Subject::Object(token_object(*id))),
                    Record::Resource(bumped(Resource::JoinToken(token))?),
                );
            }
            Ok(plan)
        }
        Mutation::EnrolNode {
            node_id,
            previous_incarnation,
            name: node_name,
            inventory,
            mesh_public_key,
            enrolment_public_key,
            endpoints,
        } => {
            let (mut token, _) = authenticate_join(
                reader,
                identity,
                at,
                *node_id,
                mesh_public_key,
                enrolment_public_key.as_deref(),
            )?;
            name(node_name)?;
            validate_public(mesh_public_key)?;
            validate_endpoints(endpoints)?;
            unique_identity(reader, *node_id, Some(mesh_public_key), None)?;
            if let Some(key) = enrolment_public_key {
                unique_enrolment_key(reader, *node_id, key)?;
            }
            let prior = match object_resource(reader, node_object(*node_id))? {
                Some(Resource::Node(node)) => Some(node),
                None => None,
                _ => return Err(StoreError::Corrupt.into()),
            };
            let defaults = node_defaults(reader)?;
            let roles = token.roles.clone().unwrap_or(defaults.roles);
            if enrolment_public_key.is_some() && roles.control {
                // This transport enrols inventory-only members. Control
                // membership needs a separate provisioned store and CA.
                return Err(ErrorCode::Forbidden.into());
            }
            defaults.budgets.validate(inventory.capacity())?;
            let mut ledger = node_ledger(reader, *node_id)?;
            let (incarnation, revision, created_at, version) = if let Some(old) = &prior {
                if previous_incarnation
                    .is_some_and(|incarnation| incarnation != old.cluster.incarnation)
                {
                    return Err(ErrorCode::StaleIncarnation.into());
                }
                if old.cluster.state != NodeState::Removed
                    || old.cluster.identity.mesh_public_key == *mesh_public_key
                {
                    return Err(ErrorCode::InvalidCredentials.into());
                }
                if !ledger.reservations.is_empty() || ledger.has_volume_copies() || host_networks {
                    return Err(ErrorCode::NodeHasReservations.into());
                }
                ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
                (
                    old.cluster
                        .incarnation
                        .checked_add(1)
                        .ok_or(StoreError::Corrupt)?,
                    old.cluster
                        .identity
                        .revision
                        .checked_add(1)
                        .ok_or(StoreError::Corrupt)?,
                    old.created_at,
                    old.version.checked_add(1).ok_or(StoreError::Corrupt)?,
                )
            } else {
                if previous_incarnation.is_some() {
                    return Err(ErrorCode::InvalidCredentials.into());
                }
                (1, 1, at, 1)
            };
            let value = Node {
                id: *node_id,
                name: node_name.clone(),
                created_at,
                version,
                inventory: inventory.clone(),
                cluster: Box::new(NodeCluster {
                    state: NodeState::Joining,
                    incarnation,
                    roles,
                    budgets: defaults.budgets,
                    identity: PublicNodeIdentity {
                        certificate_fingerprint: None,
                        certificate_issuer: None,
                        mesh_public_key: mesh_public_key.clone(),
                        enrolment_public_key: enrolment_public_key.clone(),
                        endpoints: endpoints.clone(),
                        revision,
                    },
                    control_ca: None,
                    control_set_confirmation: None,
                    joined_at: at,
                    updated_at: at,
                    ledger_revision: ledger.revision,
                    over_committed: false,
                    placement: PlacementHold::default(),
                    tenancy: NodeTenancy::default(),
                }),
            };
            let mut plan = Plan::returning(
                Subject::Object(node_object(*node_id)),
                Resource::Node(value.clone()),
            );
            if let Some(old) = prior {
                permanent::prune_node_cleanup(
                    &mut plan,
                    reader,
                    NodeActor {
                        node_id: *node_id,
                        incarnation: old.cluster.incarnation,
                    },
                )?;
            }
            token.state = JoinTokenState::Used;
            token.used_by = Some(*node_id);
            plan.put(RecordKey::JoinBinding(token.id), Record::JoinBinding(value));
            plan.put(
                RecordKey::Subject(Subject::Object(token_object(token.id))),
                Record::Resource(bumped(Resource::JoinToken(token))?),
            );
            plan.put(
                RecordKey::CapacityLedger(*node_id),
                Record::CapacityLedger(ledger),
            );
            Ok(plan)
        }
        Mutation::ActivateNode {
            node,
            certificate_fingerprint,
            certificate_issuer,
            control_ca,
        } => {
            let mut value = view::node_at(reader, *node)?;
            if value.cluster.state != NodeState::Joining {
                return Err(ErrorCode::NodeNotActive.into());
            }
            // A survivor returning after recovery is promoted only with its
            // confirmed cleanup (D32).
            if rejoin::quarantined(reader, &value)? {
                return Err(ErrorCode::Forbidden.into());
            }
            validate_public(certificate_fingerprint)?;
            if value.cluster.roles.control != control_ca.is_some() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if let Some(ca) = control_ca {
                unique_ca(reader, node.node_id, ca)?;
            }
            unique_identity(reader, node.node_id, None, Some(certificate_fingerprint))?;
            value.cluster.identity.certificate_issuer = Some(certificate_issuer.clone());
            value.cluster.control_ca.clone_from(control_ca);
            value.cluster.state = NodeState::Active;
            value.cluster.identity.certificate_fingerprint = Some(certificate_fingerprint.clone());
            value.cluster.identity.revision = value
                .cluster
                .identity
                .revision
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?;
            write_node(value, at)
        }
        Mutation::PublishControlCa {
            node,
            ca,
            enrolment_public_key,
        } => {
            let mut value = view::node_at(reader, *node)?;
            let mut changed = match &value.cluster.control_ca {
                Some(current) if current == ca => false,
                Some(_) => return Err(ErrorCode::CertificateChangeForbidden.into()),
                None => {
                    unique_ca(reader, node.node_id, ca)?;
                    value.cluster.control_ca = Some(ca.clone());
                    true
                }
            };
            if let Some(key) = enrolment_public_key {
                match &value.cluster.identity.enrolment_public_key {
                    Some(current) if current == key => {}
                    Some(_) => return Err(ErrorCode::CertificateChangeForbidden.into()),
                    None => {
                        unique_enrolment_key(reader, node.node_id, key)?;
                        value.cluster.identity.enrolment_public_key = Some(key.clone());
                        value.cluster.identity.revision = value
                            .cluster
                            .identity
                            .revision
                            .checked_add(1)
                            .ok_or(StoreError::Corrupt)?;
                        changed = true;
                    }
                }
            }
            if changed {
                write_node(value, at)
            } else {
                Ok(Plan::new(Applied::Resource(Resource::Node(value))))
            }
        }
        Mutation::RotateNodeIdentity {
            node,
            identity: replacement,
        } => {
            let mut value = view::node_at(reader, *node)?;
            expect_version(value.version, version)?;
            if value.cluster.state != NodeState::Active {
                return Err(ErrorCode::NodeNotActive.into());
            }
            if replacement.certificate_fingerprint != value.cluster.identity.certificate_fingerprint
                || replacement.certificate_issuer != value.cluster.identity.certificate_issuer
                || replacement.enrolment_public_key != value.cluster.identity.enrolment_public_key
            {
                return Err(ErrorCode::CertificateChangeForbidden.into());
            }
            if matches!(identity, Identity::Node(_))
                && !replacement.unchanged_non_mesh_endpoints(&value.cluster.identity)
            {
                return Err(ErrorCode::Forbidden.into());
            }
            unique_identity(
                reader,
                node.node_id,
                Some(&replacement.mesh_public_key),
                None,
            )?;
            validate_public(&replacement.mesh_public_key)?;
            validate_endpoints(&replacement.endpoints)?;
            validate_mesh_publication(reader, node.node_id, replacement)?;
            let revision = value
                .cluster
                .identity
                .revision
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?;
            value.cluster.identity = PublicNodeIdentity {
                revision,
                ..replacement.clone()
            };
            write_node(value, at)
        }
        Mutation::ReplaceNodeEnrolmentKey {
            node,
            previous_key,
            replacement_key,
        } => {
            let mut value = view::node_at(reader, *node)?;
            if value.cluster.state != NodeState::Active {
                return Err(ErrorCode::NodeNotActive.into());
            }
            if value.cluster.identity.enrolment_public_key.as_deref() != Some(previous_key)
                || previous_key == replacement_key
            {
                return Err(ErrorCode::InvalidCredentials.into());
            }
            unique_enrolment_key(reader, node.node_id, replacement_key)?;
            value.cluster.identity.enrolment_public_key = Some(replacement_key.clone());
            value.cluster.identity.revision = value
                .cluster
                .identity
                .revision
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?;
            write_node(value, at)
        }
        Mutation::ConfirmControlSet { node, confirmation } => {
            let mut value = view::node_at(reader, *node)?;
            if value.cluster.state != NodeState::Active {
                return Err(ErrorCode::NodeNotActive.into());
            }
            if confirmation.epoch == 0
                || confirmation.leader.is_nil()
                || !matches!(confirmation.voter_sets.as_slice(), [_] | [_, _])
                || confirmation
                    .voter_sets
                    .iter()
                    .any(|set| set.is_empty() || set.len() > 32 || set.iter().any(Uuid::is_nil))
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if let Some(previous) = &value.cluster.control_set_confirmation {
                let old = (previous.epoch, previous.index);
                let new = (confirmation.epoch, confirmation.index);
                if new < old || confirmation == previous {
                    return Ok(Plan::new(Applied::Empty));
                }
                if new == old || (new.0 == old.0 && confirmation.term < previous.term) {
                    return Err(ErrorCode::OperationConflict.into());
                }
            }
            value.cluster.control_set_confirmation = Some(confirmation.clone());
            write_node(value, at)
        }
        Mutation::ObserveProtectedHostSilence {
            node,
            execution,
            expected,
        } => {
            current_node(reader, *node)?;
            let admission = crate::lease_admission(reader, *execution)?
                .filter(|admission| admission.execution.node == *node)
                .ok_or(ErrorCode::NotFound)?;
            let current = crate::protected_host_liveness(reader, *node)?;
            if admission.execution.epoch != crate::persistence::installation_epoch(reader)?
                || current != *expected
                || current.suspect()
            {
                return Err(ErrorCode::OperationConflict.into());
            }
            let mut plan = Plan::new(Applied::Empty);
            plan.put(
                RecordKey::ProtectedHostLiveness(*node),
                Record::ProtectedHostLiveness(ProtectedHostLiveness {
                    silent_intervals: current.silent_intervals + 1,
                    ..current
                }),
            );
            Ok(plan)
        }
        Mutation::DeclareProtectedHostLost { .. } => Err(ErrorCode::InvalidRequest.into()),
        Mutation::SetLossTimingProfile { profile } => {
            if !profile.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let mut plan = Plan::new(Applied::Empty);
            if let Some(current) = crate::loss_timing_profile(reader)? {
                if current == **profile {
                    return Ok(plan);
                }
                if current.version >= profile.version {
                    return Err(ErrorCode::OperationConflict.into());
                }
            }
            plan.put(
                RecordKey::LossTimingProfile,
                Record::LossTimingProfile(profile.clone()),
            );
            Ok(plan)
        }
        Mutation::AdmitProtectedExecution { .. }
        | Mutation::RenewProtectedExecution { .. }
        | Mutation::RetireProtectedExecution { .. } => protected_execution(reader, command),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// Admits, renews and retires a protected execution's lease ledger, through
/// Cluster's permit port.
fn protected_execution(reader: &impl Reader, command: &CommandV2) -> Decision<Plan> {
    use crate::apply::ports::{ClusterPermits, ExecutionPermits};
    let mut plan = Plan::new(Applied::Empty);
    match &command.mutation {
        Mutation::AdmitProtectedExecution { admission } => {
            ClusterPermits.admit(&mut plan, reader, admission)?;
            let node = admission.execution.node;
            if !plan.writes.is_empty() {
                let current = crate::protected_host_liveness(reader, node)?;
                if current != ProtectedHostLiveness::default()
                    && !reader.has_active_protected_execution(node)?
                {
                    reset_protected_host_liveness(&mut plan, node, current)?;
                }
            }
        }
        Mutation::RenewProtectedExecution {
            renewal,
            committing_term,
        } => {
            ClusterPermits.renew(&mut plan, reader, renewal, *committing_term)?;
            let node = renewal.execution.node;
            let current = crate::protected_host_liveness(reader, node)?;
            reset_protected_host_liveness(&mut plan, node, current)?;
        }
        Mutation::RetireProtectedExecution {
            execution_generation,
        } => ClusterPermits.retire(&mut plan, reader, *execution_generation)?,
        _ => return Err(StoreError::Corrupt.into()),
    }
    // A test's armed fault turns a later staged write into a rejection.
    #[cfg(any(test, feature = "testing"))]
    if crate::apply::scope::stage_fault_tripped(
        command.operation.as_ref().map(|operation| operation.id),
        plan.ported.len(),
    ) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(plan)
}

fn reset_protected_host_liveness(
    plan: &mut Plan,
    node: NodeActor,
    current: ProtectedHostLiveness,
) -> Decision<()> {
    let renewal_revision = current
        .renewal_revision
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    plan.put(
        RecordKey::ProtectedHostLiveness(node),
        Record::ProtectedHostLiveness(ProtectedHostLiveness {
            renewal_revision,
            silent_intervals: 0,
        }),
    );
    Ok(())
}

fn write_ledger(mut value: Node, ledger: CapacityLedger, at: Timestamp) -> Decision<Plan> {
    let id = value.id;
    value.cluster.ledger_revision = ledger.revision;
    value.cluster.over_committed =
        ledger.over_committed(value.cluster.budgets, value.inventory.capacity());
    let mut plan = write_node(value, at)?;
    plan.put(
        RecordKey::CapacityLedger(id),
        Record::CapacityLedger(ledger),
    );
    Ok(plan)
}

/// Bumps the capacity ledger revision of `node` and rewrites its record, in
/// that order. Returns the plan and the new revision.
pub(in crate::apply) fn bump_ledger(
    reader: &impl Reader,
    node: NodeActor,
    at: Timestamp,
) -> Decision<(Plan, Version)> {
    let host = current_node(reader, node)?;
    let mut ledger = node_ledger(reader, node.node_id)?;
    ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    let revision = ledger.revision;
    let plan = write_ledger(host, ledger, at)?;
    Ok((plan, revision))
}

// Reservation port for Environment.
//
// Environment reads placement capacity and binds its admission to a ledger
// revision only through the functions below, `current_node` and
// `assignment_reserved`, and takes and releases its reservations through
// `compose::cluster`'s `ephemeral_assign` and `ephemeral_unassign`, so it
// never names a Cluster record itself. The plan an assignment or release
// returns is written in the same transaction as Environment's own writes.

/// Nodes read per page while scanning for placement.
const NODE_PAGE: usize = 512;

/// Visits every node in ID order, a page at a time, until `visit` returns
/// true; returns whether it did.
fn scan_nodes(
    reader: &impl Reader,
    mut visit: impl FnMut(Object, Record) -> Decision<bool>,
) -> Decision<bool> {
    let mut after = None;
    loop {
        let rows = reader.objects(Collection::Nodes, after, NODE_PAGE)?;
        let done = rows.len() < NODE_PAGE;
        for (object, row) in rows {
            after = Some(object.id);
            if visit(object, row)? {
                return Ok(true);
            }
        }
        if done {
            return Ok(false);
        }
    }
}

/// Every node with its capacity ledger, in node ID order.
pub(in crate::apply) fn placement_nodes(
    reader: &impl Reader,
) -> Decision<Vec<(Node, CapacityLedger)>> {
    let mut result = Vec::new();
    scan_nodes(reader, |object, row| {
        if let Record::Resource(Resource::Node(node)) = row {
            let actor = NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            };
            if !crate::protected_host_suspect(reader, actor)? {
                result.push((node, node_ledger(reader, object.id)?));
            }
        }
        Ok(false)
    })?;
    Ok(result)
}

/// Whether `request` could be placed on some node that is not removed, were
/// that node active, unheld and empty.
pub(in crate::apply) fn could_ever_place(
    reader: &impl Reader,
    request: &PlacementRequest,
) -> Decision<bool> {
    scan_nodes(reader, |_, row| {
        let Record::Resource(Resource::Node(mut node)) = row else {
            return Ok(false);
        };
        if node.cluster.state == NodeState::Removed {
            return Ok(false);
        }
        node.cluster.state = NodeState::Active;
        node.cluster.placement = PlacementHold::default();
        Ok(matches!(
            place(PlacementSnapshot {
                request,
                assignment_reserved: false,
                nodes: &[PlacementNode {
                    node: &node,
                    ledger: &CapacityLedger::default()
                }]
            }),
            PlacementDecision::Place { .. }
        ))
    })
}

/// Refuses unless `node_id`'s ledger is at `expected`: `VersionConflict`
/// when it has moved on.
pub(in crate::apply) fn expect_ledger_revision(
    reader: &impl Reader,
    node_id: Uuid,
    expected: Version,
) -> Decision<()> {
    super::expect_version(node_ledger(reader, node_id)?.revision, Some(expected))
}

/// The node an operator drains or undrains, with its current ledger
/// revision. `version` must be the node's version. Phase 1 accepts only an
/// active, unfenced node whose only role is the VM host role: an operator
/// command never acts on a removed or fenced node and never clears a fence.
pub(in crate::apply) fn drain_target(
    reader: &impl Reader,
    node: NodeActor,
    version: Option<Version>,
) -> Decision<(Node, Version)> {
    let value = view::node_at(reader, node)?;
    expect_version(value.version, version)?;
    if value.cluster.state != NodeState::Active {
        return Err(ErrorCode::NodeNotActive.into());
    }
    if value.cluster.placement.fenced {
        return Err(ErrorCode::NodeFenced.into());
    }
    let roles = &value.cluster.roles;
    if roles.control || roles.host.len() != 1 || !roles.host.contains(&HostRole::Vm) {
        return Err(ErrorCode::NoRole.into());
    }
    let revision = node_ledger(reader, node.node_id)?.revision;
    if revision != value.cluster.ledger_revision {
        return Err(StoreError::Corrupt.into());
    }
    Ok((value, revision))
}

/// Whether `hold` newly fences `node`: a terminal fact, admitted whatever
/// any receipt budget holds. A refused or unknown node does not.
pub(in crate::apply) fn newly_fences(
    reader: &impl Reader,
    node: NodeActor,
    hold: &PlacementHold,
) -> StorageResult<bool> {
    use crate::apply::ports::NodeFacts as _;
    if !hold.fenced {
        return Ok(false);
    }
    match crate::apply::ports::ClusterFacts::new(reader).current(node) {
        Ok(current) => Ok(!current.fenced),
        Err(Failure::Rejected(_)) => Ok(false),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// Commits placement exclusion and releases the reservations for which an
/// administrative fence is sufficient proof. Protected permits stay charged
/// until exact withdrawal, stop, abandonment or qualified loss.
pub(in crate::apply) fn set_placement_hold(
    reader: &impl Reader,
    node: NodeActor,
    expected_revision: Version,
    hold: PlacementHold,
    ingress_claims: impl FnOnce() -> StorageResult<bool>,
    at: Timestamp,
) -> Decision<Option<(Plan, Option<NodeExclusion>)>> {
    let mut value = view::node_at(reader, node)?;
    let mut ledger = node_ledger(reader, node.node_id)?;
    expect_version(ledger.revision, Some(expected_revision))?;
    if value.cluster.state != NodeState::Active
        && !(value.cluster.state == NodeState::Removed && hold.fenced)
    {
        return Err(ErrorCode::NodeNotActive.into());
    }
    if value.cluster.placement.fenced && !hold.fenced && ingress_claims()? {
        return Err(ErrorCode::IngressWithdrawalPending.into());
    }
    let mut released = Vec::new();
    let mut held = 0u32;
    if hold.fenced {
        // Failover claims are exempt from the ordinary reservation limit.
        // Check the whole ledger, including reservations that stay charged.
        for &workload in ledger.reservations.keys() {
            let key = RecordKey::AssignmentNode(workload);
            if reader.get(&key)? != Some(Record::AssignmentNode(node.node_id)) {
                return Err(StoreError::Corrupt.into());
            }
            if reservation_needs_exact_release(reader, node, workload)? {
                held = held.checked_add(1).ok_or(StoreError::Corrupt)?;
            } else {
                released.push(workload);
            }
        }
    }
    let protected_outcome = (held != 0).then_some(Applied::ProtectedReservationsHeld { held });
    if value.cluster.placement == hold {
        return Ok(protected_outcome.map(|outcome| (Plan::new(outcome), None)));
    }
    value.cluster.placement = hold;
    ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    for workload in &released {
        ledger.reservations.remove(workload);
    }
    let exclusion = hold.fenced.then_some(NodeExclusion {
        node,
        ledger_revision: ledger.revision,
        released,
    });
    let mut plan = write_ledger(value, ledger, at)?;
    if let Some(outcome) = protected_outcome {
        plan.outcome = outcome;
    }
    Ok(Some((plan, exclusion)))
}

fn reservation_needs_exact_release(
    reader: &impl Reader,
    node: NodeActor,
    workload: Uuid,
) -> StorageResult<bool> {
    let Some(slot) = replacement_reservation(reader, workload)? else {
        return Ok(false);
    };
    let Some(permit) = permanent::report_permit(reader, slot.object, slot.replica)? else {
        return Ok(false);
    };
    Ok(permit.node == node && permanent::permit_needs_exact_release(reader, slot.object, permit)?)
}

/// The node and ledger an assignment targets, at the revision the
/// scheduler read.
pub(in crate::apply) fn assignment_target(
    reader: &impl Reader,
    node: NodeActor,
    expected_revision: Version,
) -> Decision<(Node, CapacityLedger)> {
    let value = view::node_at(reader, node)?;
    let ledger = node_ledger(reader, node.node_id)?;
    expect_version(ledger.revision, Some(expected_revision))?;
    if crate::protected_host_suspect(reader, node)? {
        return Err(ErrorCode::NodeNotActive.into());
    }
    Ok((value, ledger))
}

/// Whether `workload` already has a committed assignment.
pub(in crate::apply) fn assignment_reserved(
    reader: &impl Reader,
    workload: Uuid,
) -> Decision<bool> {
    match reader.get(&RecordKey::AssignmentNode(workload))? {
        Some(Record::AssignmentNode(_)) => Ok(true),
        None => Ok(false),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// Cluster's half of an assignment: admits it from `facts` and stages the
/// ledger, the node and the assignment index.
pub(in crate::apply) fn reserve(
    value: Node,
    mut ledger: CapacityLedger,
    expected_revision: Version,
    workload_id: Uuid,
    request: &PlacementRequest,
    facts: &AssignmentFacts,
    at: Timestamp,
) -> Decision<Plan> {
    let reservation =
        crate::cluster::admit_assignment(&value, &ledger, workload_id, request, facts)?;
    ledger.reserve(&value, expected_revision, reservation)?;
    let node_id = value.id;
    let revision = ledger.revision;
    let mut plan = write_ledger(value, ledger, at)?;
    plan.put(
        RecordKey::AssignmentRevision(workload_id),
        Record::ExecutionRevision(revision),
    );
    plan.put(
        RecordKey::AssignmentNode(workload_id),
        Record::AssignmentNode(node_id),
    );
    Ok(plan)
}

/// The ledger revision at which `node` holds the lease `workload_id`.
pub(in crate::apply) fn lease_revision(
    reader: &impl Reader,
    node: NodeActor,
    workload_id: Uuid,
) -> Decision<Version> {
    let ledger = node_ledger(reader, node.node_id)?;
    if !ledger.reservations.contains_key(&workload_id) {
        return Err(StoreError::Corrupt.into());
    }
    Ok(ledger.revision)
}

pub(in crate::apply) fn replacement_reservation(
    reader: &impl Reader,
    workload: Uuid,
) -> StorageResult<Option<PermanentReservation>> {
    match reader.get(&RecordKey::PermanentReservation(workload))? {
        Some(Record::PermanentReservation(reservation)) => Ok(Some(reservation)),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

pub(in crate::apply) fn fence_vm_permit(plan: &mut Plan, permit: ReportPermit) {
    plan.put(
        RecordKey::PermanentExecutionFence(permit.id),
        Record::ExecutionRevision(permit.id),
    );
}

/// Cluster's half of an unassignment: releases the reservation and prunes
/// the assignment index. `None` when the ledger already moved past it.
pub(in crate::apply) fn unassign(
    reader: &impl Reader,
    node: NodeActor,
    workload_id: Uuid,
    revision: Version,
    at: Timestamp,
) -> Decision<Option<Plan>> {
    let value = view::node_at(reader, node)?;
    let mut ledger = node_ledger(reader, node.node_id)?;
    ledger.release(workload_id, revision)?;
    if ledger.revision == revision {
        return Ok(None);
    }
    let key = RecordKey::AssignmentNode(workload_id);
    if reader.get(&key)? != Some(Record::AssignmentNode(node.node_id)) {
        return Err(StoreError::Corrupt.into());
    }
    let mut plan = write_ledger(value, ledger, at)?;
    plan.put(key, Record::Pruned);
    plan.put(RecordKey::AssignmentRevision(workload_id), Record::Pruned);
    plan.put(RecordKey::PermanentReservation(workload_id), Record::Pruned);
    Ok(Some(plan))
}

/// Cluster's half of removing a node: marks it removed and bumps the
/// ledger. Returns `None` when it is already removed, and otherwise the plan
/// with the volume copies the node held, for Storage to mark stale.
pub(in crate::apply) fn remove_node(
    reader: &impl Reader,
    node: NodeActor,
    force: bool,
    version: Option<Version>,
    at: Timestamp,
) -> Decision<Option<(Plan, Vec<Uuid>)>> {
    let mut value = view::node_at(reader, node)?;
    expect_version(value.version, version)?;
    if value.cluster.state == NodeState::Removed {
        return Ok(None);
    }
    protect_control(reader, &value)?;
    let mut ledger = node_ledger(reader, node.node_id)?;
    if !force && (!ledger.reservations.is_empty() || ledger.has_volume_copies()) {
        return Err(ErrorCode::NodeHasReservations.into());
    }
    value.cluster.state = NodeState::Removed;
    value.cluster.control_ca = None;
    ledger.revision = ledger.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    let copies: Vec<_> = ledger.volume_copies.keys().copied().collect();
    Ok(Some((write_ledger(value, ledger, at)?, copies)))
}
