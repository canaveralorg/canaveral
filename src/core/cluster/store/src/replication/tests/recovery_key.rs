//! A follower keeps its own durable copy of the recovery public key (D124).

use super::*;
use crate::tests::recovery_key::{assert_no_private_material, key_pair, register, rotate};
use canaveral_domain::{Applied, Outcome, Resource, View};

#[tokio::test(start_paused = true)]
async fn follower_keeps_the_applied_recovery_key_without_quorum() {
    let mut group = Group::start(41, 3).await;
    let leader = group.leader(usize::MAX).await;
    let follower = (leader + 1) % 3;
    let View::Resource(Resource::Installation(installation)) =
        read_installation(group.node(follower)).await.value
    else {
        panic!("no installation");
    };
    let (first, second) = (key_pair(11), key_pair(12));
    // Forwarded from a follower, the command commits through the leader.
    assert_eq!(
        group
            .node(follower)
            .propose(register(4_100, &first))
            .await
            .unwrap(),
        Outcome::V1(Applied::Empty)
    );
    assert_eq!(
        group
            .node(follower)
            .propose(rotate(
                4_101,
                1,
                &first,
                installation.id,
                Uuid::from_u128(4_101),
                &second
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Empty)
    );
    group.converge(leader).await;

    // With every node stopped there is no quorum; each node still reads the
    // key from its own stopped store.
    for index in 0..3 {
        group.stop(index).await;
    }
    for index in 0..3 {
        let local = crate::recovery::local_recovery_key(group.path(index), group.marker(index))
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("node {index} has no local recovery key"));
        assert_eq!(
            (local.public_key, local.revision),
            (second.verifying_key().to_bytes(), 2),
            "node {index}"
        );
    }
    assert_no_private_material(group.directory.path(), &[&first, &second]);
}
