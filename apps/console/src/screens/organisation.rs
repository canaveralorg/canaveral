//! One organisation, reached from the list. Its members, invitations and
//! audit come later.

use canaveral_sdk::types::{Id, Organisation};
use gpui_kit::{Context, Entity, IntoElement, Render, Subscription, Window};

use crate::{
    api::{live, Live, Session},
    kit,
    model::{format, text, text::organisations as words},
};

pub struct OrganisationScreen {
    session: Entity<Session>,
    organisation: Entity<Live<Organisation>>,
    _observing: [Subscription; 2],
}

impl OrganisationScreen {
    pub fn new(id: Id, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisation = live::organisation(id, cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&organisation, |_, _, cx| cx.notify()),
            ],
            session,
            organisation,
        }
    }

    pub fn organisation(&self) -> &Entity<Live<Organisation>> {
        &self.organisation
    }
}

impl Render for OrganisationScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let organisation = self.organisation.clone();
        let details = kit::live(
            "organisation-data",
            self.organisation.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| organisation.update(cx, |live, cx| live.reload(cx)),
            |organisation| {
                kit::fields(
                    "organisation-fields",
                    vec![
                        (text::NAME, organisation.name.clone()),
                        (words::STATE, words::state(&organisation.state).into()),
                        (
                            words::OWNER_SETUP,
                            words::owner_setup(&organisation.owner_setup).into(),
                        ),
                        (words::MEMBERS, organisation.member_count.to_string()),
                        (words::PROJECTS, organisation.project_count.to_string()),
                        (text::CREATED, format::date(organisation.created_at)),
                        (words::ORGANISATION_ID, organisation.id.to_string()),
                    ],
                    cx,
                )
                .into_any_element()
            },
            cx,
        );
        kit::section("organisation", words::DETAILS_SECTION, details, cx).into_any_element()
    }
}
