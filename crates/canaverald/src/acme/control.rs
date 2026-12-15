//! The committed-state authority the order worker reads and writes through.

use super::AuthorityError;
use canaveral_domain::{
    Actor, Applied, Command, CommandV2, Mutation, NodeActor, Outcome, Query, QueryKind, Store,
    Timestamp, View,
};
use canaveral_store::{replication::LeaderCommandAuthority, SqliteStore};
use std::future::Future;

/// Reads and leader-fenced commits for the order worker.
///
/// The futures are `Send` because an authority request may hold one while it
/// authorises a finalisation.
pub(super) trait OrderControl: Sync {
    fn read(&self, kind: QueryKind) -> impl Future<Output = Result<View, AuthorityError>> + Send;
    fn clock(&self) -> impl Future<Output = Result<Timestamp, AuthorityError>> + Send;
    fn check_leader(&self) -> impl Future<Output = Result<(), AuthorityError>> + Send;
    fn commit(
        &self,
        mutation: Mutation,
    ) -> impl Future<Output = Result<Applied, AuthorityError>> + Send;
    /// The node recorded as the verifier of a refreshed proof.
    fn verifier(&self) -> NodeActor;
}

/// The production control: the local store under one leader term.
pub(super) struct LeaderControl<'a> {
    pub(super) store: &'a SqliteStore,
    pub(super) leader: LeaderCommandAuthority,
}

impl OrderControl for LeaderControl<'_> {
    async fn read(&self, kind: QueryKind) -> Result<View, AuthorityError> {
        self.store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind,
            })
            .await
            .map_err(|_| AuthorityError::Unavailable)?
            .map(|reply| reply.value)
            .map_err(|_| AuthorityError::Unavailable)
    }

    async fn clock(&self) -> Result<Timestamp, AuthorityError> {
        if let View::Clock(clock) = self.read(QueryKind::Clock).await? {
            Ok(clock)
        } else {
            Err(AuthorityError::Unavailable)
        }
    }

    async fn check_leader(&self) -> Result<(), AuthorityError> {
        if self.store.leader_command_authority().await.ok() == Some(self.leader)
            && self
                .store
                .ephemeral_clock_available()
                .await
                .unwrap_or(false)
        {
            Ok(())
        } else {
            Err(AuthorityError::Unavailable)
        }
    }

    async fn commit(&self, mutation: Mutation) -> Result<Applied, AuthorityError> {
        let Outcome::V1(outcome) = self
            .store
            .propose_leader_command(self.leader, command(mutation))
            .await
            .map_err(|_| AuthorityError::Unavailable)?
            .outcome;
        if let Applied::Rejected(_) = outcome {
            return Err(AuthorityError::Unavailable);
        }
        Ok(outcome)
    }

    fn verifier(&self) -> NodeActor {
        NodeActor {
            node_id: self.leader.leader.node_id,
            incarnation: self.leader.leader.incarnation,
        }
    }
}

pub(super) fn command(mutation: Mutation) -> Command {
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation,
    })
}
