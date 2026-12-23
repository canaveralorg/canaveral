//! Voters agree on entries from before only project owners could build,
//! whatever each of them had applied when it was upgraded.

use super::*;
use crate::format::before_gate;
use crate::tests::project_roles::{
    copy_closed, create_service, earlier_entry, keep_only_the_log, logged, seed_member,
    seed_project, set_schema,
};
use crate::tests::{command, committed_rows};
use canaveral_domain::{Applied, ErrorCode, ProjectRole};

#[tokio::test(start_paused = true)]
async fn upgraded_voters_agree_on_earlier_entries_and_never_adopt_an_uncommitted_one() {
    let seed = 308;
    let mut group = Group::start(seed, 3).await;
    let project = seed_project(group.node(0)).await;
    let member = seed_member(group.node(0), project, ProjectRole::Member).await;
    let settled = group.node(0).database.run(|handle| {
        Ok(crate::raft::last_applied(&handle.connection)?
            .unwrap()
            .index)
    });
    let settled = settled.await.unwrap();
    group.applied(2, settled).await;

    // Voter 2's rows as they were before the build.
    group.stop(2).await;
    let before = group.directory.path().join("before.db");
    copy_closed(&group.path(2), &before);
    group.restart(2).await;

    let leader = group.leader(usize::MAX).await;
    let built = command(member, 8100, None, create_service(project, 820));
    let acknowledged = group
        .node(leader)
        .raft
        .client_write(earlier_entry(built))
        .await
        .unwrap();
    assert!(
        matches!(acknowledged.data, Some(Outcome::V1(Applied::Resource(_)))),
        "seed {seed}: {:?}",
        acknowledged.data
    );
    for index in 0..3 {
        group.applied(index, acknowledged.log_id.index).await;
    }
    let expected = committed_rows(group.node(leader)).await;

    // The leader logs one more, which no other voter receives.
    let others: Vec<usize> = (0..3).filter(|index| *index != leader).collect();
    for other in &others {
        group.network.cut(group.id(leader), group.id(*other), true);
        group.network.cut(group.id(*other), group.id(leader), true);
    }
    let unsent = command(member, 8101, None, create_service(project, 821));
    let unanswered = tokio::time::timeout(
        Duration::from_millis(500),
        group.node(leader).raft.client_write(earlier_entry(unsent)),
    )
    .await;
    assert!(!matches!(unanswered, Ok(Ok(_))), "seed {seed}");
    for index in 0..3 {
        group.stop(index).await;
    }
    assert!(logged(&group.path(leader), 821).is_some(), "seed {seed}");
    for other in &others {
        assert!(logged(&group.path(*other), 821).is_none(), "seed {seed}");
    }

    // Voter 2 keeps the build's entry and loses its rows. All three upgrade.
    assert_ne!(leader, 2, "seed {seed}");
    keep_only_the_log(&before, &group.path(2));
    copy_closed(&before, &group.path(2));
    for index in 0..3 {
        set_schema(&group.path(index), before_gate::SCHEMA_VERSION);
    }
    for other in &others {
        group.network.cut(group.id(leader), group.id(*other), false);
        group.network.cut(group.id(*other), group.id(leader), false);
    }
    for other in &others {
        group.restart(*other).await;
    }
    let elected = group.leader(leader).await;
    let refused = group
        .node(elected)
        .propose(command(member, 8102, None, create_service(project, 822)))
        .await
        .unwrap();
    assert_eq!(refused, Applied::Rejected(ErrorCode::Forbidden).into());
    group.restart(leader).await;
    let last = group.node(elected).database.run(|handle| {
        Ok(crate::raft::last_applied(&handle.connection)?
            .unwrap()
            .index)
    });
    let last = last.await.unwrap();
    for index in 0..3 {
        group.applied(index, last).await;
        assert_eq!(
            committed_rows(group.node(index)).await,
            expected,
            "seed {seed}: voter {index}"
        );
    }
    for index in 0..3 {
        group.stop(index).await;
        let path = group.path(index);
        assert!(!logged(&path, 820).unwrap().contains("owners_build"));
        assert!(logged(&path, 821).is_none(), "seed {seed}: voter {index}");
        assert!(logged(&path, 822).unwrap().contains("owners_build"));
    }
}
