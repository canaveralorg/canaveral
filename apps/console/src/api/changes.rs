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
fn client(cx: &App) -> Result<CanaveralClient, Wording> {
    Session::global(cx)
        .read(cx)
        .client
        .clone()
        .ok_or(errors::NOT_SIGNED_IN)
}

fn conflict(error: &Error) -> bool {
    error.code() == Some(&ErrorCode::VersionConflict)
}

/// Records what a failed change says about the session: an expired session
/// ends everywhere.
fn report(error: &Error, cx: &mut App) {
    Session::global(cx).update(cx, |session, cx| session.report(error, cx));
}

/// Gives the signed-in account a new name: `editMe`, on the version that
/// `getMe` read. Then the session reads the account again, so every screen
/// shows the new name. A version conflict reads it again too.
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
            move |state, cx| match state {
                MutationState::Done(_) => session.update(cx, |session, cx| session.refresh_me(cx)),
                MutationState::Failed(error) => {
                    report(error, cx);
                    if conflict(error) {
                        session.update(cx, |session, cx| session.refresh_me(cx));
                    }
                }
                MutationState::Sending => {}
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
/// read. Then, or after a version conflict, `live` reads it again.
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
                let read_again = match state {
                    MutationState::Done(_) => true,
                    MutationState::Failed(error) => {
                        report(error, cx);
                        conflict(error)
                    }
                    MutationState::Sending => false,
                };
                if read_again {
                    live.update(cx, |live, cx| live.reload(cx));
                }
            },
            cx,
        )
    }))
}

/// Creates an organisation with its first owner: `createOrganisation`, with a
/// new organisation ID. Then the organisations are read again.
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
            |state, cx| match state {
                MutationState::Done(_) => live::reload_organisations(cx),
                MutationState::Failed(error) => report(error, cx),
                MutationState::Sending => {}
            },
            cx,
        )
    }))
}
