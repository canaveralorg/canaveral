use super::*;

pub(in crate::apply) fn ceiling(
    reader: &impl Reader,
    organisation: Uuid,
) -> Decision<EphemeralPolicy> {
    required(reader, obj(Collection::Organisations, organisation))?;
    Ok(records::get(reader, &CeilingKey::new(organisation))?.unwrap_or_default())
}

fn configured_policy(
    reader: &impl Reader,
    scope: EphemeralScope,
) -> StorageResult<EphemeralPolicy> {
    Ok(records::get(reader, &PolicyKey::new(scope))?.unwrap_or_default())
}

pub(in crate::apply) fn usage(
    reader: &impl Reader,
    scope: EphemeralScope,
) -> StorageResult<EphemeralUsage> {
    Ok(records::get(reader, &UsageKey::new(scope))?.unwrap_or_default())
}

pub(in crate::apply) fn policy(
    reader: &impl Reader,
    scope: EphemeralScope,
) -> Decision<EphemeralPolicy> {
    let own = configured_policy(reader, scope)?;
    Ok(match scope {
        EphemeralScope::Organisation { organisation_id } => {
            own.narrowed(&ceiling(reader, organisation_id)?)
        }
        EphemeralScope::Project { project } => own.narrowed(&policy(
            reader,
            EphemeralScope::Organisation {
                organisation_id: project.organisation_id,
            },
        )?),
    })
}

/// Environment's quota fact for the owners of permanent compute.
pub(in crate::apply) struct Quota;

impl permanent::TenantQuota for Quota {
    fn limits(
        &self,
        reader: &impl Reader,
        scope: EphemeralScope,
    ) -> Decision<permanent::TenantLimits> {
        let policy = policy(reader, scope)?;
        Ok(permanent::TenantLimits {
            held: policy.held,
            max_size: policy.max_size,
            image_sources: policy.image_sources,
        })
    }

    fn ephemeral_held(
        &self,
        reader: &impl Reader,
        scope: EphemeralScope,
    ) -> StorageResult<EphemeralCapacity> {
        Ok(usage(reader, scope)?.held)
    }
}

fn target(scope: EphemeralScope) -> Target {
    match scope {
        EphemeralScope::Organisation { organisation_id } => Target::Organisation(organisation_id),
        EphemeralScope::Project { project } => Target::Project(project),
    }
}

pub(in crate::apply) fn read_policy(
    reader: &impl Reader,
    identity: Identity,
    scope: EphemeralScope,
) -> Decision<View> {
    let route = match scope {
        EphemeralScope::Organisation { .. } => route(OperationId::GetOrganisationEphemeralPolicy),
        EphemeralScope::Project { .. } => route(OperationId::GetProjectEphemeralPolicy),
    };
    // The grant is bound to `reader`, the snapshot the reads below use.
    let _grant: identity::Grant<'_> =
        identity::authorize(reader, identity, route.action(), target(scope))?;
    existing_scope(reader, scope)?;
    Ok(View::EphemeralPolicy(policy(reader, scope)?))
}

pub(super) fn existing_scope(reader: &impl Reader, scope: EphemeralScope) -> Decision<()> {
    match scope {
        EphemeralScope::Organisation { organisation_id } => {
            required(reader, obj(Collection::Organisations, organisation_id))?;
        }
        EphemeralScope::Project { project } => {
            required(reader, project_object(project))?;
        }
    }
    Ok(())
}

pub(super) fn policy_impact(
    reader: &impl Reader,
    scope: EphemeralScope,
    policy: &EphemeralPolicy,
) -> StorageResult<Applied> {
    let current = usage(reader, scope)?;
    let held = permanent::total_held(reader, scope, current.held)?;
    Ok(Applied::EphemeralPolicyChanged {
        waiting: if current.waiting.fits(policy.waiting) {
            0
        } else {
            current.waiting.count
        },
        held: if held.fits(policy.held) {
            0
        } else {
            held.count
        },
    })
}
