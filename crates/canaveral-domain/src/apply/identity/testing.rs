//! A scripted Identity for other owners' tests: it answers grant decisions
//! and project memberships from a script instead of Identity's records, with
//! the codes Identity uses.

// Only other owners' unit tests use it; feature builds compile it unused.
#![cfg_attr(not(test), allow(dead_code))]

use super::grant::{Grant, GrantActor};
use super::*;

type Policy = dyn Fn(GrantActor, Action, Target) -> Result<(), ErrorCode>;

/// Decides grants by a fixed policy and knows a fixed set of project
/// memberships.
pub(in crate::apply) struct FakeGrants {
    policy: Box<Policy>,
    memberships: Vec<(Uuid, ProjectScope, Object, ProjectMember)>,
}

impl FakeGrants {
    pub(in crate::apply) fn new(policy: Box<Policy>) -> Self {
        Self {
            policy,
            memberships: Vec::new(),
        }
    }

    /// Records that `account` holds `member` in its project.
    pub(in crate::apply) fn with_member(mut self, account: Uuid, member: ProjectMember) -> Self {
        let object = obj(
            Collection::ProjectMembers {
                project: member.project,
            },
            member.id,
        );
        self.memberships
            .push((account, member.project, object, member));
        self
    }

    /// As [`super::authorize`]: a grant when the policy allows it, its
    /// refusal otherwise.
    pub(in crate::apply) fn authorize(
        &self,
        identity: Identity,
        action: Action,
        target: Target,
    ) -> Decision<Grant<'_>> {
        let actor = identity.grant_actor();
        (self.policy)(actor, action, target)?;
        Ok(Grant::scripted(actor, action, target))
    }

    /// As [`super::project_membership`]: `Forbidden` for a caller that is not
    /// a person, `NotFound` for a person without a membership of `project`.
    pub(in crate::apply) fn project_membership(
        &self,
        identity: Identity,
        project: ProjectScope,
    ) -> Decision<(Object, ProjectMember)> {
        let Identity::Person { account, .. } = identity else {
            return Err(ErrorCode::Forbidden.into());
        };
        self.memberships
            .iter()
            .find(|(holder, scope, ..)| *holder == account && *scope == project)
            .map(|(.., object, member)| (*object, member.clone()))
            .ok_or_else(|| ErrorCode::NotFound.into())
    }
}
