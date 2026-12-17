use super::*;

pub(super) async fn assert_bootstrap_policy(
    store: &SqliteStore,
    voter: &TestVoter,
    local_request: bool,
    committed: bool,
) {
    // Bootstrap policy supplied at startup cannot modify an initialized replica.
    let reopened = canaverald::initialise_durable_with_loss_policy(
        store,
        voter.directory.path(),
        "Fixture",
        "Control",
        false,
        canaverald::LossBootstrap {
            lab_timing: true,
            failover: local_request,
        },
        |_| panic!("an enrolled replica must never bootstrap again"),
    )
    .await
    .unwrap();
    assert!(reopened.setup_credential.is_none());
    assert_eq!(store.protected_host_failover().await.unwrap(), committed);
}

#[tokio::test]
async fn opted_out_installation_stays_disabled_when_successor_requests_failover() {
    let _cluster = CLUSTER.lock().await;
    let simulation = LossVoters::new();
    let (voters, mut stores, network, _, _) = simulation.start().await;
    let initial = elected(&voters, &stores, None).await;
    assert_bootstrap_policy(&stores[initial], &voters[initial], false, false).await;
    let successor = turn_over(&voters, &mut stores, &network, &simulation, initial).await;
    assert_bootstrap_policy(&stores[successor], &voters[successor], true, false).await;
    let target = NodeActor {
        node_id: Uuid::from_u128(10_000),
        incarnation: 1,
    };
    assert_eq!(
        stores[successor]
            .advance_stateless_replacement(target, &mut ReplacementObservation::default())
            .await
            .unwrap(),
        ReplacementStep::Disabled,
    );
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
