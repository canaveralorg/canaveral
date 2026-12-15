//! One ephemeral request, reached from the Queue screen: what it asks for,
//! its lease, what holds it back, and the changes it allows: cancel while it
//! waits, and renew or release while it holds a lease.

use std::rc::Rc;

use canaveral_sdk::types::{EphemeralPlacement, EphemeralRequest, EphemeralState, Id};
use gpui_kit::{
    div, AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit,
    model::{specs, text::queue as words},
};

use super::{
    change_dialog::{self, Change, ChangeDialog},
    permanent::{field, Reload},
};

pub struct EphemeralScreen {
    organisation: Id,
    project: Id,
    id: Id,
    session: Entity<Session>,
    request: Entity<Live<EphemeralRequest>>,
    placement: Entity<Live<EphemeralPlacement>>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 3],
}

impl EphemeralScreen {
    pub fn new(organisation: Id, project: Id, id: Id, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let request = live::ephemeral_request(organisation, project, id, cx);
        let placement = live::ephemeral_placement(organisation, project, id, cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&request, |_, _, cx| cx.notify()),
                cx.observe(&placement, |_, _, cx| cx.notify()),
            ],
            organisation,
            project,
            id,
            session,
            request,
            placement,
            dialog: None,
        }
    }

    pub fn request(&self) -> &Entity<Live<EphemeralRequest>> {
        &self.request
    }

    pub fn placement(&self) -> &Entity<Live<EphemeralPlacement>> {
        &self.placement
    }

    /// The dialog that changes the request, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads the request again, what holds it back and the list it is in.
    fn reload(&self) -> Reload {
        let (organisation, project) = (self.organisation, self.project);
        let (request, placement) = (self.request.clone(), self.placement.clone());
        Rc::new(move |cx| {
            request.update(cx, |live, cx| live.reload(cx));
            placement.update(cx, |live, cx| live.reload(cx));
            live::reload_ephemeral_requests(organisation, project, cx);
        })
    }

    fn generation(&self, cx: &Context<Self>) -> Option<u64> {
        Some(self.request.read(cx).state().loaded()?.generation)
    }

    fn open(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that cancels the waiting request.
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.generation(cx) else {
            return;
        };
        let (place, reload) = ((self.organisation, self.project, self.id), self.reload());
        let change = Change::new(
            words::CANCEL_TITLE,
            words::CANCEL_INTRO,
            Vec::new(),
            words::CANCEL,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::cancel_ephemeral(place, generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, window, cx);
    }

    /// Opens the dialog that renews the lease for a lifetime typed in it.
    pub fn renew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.generation(cx) else {
            return;
        };
        let (place, reload) = ((self.organisation, self.project, self.id), self.reload());
        let change = Change::new(
            words::RENEW_TITLE,
            words::RENEW_INTRO,
            vec![field("renew-lifetime", words::LIFETIME, String::new())],
            words::RENEW_SUBMIT,
            Box::new(move |values, cx| {
                let seconds = specs::lifetime(&values.text[0])?;
                let reload = reload.clone();
                api::renew_ephemeral(place, generation, seconds, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, window, cx);
    }

    /// Opens the dialog that releases the lease.
    pub fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.generation(cx) else {
            return;
        };
        let (place, reload) = ((self.organisation, self.project, self.id), self.reload());
        let change = Change::new(
            words::RELEASE_TITLE,
            words::RELEASE_INTRO,
            Vec::new(),
            words::RELEASE_SUBMIT,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::release_ephemeral(place, generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, window, cx);
    }

    /// The changes the request allows as it was read: cancel while it waits,
    /// renew and release while its lease has not ended.
    fn actions(&self, request: &EphemeralRequest, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut actions = Vec::new();
        if request.state == EphemeralState::Waiting {
            actions.push(
                kit::action(
                    "cancel-request",
                    words::CANCEL,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.cancel(window, cx)),
                )
                .into_any_element(),
            );
        }
        if request
            .lease
            .as_ref()
            .is_some_and(|lease| lease.ended_as.is_none())
        {
            actions.push(
                kit::action(
                    "renew",
                    words::RENEW,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.renew(window, cx)),
                )
                .into_any_element(),
            );
            actions.push(
                kit::action(
                    "release",
                    words::RELEASE,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.release(window, cx)),
                )
                .into_any_element(),
            );
        }
        actions
    }
}

impl Render for EphemeralScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let read = self.request.read(cx).state().loaded().cloned();
        let actions = read
            .as_ref()
            .map(|request| self.actions(request, cx))
            .unwrap_or_default();
        let lease = read.as_ref().map(|request| match &request.lease {
            Some(lease) => kit::fields("lease-fields", words::lease(lease), cx).into_any_element(),
            None => {
                kit::paragraphs("no-lease", vec![words::NO_LEASE.into()], cx).into_any_element()
            }
        });
        let request = self.request.clone();
        let details = kit::live(
            "request-data",
            self.request.read(cx).state(),
            kit::LiveText {
                loading: words::REQUEST_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| request.update(cx, |live, cx| live.reload(cx)),
            |request| kit::fields("request-fields", words::details(request), cx).into_any_element(),
            cx,
        );
        let placement = self.placement.clone();
        let explained = kit::live(
            "placement-data",
            self.placement.read(cx).state(),
            kit::LiveText {
                loading: words::PLACEMENT_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| placement.update(cx, |live, cx| live.reload(cx)),
            |placement| {
                kit::paragraphs("placement-text", words::placement(placement), cx)
                    .into_any_element()
            },
            cx,
        );
        let mut content = div().flex().flex_col().gap_6();
        let mut details_part = div().flex().flex_col().gap_3();
        if !actions.is_empty() {
            details_part = details_part.child(kit::row("request-actions", actions));
        }
        content = content.child(kit::section(
            "details",
            words::DETAILS_SECTION,
            details_part.child(details),
            cx,
        ));
        content = content.child(kit::section(
            "placement",
            words::PLACEMENT_SECTION,
            explained,
            cx,
        ));
        if let Some(lease) = lease {
            content = content.child(kit::section("lease", words::LEASE_SECTION, lease, cx));
        }
        content.into_any_element()
    }
}
