use super::*;
use uuid::Uuid;

#[test]
fn project_policy_intersects_parent_grants_and_cannot_raise_limits() {
    let parent = EphemeralPolicy {
        max_lifetime_seconds: 60,
        image_sources: [ImageSource::Installation].into(),
        network_access: [NetworkAccess::Internet].into(),
        ..EphemeralPolicy::default()
    };
    let project = EphemeralPolicy {
        network_access: [NetworkAccess::Internet, NetworkAccess::Tunnel].into(),
        ..EphemeralPolicy::default()
    };
    let effective = project.narrowed(&parent);
    let mut request = EphemeralSpec {
        kind: EphemeralKind::LinuxSandbox,
        image: "fixture".into(),
        image_source: ImageSource::Installation,
        architecture: "aarch64".into(),
        workload_kind: WorkloadKind::General,
        resources: Resources {
            cpu_millicores: 100,
            ..Resources::default()
        },
        duration_seconds: 60,
        access: [NetworkAccess::Internet].into(),
        priority: 7,
        preemptible: true,
        queue_deadline: 100,
    };
    let scope = ProjectScope {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
    };
    assert_eq!(request.validate(scope), Ok(()));
    assert!(effective.permits(&request));
    request.duration_seconds += 1;
    assert!(!effective.permits(&request));
    request.duration_seconds -= 1;
    request.access.insert(NetworkAccess::Tunnel);
    assert!(!effective.permits(&request));
    request.access.remove(&NetworkAccess::Tunnel);
    request.image_source = ImageSource::Registry;
    assert!(!effective.permits(&request));
    assert!(project.permits(&request));
}

#[test]
fn capacity_releases_the_exact_charge_and_refuses_underflow() {
    let resources = Resources {
        cpu_millicores: 250,
        memory_bytes: 4096,
        ..Resources::default()
    };
    let empty = EphemeralCapacity::default();
    let held = empty.add(resources);
    assert!(held.fits(held));
    assert!(!held.add(resources).fits(held));
    assert_eq!(held.remove(resources), Some(empty));
    assert_eq!(held.remove(resources.add(resources)), None);
    assert_eq!(empty.remove(resources), None);
}
