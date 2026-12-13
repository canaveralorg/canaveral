//! Operator-only, fixed-path lab data. This module is absent from default builds.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    project: Uuid,
    service: Uuid,
    member: String,
}

impl Settings {
    pub(super) fn attach(
        &self,
        organisation: Uuid,
        intent: &Intent,
        network: containers::AttachedNetwork,
    ) -> Result<containers::AttachedNetwork, Failure> {
        let work = intent.dispatch.work;
        let Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        } = work.object.collection
        else {
            return Err(local("host_executor_lab_data_scope_refused"));
        };
        if project.organisation_id != organisation {
            return Err(local("host_executor_lab_data_scope_refused"));
        }
        if project.project_id != self.project || work.object.id != self.service {
            return Ok(network);
        }
        let PermanentConfig::Service(service) = &intent.dispatch.spec.workload else {
            return Err(local("host_executor_lab_data_scope_refused"));
        };
        if !service
            .containers
            .iter()
            .all(|member| member.name == self.member)
            || !allowed(
                &self.member,
                service.replicas,
                work.replica,
                work.generation(),
                service.containers.len(),
            )
        {
            return Err(local("host_executor_lab_data_scope_refused"));
        }
        network
            .with_lab_data(self.member.clone().try_into().map_err(engine_unavailable)?)
            .map_err(engine_unavailable)
    }
}

fn allowed(member: &str, replicas: u16, slot: u16, generation: u64, members: usize) -> bool {
    matches!(member, "ntfy" | "postgres")
        && replicas == 1
        && slot == 0
        && generation == 1
        && members == 1
}

#[test]
fn lab_data_scope_requires_exact_single_first_generation_member() {
    assert!(allowed("ntfy", 1, 0, 1, 1));
    assert!(allowed("postgres", 1, 0, 1, 1));
    assert!(!allowed("postgres", 2, 0, 1, 1));
    assert!(!allowed("postgres", 1, 0, 2, 1));
    assert!(!allowed("other", 1, 0, 1, 1));
    assert!(!allowed("ntfy", 2, 0, 1, 1));
    assert!(!allowed("ntfy", 1, 1, 1, 1));
    assert!(!allowed("ntfy", 1, 0, 2, 1));
    assert!(!allowed("ntfy", 1, 0, 1, 0));
    assert!(!allowed("ntfy", 1, 0, 1, 2));
}
