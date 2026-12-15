//! The Organisations screens, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{
        errors, live::LiveState, route::Route, session as model, text::organisations as words,
    },
    screens::change_dialog::Stage,
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id, ErrorCode};
use common::{
    click, dialog_open, open, operations, organisations_state, retype, settle, spoken, state,
    visit, Fixture, ADA, LAB,
};
use gpui_kit::{
    test::{TestQueryExt as _, TestWindowExt as _},
    AnyWindowHandle, AppContext as _, Entity, Role, TestAppContext,
};
use serde_json::json;

async fn on_organisations(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    (window, shell)
}

fn route(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Route {
    cx.update(|cx| shell.read(cx).route())
}

/// Whether the navigation marks `route` as the current screen.
fn highlighted(cx: &mut TestAppContext, window: AnyWindowHandle, route: Route) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .find_all_by_role(Role::TreeItem)
            .into_iter()
            .find(|row| row.label() == Some(route.title()))
            .unwrap()
            .selected()
            == Some(true)
    })
    .unwrap()
}

#[gpui_kit::test]
async fn the_organisations_are_listed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_organisations(cx, &fixture).await;
    let tree = spoken(cx, window);
    for expected in [
        "Example Lab, Active, 3 members, 2 projects",
        "Example Works, Active, 9 members, 4 projects",
        &words::open("Example Lab"),
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // Only an operator may create one.
    assert!(!tree.contains(words::NEW), "{tree}");
}

#[gpui_kit::test]
async fn an_empty_list_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    let (window, _) = on_organisations(cx, &fixture).await;
    assert_eq!(organisations_state(cx), LiveState::Empty);
    assert!(spoken(cx, window).contains(words::EMPTY));
}

#[gpui_kit::test]
async fn a_refused_list_says_why(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture
        .api
        .reply("listOrganisations", FakeResponse::problem(403, "forbidden"));
    let (window, _) = on_organisations(cx, &fixture).await;
    let wording = errors::code(&ErrorCode::Forbidden);
    assert_eq!(organisations_state(cx), LiveState::Failed(wording.clone()));
    assert!(spoken(cx, window).contains(wording.what.as_ref()));
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
}

#[gpui_kit::test]
async fn an_operator_creates_an_organisation(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let (window, shell) = on_organisations(cx, &fixture).await;
    click(cx, window, "new-organisation");
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().organisations().unwrap().read(cx);
        screen.dialog().expect("the dialog is open")
    });
    let fields = cx.update(|cx| dialog.read(cx).fields().to_vec());
    retype(cx, window, &fields[0], "Example Studio");
    retype(cx, window, &fields[1], "ada");
    click(cx, window, "submit");
    // An account ID that is not one is refused before anything is sent.
    assert_eq!(
        cx.update(|cx| dialog.read(cx).stage().clone()),
        Stage::Editing(Some(errors::FIRST_OWNER_INVALID))
    );
    assert!(!operations(&fixture).contains(&"createOrganisation".to_owned()));

    retype(cx, window, &fields[1], ADA);
    let studio = json!({
        "id": "7e000000-0000-4000-8000-000000000003", "name": "Example Studio",
        "state": "active", "createdAt": 1, "version": 1, "ownerSetup": "complete",
        "memberCount": 1, "projectCount": 0,
    });
    fixture
        .api
        .reply("createOrganisation", FakeResponse::new(201, studio.clone()));
    let mut organisations = common::organisations();
    organisations["items"].as_array_mut().unwrap().push(studio);
    fixture
        .api
        .reply("listOrganisations", FakeResponse::new(200, organisations));
    click(cx, window, "submit");

    let requests = fixture.api.requests();
    let create = requests
        .iter()
        .find(|request| request.operation == "createOrganisation")
        .unwrap();
    assert_eq!(
        create.body,
        json!({ "firstOwnerId": ADA, "name": "Example Studio" })
    );
    assert!(create.operation_id.is_some());
    // A new organisation ID for each organisation.
    let id: Id = create.path.rsplit('/').next().unwrap().parse().unwrap();
    assert_ne!(id.to_string(), LAB);
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Example Studio, Active, 1 member, 0 projects"));
}

#[gpui_kit::test]
async fn an_organisation_opens_and_back_and_forward_work(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_organisations(cx, &fixture).await;
    fixture.api.reply(
        "getOrganisation",
        FakeResponse::new(200, common::organisation()),
    );
    // Ada Example owns Example Lab, so its screen reads its members too.
    fixture.answer_owner_reads();
    click(cx, window, format!("open-{LAB}"));
    let lab = Route::Organisation(LAB.parse().unwrap());
    assert_eq!(route(cx, &shell), lab);
    common::visit(cx, window, &shell, lab);
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Organisation""#,
        "Example Lab",
        "Set up",
        words::MEMBERS,
        "15 December 2025",
        LAB,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // The list stays highlighted in the navigation.
    assert!(highlighted(cx, window, Route::Organisations));

    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_back(window, cx));
    })
    .unwrap();
    assert_eq!(route(cx, &shell), Route::Organisations);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_forward(window, cx));
    })
    .unwrap();
    assert_eq!(route(cx, &shell), lab);
    settle(cx);
    // The screen is kept, so it does not read again.
    let reads = operations(&fixture)
        .iter()
        .filter(|operation| *operation == "getOrganisation")
        .count();
    assert_eq!(reads, 1);
}

#[gpui_kit::test]
async fn a_missing_organisation_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_organisations(cx, &fixture).await;
    fixture
        .api
        .reply("getOrganisation", FakeResponse::problem(404, "not_found"));
    visit(
        cx,
        window,
        &shell,
        Route::Organisation(LAB.parse().unwrap()),
    );
    let wording = errors::code(&ErrorCode::NotFound);
    assert!(spoken(cx, window).contains(wording.what.as_ref()));
}

#[gpui_kit::test]
async fn an_organisation_left_for_another_reads_nothing_more(cx: &mut TestAppContext) {
    let works = "7e000000-0000-4000-8000-000000000002";
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_organisations(cx, &fixture).await;
    fixture.api.reply(
        "getOrganisation",
        FakeResponse::new(200, common::organisation()),
    );
    // Ada Example owns Example Lab, so its screen reads its members too.
    fixture.answer_owner_reads();
    visit(
        cx,
        window,
        &shell,
        Route::Organisation(LAB.parse().unwrap()),
    );
    let mut other = common::organisation();
    other["id"] = json!(works);
    other["name"] = json!("Example Works");
    fixture
        .api
        .reply("getOrganisation", FakeResponse::new(200, other.clone()));
    visit(
        cx,
        window,
        &shell,
        Route::Organisation(works.parse().unwrap()),
    );
    assert!(spoken(cx, window).contains("Example Works"));
    let lab_kept = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .organisation(LAB.parse().unwrap())
            .is_some()
    });
    assert!(!lab_kept, "the organisation left is kept");

    // A new sign-in reads only the organisation on screen again.
    fixture.answer_me();
    fixture
        .api
        .reply("getOrganisation", FakeResponse::new(200, other));
    cx.update(|cx| {
        canaveral_console::api::Session::global(cx).update(cx, |session, cx| session.connect(cx))
    });
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    let reads = operations(&fixture)
        .iter()
        .filter(|operation| *operation == "getOrganisation")
        .count();
    assert_eq!(reads, 3, "{:?}", operations(&fixture));
}
