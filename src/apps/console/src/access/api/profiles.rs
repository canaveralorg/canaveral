//! The profiles on the Connection screen: listing, choosing, adding and
//! removing them. They are the profiles of the command line tool. The choice of
//! a profile lasts for this run of the Console; it keeps no preference file.

use std::path::Path;

use canaveral_sdk::{
    stored::{read_ca_certificate, Profile, ProfileName, ProfileStore, StoreError},
    ApiOrigin, CanaveralClient, ClientOptions, ConfigError, Credentials, Url,
};
use gpui_kit::Context;

use super::{client_options, sign_in, Clients, Session};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        session::{self as model, Attempt, ProfileRow},
    },
};

/// The saved profiles, by name, with whether each holds a session for its
/// address. A profile that cannot be read is left out.
pub(super) fn rows(profiles: &ProfileStore, current: Option<&ProfileName>) -> Vec<ProfileRow> {
    let mut rows: Vec<_> = profiles
        .list()
        .unwrap_or_default()
        .into_iter()
        .map(|profile| ProfileRow {
            signed_in: profiles
                .session(&profile.name)
                .load(&profile.origin)
                .is_ok(),
            current: Some(&profile.name) == current,
            name: profile.name.as_str().to_owned(),
            address: profile.origin.to_string(),
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

impl Session {
    /// Switches to the saved profile `name`: its address, certificate
    /// authority and session. Does nothing while something is being sent.
    pub fn choose_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.attempt.is_sending() {
            return;
        }
        let (Some(profiles), Ok(name)) = (self.profiles.clone(), ProfileName::new(name)) else {
            return;
        };
        self.switch(&profiles, &name, cx);
    }

    fn switch(&mut self, profiles: &ProfileStore, name: &ProfileName, cx: &mut Context<Self>) {
        self.connection = self.connection.switch_to(profiles, name);
        self.attempt = Attempt::Idle;
        self.new_account = None;
        self.connect(cx);
    }

    /// Saves a new profile without a session, then switches to it so that the
    /// person can sign in. `ca_certificate` is the path of the certificate
    /// authority, which an https address needs.
    pub fn add_profile(
        &mut self,
        name: String,
        address: String,
        ca_certificate: String,
        cx: &mut Context<Self>,
    ) {
        let Some(profiles) = self.profiles.clone() else {
            return;
        };
        if self.attempt.is_sending() {
            return;
        }
        self.attempt = Attempt::Sending;
        cx.notify();
        let saving = profiles.clone();
        let saved = bridge::run_blocking(cx, move || {
            let profile = new_profile(&saving, &name, &address, &ca_certificate)?;
            saving.save(&profile).map_err(store_wording)?;
            Ok(profile.name)
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let saved: Result<ProfileName, Wording> = saved.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match saved {
                    Ok(name) => this.switch(&profiles, &name, cx),
                    Err(wording) => {
                        this.attempt = Attempt::Failed(wording);
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Removes a saved profile, as `canaveral logout` and then the removal of
    /// the profile would: a session it holds is signed out first. Removing the
    /// profile in use switches to `default`.
    pub fn remove_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        let (Some(profiles), Ok(name)) = (self.profiles.clone(), ProfileName::new(name)) else {
            return;
        };
        if self.attempt.is_sending() {
            return;
        }
        let current = self.profile.as_ref() == Some(&name);
        if current && self.state == model::Session::Connecting {
            self.attempt = Attempt::Failed(errors::PROFILE_BUSY);
            cx.notify();
            return;
        }
        self.attempt = Attempt::Sending;
        cx.notify();
        let clients = self.connection.clients.clone();
        // The session in use is signed out with the client that uses it.
        let in_use = current
            .then(|| self.client.clone().zip(self.credentials.clone()))
            .flatten();
        let removing = (profiles.clone(), name.clone());
        let removed = bridge::run(cx, async move {
            let (profiles, name) = removing;
            remove(&clients, &profiles, &name, in_use).await
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let removed = removed.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match removed {
                    Ok(()) if current => {
                        let default = ProfileName::default_profile();
                        this.switch(&profiles, &default, cx);
                    }
                    Ok(()) => {
                        this.attempt = Attempt::Idle;
                        this.refresh_profiles(cx);
                    }
                    Err(wording) => {
                        this.attempt = Attempt::Failed(wording);
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Reads the list of profiles again, without connecting again.
    fn refresh_profiles(&mut self, cx: &mut Context<Self>) {
        let Some(profiles) = self.profiles.clone() else {
            return;
        };
        let current = self.profile.clone();
        let rows = bridge::run_blocking(cx, move || rows(&profiles, current.as_ref()));
        cx.spawn(async move |this, cx| {
            let rows = rows.await;
            let _ = this.update(cx, |this, cx| {
                this.rows = rows;
                cx.notify();
            });
        })
        .detach();
    }
}

/// A new profile, checked as the command line tool checks its settings.
fn new_profile(
    profiles: &ProfileStore,
    name: &str,
    address: &str,
    ca_certificate: &str,
) -> Result<Profile, Wording> {
    let name = ProfileName::new(name.trim()).map_err(store_wording)?;
    if profiles.get(&name).map_err(store_wording)?.is_some() {
        return Err(errors::PROFILE_EXISTS);
    }
    let invalid = || errors::config(ConfigError::InvalidOrigin);
    let url: Url = address.trim().parse().map_err(|_| invalid())?;
    let origin = ApiOrigin::new(url).map_err(errors::config)?;
    let ca_certificate = if origin.is_https() {
        let path = ca_certificate.trim();
        if path.is_empty() {
            return Err(errors::PROFILE_CA_REQUIRED);
        }
        let pem =
            read_ca_certificate(Path::new(path)).map_err(|_| errors::PROFILE_CA_UNREADABLE)?;
        // Building a client checks the certificate; it sends nothing.
        let mut options = ClientOptions::new(origin.clone(), Credentials::anonymous());
        options.ca_certificate = Some(pem.clone());
        CanaveralClient::new(options).map_err(|error| match error {
            // The TLS library refuses some broken certificates only when
            // the client is built.
            ConfigError::InvalidCaCertificate | ConfigError::Unavailable => {
                errors::PROFILE_CA_INVALID
            }
            error => errors::config(error),
        })?;
        Some(pem)
    } else {
        None
    };
    Ok(Profile {
        name,
        origin,
        account: None,
        ca_certificate,
    })
}

/// Signs out the profile's session, if it has one, then deletes the profile.
/// `in_use` is the client and session of the profile in use.
async fn remove(
    clients: &Clients,
    profiles: &ProfileStore,
    name: &ProfileName,
    in_use: Option<(CanaveralClient, Credentials)>,
) -> Result<(), Wording> {
    let reading = (profiles.clone(), name.clone());
    let saved = tokio::task::spawn_blocking(move || {
        let (profiles, name) = reading;
        let profile = profiles.get(&name)?;
        Ok::<_, StoreError>(profile.map(|profile| {
            let credentials = profiles.session(&name).load(&profile.origin).ok();
            (profile, credentials)
        }))
    })
    .await
    .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
    .map_err(store_wording)?;
    let session = match (in_use, saved) {
        (Some(in_use), _) => Some(in_use),
        (None, Some((profile, Some(credentials)))) => {
            let mut options = client_options(profile.origin, credentials.clone());
            options.ca_certificate = profile.ca_certificate;
            let client = clients(options).map_err(errors::config)?;
            Some((client, credentials))
        }
        (None, _) => None,
    };
    if let Some((client, credentials)) = session {
        sign_in::sign_out(&client, &profiles.session(name), credentials).await?;
    }
    let (profiles, name) = (profiles.clone(), name.clone());
    sign_in::blocking(move || profiles.remove(&name).map(|_| ())).await
}

fn store_wording(error: StoreError) -> Wording {
    // Only reading a session reports that there is none, which this does not.
    errors::store(error)
        .or_else(|| errors::store(StoreError::UnreadableProfile))
        .expect("worded")
}
