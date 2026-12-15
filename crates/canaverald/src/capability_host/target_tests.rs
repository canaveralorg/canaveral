//! Target checks through the target-authority port, and the single routing
//! decision of the ordered path, driven by the scriptable fake.

use super::*;
use canaveral_capability::NetworkLimits;
use canaveral_domain::{CredentialKind, MemoryStore, ProjectScope};
use contract::Operation;

const NODE: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};

fn grant() -> TargetGrant {
    let kind = CredentialKind::LeaseKey;
    TargetGrant::lease(
        LeaseTarget {
            scope: LeaseScope {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                request_id: Uuid::from_u128(4),
                lease_id: Uuid::from_u128(5),
            },
            node: NODE,
        },
        kind.verifier(&kind.generate().unwrap()).unwrap(),
    )
}

fn hop(authority: Arc<FakeTargetAuthority>) -> LocalCapabilityHop<MemoryStore> {
    let mut hop = LocalCapabilityHop::new(
        Arc::new(MemoryStore::default()),
        Some(NODE),
        Arc::default(),
        Arc::new(RefusingConnector),
        ChangeSignal::default(),
        None,
    );
    hop.authority = authority;
    hop
}

fn call(operation: Operation) -> CapabilityCall {
    CapabilityCall {
        channel: Uuid::from_u128(9),
        request: Request {
            version: contract::VERSION,
            operation,
            mutation: None,
            arguments: serde_json::json!({"path": "/"}),
        },
    }
}

#[test]
fn a_grant_is_keyed_by_its_lease() {
    let grant = grant();
    assert_eq!(grant.key, TargetKey::Lease(grant.target.scope));
    assert_eq!(grant.organisation(), Uuid::from_u128(2));
    assert_eq!(grant.generation(), Uuid::from_u128(5));
    assert_eq!(grant.node(), NODE);
}

#[tokio::test]
async fn an_ended_lease_refuses_every_hop_call_before_a_session_opens() {
    let authority = Arc::new(FakeTargetAuthority::refusing(
        ErrorCode::CapabilityLeaseEnded,
    ));
    let hop = hop(authority.clone());
    assert!(matches!(
        hop.advertisement(grant()).await,
        Err(ErrorCode::CapabilityLeaseEnded)
    ));
    assert!(matches!(
        hop.invoke(grant(), call(Operation::FilesStat)).await,
        Err(ErrorCode::CapabilityLeaseEnded)
    ));
    assert_eq!(authority.calls(), 2);
    assert!(hop.sessions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_stale_clock_refuses_the_call_with_its_own_code() {
    let authority = Arc::new(FakeTargetAuthority::admitting(grant().target));
    authority.set_revalidate(Err(ErrorCode::EphemeralClockUnavailable));
    let hop = hop(authority);
    assert!(matches!(
        hop.invoke(grant(), call(Operation::FilesStat)).await,
        Err(ErrorCode::EphemeralClockUnavailable)
    ));
}

#[tokio::test]
async fn the_lifecycle_fence_answers_through_the_authority() {
    let authority = FakeTargetAuthority::admitting(grant().target);
    let fence = LeaseAuthority {
        authority: &authority,
        caller: grant(),
    };
    assert_eq!(fence.check().await, Ok(()));
    authority.set_lifecycle(Err(ErrorCode::CapabilityLeaseEnded));
    assert_eq!(fence.check().await, Err(ErrorCode::CapabilityLeaseEnded));
    // A revalidation failure does not stand in for the lifecycle fence.
    authority.set_lifecycle(Ok(()));
    authority.set_revalidate(Err(ErrorCode::CapabilityLeaseEnded));
    assert_eq!(fence.check().await, Ok(()));
}

struct Display;

impl HostCapabilityProvider for Display {
    fn advertisement(&self, _: LeaseTarget) -> Advertisement {
        Advertisement {
            managed_staging: false,
            version: contract::VERSION,
            operations: vec![Operation::DisplayFrames, Operation::FilesStat],
            limits: contract::Limits::default(),
        }
    }

    fn invoke(&self, _: LeaseTarget, _: Uuid, _: Request) -> CapabilityFuture<'_, Reply> {
        Box::pin(async { Ok(Reply::Error(contract::Error::NotFound)) })
    }
}

#[test]
fn one_routing_decision_covers_every_route() {
    let target = grant().target;
    let guest = Advertisement {
        managed_staging: true,
        version: contract::VERSION,
        operations: vec![
            Operation::FilesStat,
            Operation::FilesUpload,
            Operation::NetworkForward,
        ],
        limits: contract::Limits {
            network: Some(NetworkLimits::default()),
            ..contract::Limits::default()
        },
    };
    let host: Arc<dyn HostCapabilityProvider> = Arc::new(Display);
    let mut bindings = ProviderBindings::guest();
    bindings.bind(
        Operation::DisplayFrames,
        Some(CapabilityProvider::Host(host.clone())),
    );
    bindings.bind(
        Operation::FilesRead,
        Some(CapabilityProvider::Host(host.clone())),
    );
    let mut active = bindings.negotiate(target, Some(&guest), true).unwrap();
    let generation = NonZeroU64::new(7).unwrap();
    active.guest_generation = Some(generation);

    assert!(matches!(
        active.route(Operation::FilesStat, None),
        Route::Guest
    ));
    // The host provider does not advertise files.read, so nothing answers it.
    assert!(matches!(
        active.route(Operation::FilesRead, None),
        Route::Unsupported
    ));
    assert!(matches!(
        active.route(Operation::TerminalAttach, None),
        Route::Unsupported
    ));
    assert!(matches!(
        active.route(Operation::NetworkForward, None),
        Route::UpgradeRequired
    ));
    assert!(matches!(
        active.route(Operation::DisplayFrames, None),
        Route::UpgradeRequired
    ));
    assert!(matches!(
        active.route(Operation::LifecycleStart, None),
        Route::Lifecycle
    ));
    assert!(matches!(
        active.route(Operation::FilesUpload, Some(generation)),
        Route::Guest
    ));
    let other = NonZeroU64::new(8).unwrap();
    assert!(matches!(
        active.route(Operation::FilesUpload, Some(other)),
        Route::ChannelLost
    ));
    assert!(matches!(
        active.route(Operation::FilesStat, Some(generation)),
        Route::ChannelLost
    ));

    let mut bindings = ProviderBindings::default();
    bindings.bind(
        Operation::FilesStat,
        Some(CapabilityProvider::Host(host.clone())),
    );
    let active = bindings.negotiate(target, None, false).unwrap();
    assert!(matches!(
        active.route(Operation::FilesStat, None),
        Route::Host(provider) if Arc::ptr_eq(&provider, &host)
    ));
    assert!(matches!(
        active.route(Operation::LifecycleStart, None),
        Route::Unsupported
    ));
}
