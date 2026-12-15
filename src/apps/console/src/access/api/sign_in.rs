//! Signing in and out, and setting up an account, as the command line tool
//! does: the Console writes the same profile and session files, so the tool is
//! signed in too, and the other way round.
//!
//! None of these goes through [`super::Mutations`]: a sign-in's body holds the
//! password, and the API keeps no receipt of a sign-in, a sign-out or a setup.
//! After an unknown outcome the person simply tries again.

use canaveral_sdk::{
    setup_account_id,
    stored::{Profile, ProfileName, ProfileStore, SessionStore},
    types::{
        BearerSession, Id, SessionCreated, SessionPut, SessionPutDelivery, SetupRedeem,
        SetupRedeemNewAccount,
    },
    CanaveralClient, CredentialKind, Credentials, Error, ErrorCode, InvalidResponseError, Uuid,
};
use gpui_kit::Context;

use super::{Session, Signing};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        session::Attempt,
    },
};

impl Session {
    /// Signs in to the installation in use with an account ID and a password,
    /// then saves the profile and the session and connects with them. Does
    /// nothing while something else is being sent.
    pub fn sign_in(&mut self, account_id: Id, password: String, cx: &mut Context<Self>) {
        let Some(signing) = self.signing.clone() else {
            return;
        };
        let profile = self.profiles.clone().zip(self.profile.clone());
        self.start(cx, async move {
            sign_in(signing, profile, account_id, password).await
        });
    }

    /// Ends the session at the installation and forgets it on this computer.
    /// A newer session that another program saved meanwhile stays.
    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(credentials), Some(signing)) = (
            self.client.clone(),
            self.credentials.clone(),
            self.signing.clone(),
        ) else {
            return;
        };
        if self.attempt.is_sending() {
            return;
        }
        self.new_account = None;
        self.start(cx, async move {
            sign_out(&client, &signing.store, credentials).await
        });
    }

    /// Redeems a setup credential for a new account, then signs in to it.
    /// The account ID follows from the credential, so the person learns it
    /// even when the answer is lost.
    pub fn set_up(
        &mut self,
        token: String,
        display_name: String,
        password: String,
        cx: &mut Context<Self>,
    ) {
        if self.attempt.is_sending() {
            return;
        }
        let Some(signing) = self.signing.clone() else {
            return;
        };
        // A credential of the wrong form gets the API's one answer for every
        // credential it does not accept, as in the command line tool.
        let Ok(account_id) = setup_account_id(&token) else {
            self.attempt = Attempt::Failed(errors::code(&ErrorCode::InvalidCredentials));
            cx.notify();
            return;
        };
        let profile = self.profiles.clone().zip(self.profile.clone());
        self.attempt = Attempt::Sending;
        cx.notify();
        let body = SetupRedeem::SetupRedeemNewAccount(SetupRedeemNewAccount {
            display_name,
            password: password.clone(),
            token,
        });
        let call = signing.client.redeem_setup(body);
        let task = bridge::run(cx, async move {
            if let Err(error) = call.await {
                return (false, Err(setup_failed(&error, account_id)));
            }
            (true, sign_in(signing, profile, account_id, password).await)
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let (redeemed, result) = task.await;
            let _ = this.update(cx, |this, cx| {
                if redeemed {
                    this.new_account = Some(account_id);
                }
                this.finish(result, cx);
            });
        }));
    }

    /// Sends what `work` sends, then connects again on success or keeps the
    /// failure for the screen.
    fn start(
        &mut self,
        cx: &mut Context<Self>,
        work: impl std::future::Future<Output = Result<(), Wording>> + Send + 'static,
    ) {
        if self.attempt.is_sending() {
            return;
        }
        self.attempt = Attempt::Sending;
        cx.notify();
        let task = bridge::run(cx, work);
        self.working = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| this.finish(result, cx));
        }));
    }

    fn finish(&mut self, result: Result<(), Wording>, cx: &mut Context<Self>) {
        self.working = None;
        match result {
            Ok(()) => {
                self.attempt = Attempt::Idle;
                // The files changed, so this reads the new generation too: the
                // poll finds nothing to do afterwards.
                self.connect(cx);
            }
            Err(wording) => {
                self.attempt = Attempt::Failed(wording);
                cx.notify();
            }
        }
    }
}

/// Signs in as `canaveral login` does, and saves the profile, when there is
/// one, and then the session.
async fn sign_in(
    signing: Signing,
    profile: Option<(ProfileStore, ProfileName)>,
    account_id: Id,
    password: String,
) -> Result<(), Wording> {
    let body = SessionPut {
        account_id,
        delivery: SessionPutDelivery::Bearer,
        password,
    };
    let call = signing.client.sign_in(Uuid::new_v4(), body);
    let created = async { call.await?.value() }
        .await
        .map_err(|error| errors::describe_without_receipt(&error))?
        .value;
    let token = match created {
        SessionCreated::BearerSession(BearerSession { token, .. })
            if CredentialKind::Session.check(&token).is_ok() =>
        {
            token
        }
        _ => return Err(errors::describe(&invalid_answer())),
    };
    let origin = signing.client.origin().clone();
    blocking(move || {
        if let Some((profiles, name)) = profile {
            // The certificate authority that this sign-in trusted, for the
            // next one.
            let ca_certificate = origin
                .is_https()
                .then_some(signing.ca_certificate)
                .flatten();
            profiles.save(&Profile {
                name,
                origin: origin.clone(),
                account: Some(account_id),
                ca_certificate,
            })?;
        }
        signing.store.save(&origin, &token)
    })
    .await
}

/// Signs out as `canaveral logout` does. A session that the API no longer
/// knows is signed out already.
pub(super) async fn sign_out(
    client: &CanaveralClient,
    store: &SessionStore,
    credentials: Credentials,
) -> Result<(), Wording> {
    let call = client.sign_out().credentials(credentials.clone());
    match call.await {
        Ok(_) => {}
        Err(error) if error.code() == Some(&ErrorCode::Unauthenticated) => {}
        Err(error) => return Err(errors::describe_without_receipt(&error)),
    }
    let store = store.clone();
    // Another program may have signed in again meanwhile: forget only this
    // session.
    blocking(move || store.forget(&credentials).map(|_| ())).await
}

/// Runs file work off the SDK's runtime threads.
pub(super) async fn blocking(
    work: impl FnOnce() -> Result<(), canaveral_sdk::stored::StoreError> + Send + 'static,
) -> Result<(), Wording> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
        .map_err(|error| {
            // No file work here reports a missing session, but word it anyway.
            errors::store(error).unwrap_or_else(|| errors::code(&ErrorCode::Unauthenticated))
        })
}

/// A setup that failed. When its answer was lost the account may exist, and
/// its ID is known.
fn setup_failed(error: &Error, account_id: Id) -> Wording {
    let lost = matches!(
        error,
        Error::Transport(_) | Error::UncertainMutation(_) | Error::Closed { .. }
    ) || error.code() == Some(&ErrorCode::Unavailable);
    if lost {
        errors::setup_uncertain(&account_id.to_string())
    } else {
        errors::describe(error)
    }
}

/// A sign-in answer without a usable session.
fn invalid_answer() -> Error {
    Error::InvalidResponse(InvalidResponseError {
        status: 200,
        retry_after: None,
    })
}
