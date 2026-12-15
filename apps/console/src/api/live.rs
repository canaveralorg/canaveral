//! Data that a screen reads from the API, as a GPUI entity.
//!
//! A [`Live`] reads when someone signs in, clears when they sign out or switch
//! profiles, and reads again when the person chooses Try again. It never tries
//! again by itself. A newer read replaces an older one: dropping the older
//! task aborts its request (see [`crate::bridge`]). It does not follow changes
//! yet; the screens read once.

use std::{future::Future, pin::Pin, sync::Arc};

use canaveral_sdk::{
    collect_pages,
    types::{Id, Installation, InstallationDiagnostics, Organisation, OrganisationListItem},
    Call, CanaveralClient, Error, InvalidResponseError, ListOptions,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use serde_json::Value;

use super::Session;
use crate::{
    bridge,
    model::{errors, live::LiveState},
};

type Answer<T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send>>;
type Read<T> = Arc<dyn Fn(&CanaveralClient) -> Answer<T> + Send + Sync>;

/// One piece of data that a screen shows, and where its read stands.
pub struct Live<T> {
    session: Entity<Session>,
    read: Read<T>,
    is_empty: fn(&T) -> bool,
    state: LiveState<T>,
    /// The sign-in that the state belongs to. See [`Session::epoch`].
    epoch: Option<u64>,
    /// The read on its way. Dropping it aborts the request.
    reading: Option<Task<()>>,
    _session: Subscription,
}

impl<T: Send + 'static> Live<T> {
    /// Reads with `read` whenever someone signs in. `is_empty` says when an
    /// answer has nothing to show.
    fn new(read: Read<T>, is_empty: fn(&T) -> bool, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| this.session_changed(cx));
        let mut this = Self {
            session,
            read,
            is_empty,
            state: LiveState::SignedOut,
            epoch: None,
            reading: None,
            _session: observing,
        };
        this.session_changed(cx);
        this
    }

    /// One call, whose answer is the data.
    fn call<R: Send + 'static>(
        call: impl Fn(&CanaveralClient) -> Call<R> + Send + Sync + 'static,
        decode: fn(Value) -> Option<T>,
        is_empty: fn(&T) -> bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let read: Read<T> = Arc::new(move |client| {
            let call = call(client);
            Box::pin(async move {
                let response = call.await?;
                let status = response.status;
                decode(response.data).ok_or_else(|| invalid(status))
            })
        });
        Self::new(read, is_empty, cx)
    }

    pub fn state(&self) -> &LiveState<T> {
        &self.state
    }

    /// Reads again, for Try again or after a change. Nothing happens while
    /// nobody is signed in.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.epoch.is_some() {
            self.read(cx);
        }
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let epoch = self.session.read(cx).epoch();
        if epoch == self.epoch {
            return;
        }
        self.epoch = epoch;
        if epoch.is_some() {
            self.read(cx);
        } else {
            self.reading = None;
            self.state = LiveState::SignedOut;
            cx.notify();
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.session.read(cx).client.clone() else {
            return;
        };
        let answer = bridge::run(cx, (self.read)(&client));
        let session = self.session.clone();
        self.state = LiveState::Loading;
        // Replaces, and so aborts, a read that is still on its way.
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                let answer = answer.map_err(|error| {
                    // An expired session ends everywhere.
                    session.update(cx, |session, cx| session.report(&error, cx));
                    errors::describe(&error)
                });
                this.state = LiveState::answered(answer, this.is_empty);
                cx.notify();
            });
        }));
        cx.notify();
    }
}

/// An answer that does not match the contract.
fn invalid(status: u16) -> Error {
    Error::InvalidResponse(InvalidResponseError {
        status,
        retry_after: None,
    })
}

/// Every page of a list, read with `page` for a cursor. The data is the items
/// in order; an empty list is [`LiveState::Empty`].
fn pages<T: Send + 'static, R: 'static>(
    page: impl Fn(&CanaveralClient, Option<String>) -> Call<R> + Send + Sync + 'static,
    decode: fn(Value) -> Option<T>,
    cx: &mut Context<Live<Vec<T>>>,
) -> Live<Vec<T>> {
    let page = Arc::new(page);
    let read: Read<Vec<T>> = Arc::new(move |client| {
        let client = client.clone();
        let page = page.clone();
        Box::pin(async move {
            let collected = collect_pages(move |cursor| page(&client, cursor)).await?;
            collected
                .items
                .into_iter()
                .map(|item| decode(item).ok_or_else(|| invalid(200)))
                .collect()
        })
    });
    Live::new(read, Vec::is_empty, cx)
}

/// The organisations that the account can see, shared by every screen that
/// lists them, so a change reloads them once.
struct Organisations(Entity<Live<Vec<OrganisationListItem>>>);

impl Global for Organisations {}

/// The organisations the account can see: `listOrganisations`, every page.
/// The first call creates it; later calls share it.
pub fn organisations(cx: &mut App) -> Entity<Live<Vec<OrganisationListItem>>> {
    if let Some(Organisations(live)) = cx.try_global::<Organisations>() {
        return live.clone();
    }
    let live = cx.new(|cx| {
        pages(
            |client, cursor| {
                client.list_organisations(ListOptions {
                    cursor,
                    limit: None,
                })
            },
            |item| serde_json::from_value::<OrganisationListItem>(item).ok(),
            cx,
        )
    });
    cx.set_global(Organisations(live.clone()));
    live
}

/// Reads the shared organisations again, if a screen has read them.
pub(super) fn reload_organisations(cx: &mut App) {
    if let Some(Organisations(live)) = cx.try_global::<Organisations>() {
        live.clone().update(cx, |live, cx| live.reload(cx));
    }
}

/// The installation: `getInstallation`.
pub fn installation(cx: &mut App) -> Entity<Live<Installation>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_installation(),
            |value| serde_json::from_value::<Installation>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// What the control node that answers says about itself:
/// `getInstallationDiagnostics`.
pub fn diagnostics(cx: &mut App) -> Entity<Live<InstallationDiagnostics>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_installation_diagnostics(),
            |value| serde_json::from_value::<InstallationDiagnostics>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// One organisation: `getOrganisation`.
pub fn organisation(id: Id, cx: &mut App) -> Entity<Live<Organisation>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_organisation(id),
            |value| serde_json::from_value::<Organisation>(value).ok(),
            |_| false,
            cx,
        )
    })
}
