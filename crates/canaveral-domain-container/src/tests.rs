use super::*;
use canaveral_domain_cluster::{PermanentObservation, PermanentObservationState};

fn service() -> ServiceSpec {
    ServiceSpec {
        architecture: "aarch64".into(),
        replicas: 1,
        containers: vec![ServiceContainer {
            name: "web".into(),
            image: ImageRef {
                id: Uuid::from_u128(1),
            },
            resources: Resources {
                cpu_millicores: 100,
                ..Resources::default()
            },
            ports: vec![ServicePort {
                name: "http".into(),
                port: 80,
            }],
            health_check: Some(HealthCheck {
                port: "http".into(),
                interval_seconds: 1,
                timeout_seconds: 1,
                failure_threshold: 2,
                success_threshold: 2,
            }),
            restart_policy: RestartPolicy::OnFailure,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: None,
            args: None,
        }],
    }
}

#[test]
fn readiness_requires_fresh_running_and_threshold_probe_evidence() {
    let service = service();
    let mut health = Health::default();
    let running = PermanentObservation {
        sequence: 1,
        exits: 0,
        restarts: 0,
        state: PermanentObservationState::Running { ready: true },
        uncertain_if_live: true,
    };
    assert_eq!(
        health.observe(Some(&service), true, running, 10, false),
        Some((false, false))
    );
    let probe = |health: &mut Health, sequence, passed, at| {
        let report = ServiceProbeReport {
            version: 1,
            container: 0,
            sequence,
            passed,
        };
        health.report(&service, probe_check(&service, report).unwrap(), report, at)
    };
    assert_eq!(probe(&mut health, 1, true, 10), Ok((false, false)));
    assert_eq!(
        probe(&mut health, 2, true, 10),
        Err(ErrorCode::PermanentReportStale)
    );
    assert_eq!(probe(&mut health, 2, true, 11), Ok((true, true)));
    assert_eq!(valid_until(&service, &health, 11), Some(36));
    assert_eq!(probe(&mut health, 3, false, 11), Ok((true, false)));
    assert_eq!(probe(&mut health, 4, false, 11), Ok((false, true)));
    assert_eq!(
        probe(&mut health, 5, true, 36),
        Err(ErrorCode::PermanentReportStale)
    );
}

#[test]
fn a_remote_replica_restart_accounts_for_each_member_policy() {
    let mut service = service();
    assert_eq!(service.exit_restarts(0, true, false), Ok(true));
    assert_eq!(service.exit_restarts(0, false, false), Ok(false));

    let mut peer = service.containers[0].clone();
    peer.name = "worker".into();
    peer.restart_policy = RestartPolicy::Always;
    service.containers.push(peer);
    assert_eq!(service.exit_restarts(0, false, true), Ok(true));
    assert_eq!(service.exit_restarts(0, false, false), Ok(false));
    assert_eq!(
        service.exit_restarts(2, false, true),
        Err(ErrorCode::InvalidRequest)
    );
}
