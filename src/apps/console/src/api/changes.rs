//! The changes that the screens make. Each builds the SDK's call, hands it to
//! [`Mutations`] and says what to read again once it settles, so the outcome
//! lands even when the dialog that started it has closed.

use canaveral_sdk::{
    generate_credential, setup_account_id,
    types::{
        AccountPatch, FirstOwnerSetupPut, Id, Installation, KeyAction, NamePatch,
        OrganisationMemberPatch, OrganisationMemberPut, OrganisationPut, OrganisationRole,
        ProjectKeyPut, ProjectMemberPatch, ProjectMemberPut, ProjectPut, ProjectRole, SetupGrant,
        SetupIssuePut,
    },
    Body, Call, CanaveralClient, CredentialKind, Error, ErrorCode, Secret, Uuid,
};
use gpui_kit::{App, Entity};
use serde_json::json;

use super::{live, Live, MutationId, MutationState, Mutations, Session};
use crate::model::{
    errors::{self, Wording},
    forms,
};

/// The client of the session, while someone is signed in.
pub(super) fn client(cx: &App) -> Result<CanaveralClient, Wording> {
    let session = Session::global(cx);
    let session = session.read(cx);
    session
        .client
        .clone()
        .filter(|_| session.epoch().is_some())
        .ok_or(errors::NOT_SIGNED_IN)
}

fn conflict(error: &Error) -> bool {
    error.code() == Some(&ErrorCode::VersionConflict)
}

/// A change whose answer was lost and which cannot be sent again as itself,
/// such as one past the API's receipt window. The dialog then says that the
/// Console has read the state again ([`errors::CHANGE_UNCERTAIN`]), so the
/// change must read it again.
fn lost_for_good(error: &Error) -> bool {
    matches!(error, Error::UncertainMutation(uncertain) if !uncertain.can_retry())
}

/// Whether a settled send of a change leaves the data it changed to be read
/// again: once it is done, after a lost answer that cannot be tried again, and
/// after a version conflict where `on_conflict`.
pub(super) fn reads_again(state: &MutationState, on_conflict: bool) -> bool {
    match state {
        MutationState::Done(_) => true,
        MutationState::Failed(error) => lost_for_good(error) || (on_conflict && conflict(error)),
        MutationState::Sending => false,
    }
}

/// Records what a failed change says about the session: an expired session
/// ends everywhere.
pub(super) fn report(error: &Error, cx: &mut App) {
    Session::global(cx).update(cx, |session, cx| session.report(error, cx));
}

/// Gives the signed-in account a new name: `editMe`, on the version that
/// `getMe` read. Then the session reads the account again, so every screen
/// shows the new name. A version conflict reads it again too, and so does a
/// lost answer that cannot be tried again.
pub fn edit_me(display_name: &str, cx: &mut App) -> Result<MutationId, Wording> {
    let display_name = forms::name(display_name)?;
    let client = client(cx)?;
    let session = Session::global(cx);
    let version = session
        .read(cx)
        .state()
        .me()
        .ok_or(errors::NOT_SIGNED_IN)?
        .account
        .version;
    let call = client.edit_me(version, AccountPatch { display_name });
    Ok(Mutations::global(cx).update(cx, |mutations, cx| {
        mutations.send_then(
            call,
            move |state, cx| {
                if let MutationState::Failed(error) = state {
                    report(error, cx);
                }
                if reads_again(state, true) {
                    session.update(cx, |session, cx| session.refresh_me(cx));
                }
            },
            cx,
        )
    }))
}

/// Accepts an invitation: `redeemSetup` with only the setup credential and
/// the session, as `canaveral setup --accept` does. Then the session and the
/// organisations are read again, so the new membership shows. The API keeps no
/// receipt of a setup to replay, so after a lost answer they are read again
/// too, and the person sees whether it worked.
pub fn accept_invitation(credential: &str, cx: &mut App) -> Result<MutationId, Wording> {
    let credential = credential.trim();
    // Text that is not a setup credential gets the API's own refusal, as the
    // command line tool does, without sending it.
    if setup_account_id(credential).is_err() {
        return Err(errors::INVITATION_REFUSED);
    }
    let client = client(cx)?;
    let call = client.redeem_setup(Body::raw(json!({ "token": credential })));
    let session = Session::global(cx);
    Ok(Mutations::global(cx).update(cx, |mutations, cx| {
        mutations.send_then(
            call,
            move |state, cx| {
                let read_again = match state {
                    MutationState::Done(_) => true,
                    MutationState::Failed(Error::UncertainMutation(_)) => true,
                    MutationState::Failed(error) => {
                        // A refused credential is `invalid_credentials` too,
                        // which does not end the session here.
                        if error.code() == Some(&ErrorCode::Unauthenticated) {
                            report(error, cx);
                        }
                        false
                    }
                    MutationState::Sending => false,
                };
                if read_again {
                    session.update(cx, |session, cx| session.refresh_me(cx));
                    live::reload_organisations(cx);
                }
            },
            cx,
        )
    }))
}

/// Renames the installation: `editInstallation`, on the version that `live`
/// read. Then, or after a version conflict or a lost answer that cannot be
/// tried again, `live` reads it again.
pub fn rename_installation(
    live: &Entity<Live<Installation>>,
    name: &str,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let name = forms::name(name)?;
    let client = client(cx)?;
    let version = live
        .read(cx)
        .state()
        .loaded()
        .ok_or(errors::NOT_LOADED)?
        .version;
    let call = client.edit_installation(version, NamePatch { name });
    let live = live.clone();
    Ok(Mutations::global(cx).update(cx, |mutations, cx| {
        mutations.send_then(
            call,
            move |state, cx| {
                if let MutationState::Failed(error) = state {
                    report(error, cx);
                }
                if reads_again(state, true) {
                    live.update(cx, |live, cx| live.reload(cx));
                }
            },
            cx,
        )
    }))
}

/// Creates an organisation with its first owner: `createOrganisation`, with a
/// new organisation ID. Then, or after a lost answer that cannot be tried
/// again, the organisations are read again.
pub fn create_organisation(
    name: &str,
    first_owner: &str,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let name = forms::name(name)?;
    let first_owner_id = forms::first_owner(first_owner)?;
    let client = client(cx)?;
    let call = client.create_organisation(
        Uuid::new_v4(),
        OrganisationPut {
            first_owner_id,
            name,
            setup: None,
        },
    );
    Ok(Mutations::global(cx).update(cx, |mutations, cx| {
        mutations.send_then(
            call,
            |state, cx| {
                if let MutationState::Failed(error) = state {
                    report(error, cx);
                }
                if reads_again(state, false) {
                    live::reload_organisations(cx);
                }
            },
            cx,
        )
    }))
}

/// Sends `call`, then calls `reload` once it is done, after a lost answer
/// that cannot be tried again and, where `on_conflict`, after a version
/// conflict. An expired session ends everywhere.
pub(super) fn send<R>(
    call: Call<R>,
    on_conflict: bool,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> MutationId {
    Mutations::global(cx).update(cx, |mutations, cx| {
        mutations.send_then(
            call,
            move |state, cx| {
                if let MutationState::Failed(error) = state {
                    report(error, cx);
                }
                if reads_again(state, on_conflict) {
                    reload(cx);
                }
            },
            cx,
        )
    })
}

/// A new credential of `kind`, made here as the command line tool makes it.
/// The API keeps only what it needs to check it, so it is shown once.
fn credential(kind: CredentialKind) -> Result<Secret, Wording> {
    generate_credential(kind).map_err(|_| errors::CREDENTIAL_UNAVAILABLE)
}

/// Adds a member to an organisation: `createOrganisationMember`, with a new
/// member ID and a new setup credential, which this returns to be shown once.
/// The member redeems it to set up an account or to join with one.
pub fn add_member(
    organisation: Id,
    role: OrganisationRole,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<(MutationId, Secret), Wording> {
    let client = client(cx)?;
    let setup = credential(CredentialKind::Setup)?;
    let call = client.create_organisation_member(
        organisation,
        Uuid::new_v4(),
        OrganisationMemberPut {
            role,
            setup: SetupGrant {
                id: Uuid::new_v4(),
                token: setup.expose().to_owned(),
                ttl_seconds: None,
            },
        },
    );
    Ok((send(call, false, reload, cx), setup))
}

/// Gives a member of an organisation another role:
/// `editOrganisationMember`, on the version that was read.
pub fn change_member_role(
    organisation: Id,
    member: Id,
    version: u64,
    role: OrganisationRole,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = client.edit_organisation_member(
        organisation,
        member,
        version,
        OrganisationMemberPatch { role },
    );
    Ok(send(call, true, reload, cx))
}

/// Removes a member from an organisation: `deleteOrganisationMember`, on the
/// version that was read.
pub fn remove_member(
    organisation: Id,
    member: Id,
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = client.delete_organisation_member(organisation, member, version);
    Ok(send(call, true, reload, cx))
}

/// Issues a new setup credential to a member whose setup is pending:
/// `issueSetupCredential`, which replaces one that was not redeemed. The
/// credential is returned to be shown once.
pub fn issue_setup(
    organisation: Id,
    member: Id,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<(MutationId, Secret), Wording> {
    let client = client(cx)?;
    let setup = credential(CredentialKind::Setup)?;
    let call = client.issue_setup_credential(
        organisation,
        Uuid::new_v4(),
        SetupIssuePut {
            member_id: member,
            note: None,
            token: setup.expose().to_owned(),
            ttl_seconds: None,
        },
    );
    Ok((send(call, false, reload, cx), setup))
}

/// Issues the setup credential of an organisation's first owner, for an
/// operator: `issueFirstOwnerSetup`, which replaces an earlier one. The
/// credential is returned to be shown once.
pub fn issue_first_owner_setup(
    organisation: Id,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<(MutationId, Secret), Wording> {
    let client = client(cx)?;
    let setup = credential(CredentialKind::Setup)?;
    let call = client.issue_first_owner_setup(
        organisation,
        FirstOwnerSetupPut {
            id: Uuid::new_v4(),
            note: None,
            token: setup.expose().to_owned(),
            ttl_seconds: None,
        },
    );
    Ok((send(call, false, reload, cx), setup))
}

/// Creates a project in an organisation: `createProject`, with a new project
/// ID and a new ID for the caller's own access as its first owner.
pub fn create_project(
    organisation: Id,
    name: &str,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let name = forms::name(name)?;
    let client = client(cx)?;
    let call = client.create_project(
        organisation,
        Uuid::new_v4(),
        ProjectPut {
            first_owner_id: Uuid::new_v4(),
            name,
        },
    );
    Ok(send(call, false, reload, cx))
}

/// Renames a project: `editProject`, on the version that was read.
pub fn rename_project(
    organisation: Id,
    project: Id,
    version: u64,
    name: &str,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let name = forms::name(name)?;
    let client = client(cx)?;
    let call = client.edit_project(organisation, project, version, NamePatch { name });
    Ok(send(call, true, reload, cx))
}

/// Deletes an empty project: `deleteProject`, on the version that was read.
pub fn delete_project(
    organisation: Id,
    project: Id,
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = client.delete_project(organisation, project, version);
    Ok(send(call, true, reload, cx))
}

/// Gives a member of the organisation access to a project:
/// `createProjectMember`, with a new ID for the access.
pub fn grant_access(
    organisation: Id,
    project: Id,
    organisation_member: Id,
    role: ProjectRole,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = client.create_project_member(
        organisation,
        project,
        Uuid::new_v4(),
        ProjectMemberPut {
            organisation_member_id: organisation_member,
            role,
        },
    );
    Ok(send(call, false, reload, cx))
}

/// Gives someone with access to a project another role:
/// `editProjectMember`, on the version that was read.
pub fn change_access_role(
    organisation: Id,
    project: Id,
    member: Id,
    version: u64,
    role: ProjectRole,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = client.edit_project_member(
        organisation,
        project,
        member,
        version,
        ProjectMemberPatch { role },
    );
    Ok(send(call, true, reload, cx))
}

/// Takes someone's access to a project away: `deleteProjectMember`, on the
/// version that was read.
pub fn remove_access(
    organisation: Id,
    project: Id,
    member: Id,
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = client.delete_project_member(organisation, project, member, version);
    Ok(send(call, true, reload, cx))
}

/// Creates a project key: `createProjectKey`, with a new key ID, its name,
/// what it may do and a key made here, as `canaveral key create` makes it.
/// The contract's request asks for the key itself, and the API keeps only
/// what it needs to check it. The key is returned to be shown once, after
/// the API has answered; Try again after a lost answer sends the same key.
pub fn create_key(
    organisation: Id,
    project: Id,
    name: &str,
    actions: Vec<KeyAction>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<(MutationId, Secret), Wording> {
    let name = forms::name(name)?;
    let client = client(cx)?;
    let key = credential(CredentialKind::ProjectKey)?;
    let call = client.create_project_key(
        organisation,
        project,
        Uuid::new_v4(),
        ProjectKeyPut {
            actions,
            name,
            token: key.expose().to_owned(),
        },
    );
    Ok((send(call, false, reload, cx), key))
}

/// Revokes a project key: `deleteProjectKey`, on the version that was read.
pub fn revoke_key(
    organisation: Id,
    project: Id,
    key: Id,
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = client.delete_project_key(organisation, project, key, version);
    Ok(send(call, true, reload, cx))
}

#[cfg(test)]
mod tests {
    use canaveral_sdk::{
        testing::{FakeApi, FakeResponse},
        ApiOrigin, ClientOptions, Credentials,
    };

    use super::*;

    /// What a send of a call against `api` fails with.
    fn failure<R: Send + 'static>(call: canaveral_sdk::Call<R>) -> MutationState {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        match runtime.block_on(call.untyped().send()) {
            Ok(response) => MutationState::Done(response.data),
            Err(error) => MutationState::Failed(error),
        }
    }

    /// A client that leaves a lost answer to the caller at once.
    fn client(api: &FakeApi) -> CanaveralClient {
        let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
        let mut options = ClientOptions::new(origin, Credentials::anonymous());
        options.mutation_retries = 0;
        api.client_with(options)
    }

    fn organisation(api: &FakeApi) -> canaveral_sdk::Call {
        client(api)
            .create_organisation(Uuid::new_v4(), Body::raw(json!({})))
            .untyped()
    }

    #[test]
    fn a_change_reads_again_when_it_is_done_or_lost_for_good() {
        let api = FakeApi::new();
        assert!(reads_again(&MutationState::Done(json!({})), false));
        assert!(!reads_again(&MutationState::Sending, true));

        // A lost answer that cannot be tried again: the dialog says the
        // Console has read the state again, and so it must, whatever the
        // change.
        api.disconnect("redeemSetup");
        let lost = failure(client(&api).redeem_setup(Body::raw(json!({ "token": "x" }))));
        assert!(
            matches!(&lost, MutationState::Failed(Error::UncertainMutation(u)) if !u.can_retry()),
            "{lost:?}"
        );
        assert!(reads_again(&lost, false));
        assert!(reads_again(&lost, true));

        // A lost answer that Try again sends as the same change reads nothing
        // yet: the replay settles it.
        api.disconnect("createOrganisation");
        let retryable = failure(organisation(&api));
        assert!(
            matches!(&retryable, MutationState::Failed(Error::UncertainMutation(u)) if u.can_retry()),
            "{retryable:?}"
        );
        assert!(!reads_again(&retryable, true));

        api.reply(
            "createOrganisation",
            FakeResponse::problem(412, "version_conflict"),
        );
        let conflict = failure(organisation(&api));
        assert!(reads_again(&conflict, true));
        assert!(!reads_again(&conflict, false));

        api.reply(
            "createOrganisation",
            FakeResponse::problem(403, "forbidden"),
        );
        let refused = failure(organisation(&api));
        assert!(!reads_again(&refused, true));
    }
}
