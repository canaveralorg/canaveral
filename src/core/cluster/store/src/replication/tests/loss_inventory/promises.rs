use super::*;
use crate::replication::promises::holds_target;
use canaveral_domain::persistence::{Record, RecordKey, Transaction};

#[tokio::test(start_paused = true)]
async fn execution_bound_promise_requires_committed_authority_and_replays_without_a_hold() {
    let mut group = Group::start(review_seed(555), 2).await;
    let leader = group.node(0);
    let authority = leader.leader_command_authority().await.unwrap();
    for index in 0..2 {
        let gate = &group.gates[index];
        *gate.promise_timing.lock().unwrap() = Some(timing(1));
        loss_clock(gate, 100 + index as u128, 10);
        group
            .node(index)
            .pin_renewal_roster(authority.membership)
            .await
            .unwrap();
    }
    let [vm, ..] = host::placed(leader).await;
    let run = ProtectedSequence::new(
        leader.identity().installation_id,
        &vm,
        Uuid::from_u128(55_501),
        LeasePosition {
            term: authority.membership.term,
            index: authority.membership.index,
            leader: authority.membership.leader,
        },
    );
    let execution = run.admission.execution;
    let scope = leader.applied_promise_scopes().await.unwrap().remove(0);
    let request = PromiseRequest {
        target: execution.node.into(),
        execution: Some(execution),
        scope: scope.clone(),
        challenge: Uuid::from_u128(55_502),
        sent: RenewalInstant {
            origin: execution.boot_origin,
            elapsed_nanos: 20,
        },
        duration_nanos: LEASE_DURATION_NS,
    };

    let admitted = leader
        .propose(run.admit(10, Uuid::from_u128(55_503)))
        .await
        .unwrap();
    assert_eq!(admitted, Applied::Empty.into());
    let mut command = run.renew(10, Uuid::from_u128(55_504));
    let Command::V2(body) = &mut command;
    let canaveral_domain::Mutation::RenewProtectedExecution {
        committing_term, ..
    } = &mut body.mutation
    else {
        unreachable!()
    };
    *committing_term = authority.term;

    // Give only the follower the bootstrap record for this fixture. It
    // must independently refuse a merely admitted execution before renew.
    let index = leader.health().await.unwrap().last_applied.unwrap();
    group.applied(1, index).await;
    let follower = group.node(1);
    follower
        .database
        .run(|handle| {
            let tx = handle
                .connection
                .transaction()
                .map_err(crate::database::sql_error)?;
            let mut rows = crate::records::Rows::new(&tx, None);
            rows.put(
                RecordKey::ProtectedHostFailover,
                Record::ProtectedHostFailover,
            )?;
            tx.commit().map_err(crate::database::sql_error)?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        follower.reserve_promise(request.clone()).await.unwrap(),
        None
    );

    let grant = leader
        .propose_leader_command(authority, command)
        .await
        .unwrap();
    assert_eq!(grant.outcome, Applied::Empty.into());
    group.applied(1, grant.applied.index).await;
    assert_eq!(leader.reserve_promise(request.clone()).await.unwrap(), None);

    let mut stale_scope = request.clone();
    let PromiseScope::Activation { activation, .. } = &mut stale_scope.scope else {
        panic!("expected an activated scope");
    };
    activation.index += 1;
    let mut other_execution = request.clone();
    other_execution
        .execution
        .as_mut()
        .unwrap()
        .execution_generation = Uuid::from_u128(55_505);
    let mut other_target = request.clone();
    other_target.target.incarnation += 1;
    for invalid in [stale_scope, other_execution, other_target] {
        assert_eq!(follower.reserve_promise(invalid).await.unwrap(), None);
    }
    assert_eq!(
        follower.reserve_promise(request.clone()).await.unwrap(),
        Some(request.clone())
    );
    follower
        .database
        .run(move |handle| {
            let target = LossSubject::from(execution.node);
            assert!(holds_target(&handle.connection, target)?);
            assert!(!holds_target(
                &handle.connection,
                LossSubject {
                    incarnation: target.incarnation + 1,
                    ..target
                },
            )?);
            Ok(())
        })
        .await
        .unwrap();

    // The restarted voter must rebase the active hold at the first
    // qualified sample, even if the old deadline would already be past.
    group.stop(1).await;
    group.restart(1).await;
    let follower = group.node(1);
    let first = 20 + LEASE_DURATION_NS;
    loss_clock(&group.gates[1], 101, first);
    follower.refresh_promise_reservations().await.unwrap();
    let held = scope.clone();
    assert!(!follower
        .update_gate_state(move |state| state.promise_scope_drained(&held))
        .await
        .unwrap());
    loss_clock(&group.gates[1], 101, first + LEASE_DURATION_NS + 1);
    follower.refresh_promise_reservations().await.unwrap();
    assert_eq!(
        follower.reserve_promise(request.clone()).await.unwrap(),
        Some(request)
    );
    assert!(follower
        .update_gate_state(move |state| state.promise_scope_drained(&scope))
        .await
        .unwrap());
    group.close().await;
}
