//! The changes that the screens make. Each builds the SDK's call, hands it to
//! [`Mutations`] and says what to read again once it settles, so the outcome
//! lands even when the dialog that started it has closed.

use canaveral_sdk::{
    setup_account_id,
    types::{AccountPatch, Installation, NamePatch, OrganisationPut},
    Body, CanaveralClient, Error, ErrorCode, Uuid,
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
    Session::global(cx)
        .read(cx)
        .client
        .clone()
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
