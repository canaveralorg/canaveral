//! The Databases screen: a project's managed databases, a new one, and the
//! service each is connected to, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{errors, live::LiveState, route::Route, text::databases as words},
    screens::change_dialog::{ChangeDialog, Stage},
    shell::Shell,
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    ErrorCode,
};
use common::{
    click, dialog_open, open, operations, retype, settle, spoken, visit, Fixture, CACHE, LAB,
    ORDERS, PROJECT, SERVICE, WORKER,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
};
use serde_json::{json, Value};

/// Ada Example, signed in, on the Databases screen of Example Website, which
/// reads what `answer` queues.
async fn on_databases(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    answer: impl FnOnce(&Fixture),
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    answer(fixture);
    visit(cx, window, &shell, Route::Databases);
    (window, shell)
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    cx.update(|cx| {
        let screen = shell.read(cx).screens().databases().unwrap().read(cx);
        screen.dialog().expect("a dialog is open")
    })
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn requests(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation == operation)
        .collect()
}

fn last(fixture: &Fixture, operation: &str) -> FakeRequest {
    requests(fixture, operation)
        .pop()
        .unwrap_or_else(|| panic!("no {operation}"))
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|sent| *sent == operation)
        .count()
}

fn refused(code: ErrorCode) -> Stage {
    Stage::Editing(Some(errors::code(&code)))
}

/// Whether the control with this id is disabled.
fn disabled(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> Option<bool> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.find(id.to_owned()).disabled()
    })
    .unwrap()
}

/// What a change of a database reads again: the list, once.
fn answer_reload(fixture: &Fixture, databases: Value) {
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, databases));
}

#[gpui_kit::test]
async fn the_databases_of_a_project_are_listed_with_their_service_by_name(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    for operation in ["listDatabases", "listServices"] {
        let list = last(&fixture, operation);
        assert!(
            list.path.contains(LAB) && list.path.contains(PROJECT),
            "{operation}: {}",
            list.path
        );
    }
    let tree = spoken(cx, window);
    for expected in [
        "orders, PostgreSQL, Connected to Example API",
        "cache, SQLite, Not connected",
        words::INTENT,
        words::INTENT_THEN,
        words::NEW,
        words::REFRESH_NAME,
        "Change service orders",
        "Disconnect orders",
        "Connect cache",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // A database that is not connected has nothing to disconnect.
    assert!(!tree.contains("Disconnect cache"), "{tree}");
    // Nothing claims that a database runs or is healthy.
    for claim in ["Running", "Healthy", "Ready", "password"] {
        assert!(!tree.contains(claim), "claims {claim}: {tree}");
    }
}

#[gpui_kit::test]
async fn same_named_services_on_different_pages_include_their_ids(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        fixture.answer_projects();
        fixture.api.reply(
            "listDatabases",
            FakeResponse::new(
                200,
                json!({ "items": [common::orders()], "nextCursor": "d2", "watchCursor": null }),
            ),
        );
        fixture.api.reply(
            "listDatabases",
            FakeResponse::new(
                200,
                json!({ "items": [common::cache()], "nextCursor": null, "watchCursor": "d3" }),
            ),
        );
        fixture.api.reply(
            "listServices",
            FakeResponse::new(
                200,
                json!({ "items": [common::service(WORKER, "Example API")],
                        "nextCursor": "s2", "watchCursor": null }),
            ),
        );
        fixture.api.reply(
            "listServices",
            FakeResponse::new(
                200,
                json!({ "items": [common::service(SERVICE, "Example API")],
                        "nextCursor": null, "watchCursor": null }),
            ),
        );
    })
    .await;
    for (operation, cursor) in [("listDatabases", "d2"), ("listServices", "s2")] {
        let pages = requests(&fixture, operation);
        assert_eq!(pages.len(), 2, "{operation}");
        assert!(
            !pages[0].query.iter().any(|(name, _)| name == "cursor"),
            "{operation}: {:?}",
            pages[0].query
        );
        assert!(
            pages[1]
                .query
                .contains(&("cursor".to_owned(), cursor.to_owned())),
            "{operation}: {:?}",
            pages[1].query
        );
    }
    let tree = spoken(cx, window);
    // A name collision is visible only after reading both pages.
    assert!(
        tree.contains(&format!(
            "orders, PostgreSQL, Connected to Example API ({SERVICE})"
        )),
        "{tree}"
    );
    assert!(tree.contains("cache, SQLite"), "{tree}");
    click(cx, window, format!("connect-{ORDERS}"));
    let picker = spoken(cx, window);
    for id in [SERVICE, WORKER] {
        assert!(picker.contains(&format!("Example API ({id})")), "{picker}");
    }
}

#[gpui_kit::test]
async fn loading_empty_and_failed_reads_say_so_and_refresh_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    let databases = fixture.api.reply_later("listDatabases");
    fixture.api.reply(
        "listServices",
        FakeResponse::problem(403, "permission_denied"),
    );
    // The databases' answer is held back, so the screen is drawn without
    // waiting for every read to settle.
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Databases, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    for _ in 0..200 {
        cx.run_until_parked();
        if count(&fixture, "listServices") == 1 && count(&fixture, "listDatabases") == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Wait for the services' refusal, which is answered at once.
    for _ in 0..200 {
        cx.run_until_parked();
        let failed = cx.update(|cx| {
            let screen = shell.read(cx).screens().databases().unwrap().read(cx);
            matches!(
                screen.services().unwrap().read(cx).state(),
                LiveState::Failed(_)
            )
        });
        if failed {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let tree = spoken(cx, window);
    assert!(tree.contains(words::LOADING), "{tree}");
    // A refused read of the services is worded, with Try again, and nothing
    // can be connected without them.
    let denied = errors::code(&ErrorCode::PermissionDenied);
    assert!(tree.contains(denied.what.as_ref()), "{tree}");

    databases.send(FakeResponse::new(
        200,
        json!({ "items": [common::cache()], "nextCursor": null, "watchCursor": null }),
    ));
    settle(cx);
    assert_eq!(
        disabled(cx, window, &format!("connect-{CACHE}")),
        Some(true)
    );

    // Refresh reads both again; the project now has no database, and its
    // services can be read.
    fixture.api.reply(
        "listDatabases",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    fixture
        .api
        .reply("listServices", FakeResponse::new(200, common::services()));
    click(cx, window, "refresh-databases");
    assert_eq!(count(&fixture, "listDatabases"), 2);
    assert_eq!(count(&fixture, "listServices"), 2);
    let tree = spoken(cx, window);
    for expected in [words::EMPTY, words::EMPTY_THEN] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    let state = cx.update(|cx| {
        let screen = shell.read(cx).screens().databases().unwrap().read(cx);
        screen.services().unwrap().read(cx).state().clone()
    });
    assert!(matches!(state, LiveState::Loaded(ref services) if services.len() == 2));

    // A project with only deleting services has no eligible choice.
    let mut retiring = common::service(WORKER, "Retiring");
    retiring["state"] = json!("deleting");
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, common::databases()));
    fixture.api.reply(
        "listServices",
        FakeResponse::new(
            200,
            json!({
                "items": [retiring], "nextCursor": null, "watchCursor": null
            }),
        ),
    );
    click(cx, window, "refresh-databases");
    assert!(spoken(cx, window).contains(words::NO_SERVICE));
    assert_eq!(
        disabled(cx, window, &format!("connect-{CACHE}")),
        Some(true)
    );

    // A project without services says so.
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, common::databases()));
    fixture.api.reply(
        "listServices",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    click(cx, window, "refresh-databases");
    assert!(spoken(cx, window).contains(words::NO_SERVICE));
    assert_eq!(
        disabled(cx, window, &format!("connect-{CACHE}")),
        Some(true)
    );
    // Disconnecting needs no service list.
    assert_ne!(
        disabled(cx, window, &format!("disconnect-{ORDERS}")),
        Some(true)
    );
}

#[gpui_kit::test]
async fn a_failed_read_of_the_databases_is_worded_and_tried_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        fixture.answer_projects();
        fixture.api.reply(
            "listDatabases",
            FakeResponse::problem(403, "permission_denied"),
        );
        fixture
            .api
            .reply("listServices", FakeResponse::new(200, common::services()));
    })
    .await;
    let denied = errors::code(&ErrorCode::PermissionDenied);
    let tree = spoken(cx, window);
    assert!(tree.contains(denied.what.as_ref()), "{tree}");
    assert!(!tree.contains(words::NEW_INTRO), "{tree}");
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, common::databases()));
    click(cx, window, "reload");
    assert!(spoken(cx, window).contains("orders, PostgreSQL"));
}

#[gpui_kit::test]
async fn a_database_is_created_from_the_form(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    click(cx, window, "new-database");
    let new = dialog(cx, &shell);
    // Before anything is created, the dialog says what cannot be undone yet.
    let tree = spoken(cx, window);
    for expected in [words::NEW_INTRO, "A database cannot be deleted yet"] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    let name = cx.update(|cx| new.read(cx).fields()[0].clone());

    // A name that is not a DNS label is refused before anything is sent.
    retype(cx, window, &name, "Orders DB");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &new),
        Stage::Editing(Some(errors::DATABASE_NAME_INVALID))
    );
    assert_eq!(count(&fixture, "createDatabase"), 0);

    retype(cx, window, &name, "sessions");
    click(cx, window, "engine-sqlite");
    fixture.api.reply(
        "createDatabase",
        FakeResponse::problem(403, "permission_denied"),
    );
    click(cx, window, "submit");
    let sent = last(&fixture, "createDatabase");
    assert_eq!(sent.body, json!({ "name": "sessions", "engine": "sqlite" }));
    assert!(sent.path.contains(LAB) && sent.path.contains(PROJECT));
    assert!(sent.operation_id.is_some());
    // A viewer's refusal is worded in the dialog, which stays open.
    assert_eq!(stage(cx, &new), refused(ErrorCode::PermissionDenied));
    assert!(dialog_open(cx, window));

    let created = common::managed_database(
        "3d000000-0000-4000-8000-000000000003",
        "sessions",
        "sqlite",
        None,
    );
    fixture
        .api
        .reply("createDatabase", FakeResponse::new(201, created.clone()));
    answer_reload(
        &fixture,
        json!({ "items": [common::orders(), common::cache(), created],
                "nextCursor": null, "watchCursor": null }),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "listDatabases"), 2);
    assert!(spoken(cx, window).contains("sessions, SQLite, Not connected"));
}

#[gpui_kit::test]
async fn a_database_is_connected_to_a_chosen_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    click(cx, window, format!("connect-{CACHE}"));
    let _connect = dialog(cx, &shell);
    let tree = spoken(cx, window);
    for expected in [words::CONNECT_INTRO, "Example API", "Example Worker"] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    click(cx, window, format!("service-{WORKER}"));
    let mut connected = common::cache();
    connected["serviceId"] = json!(WORKER);
    connected["version"] = json!(5);
    fixture
        .api
        .reply("bindDatabase", FakeResponse::new(200, connected.clone()));
    answer_reload(
        &fixture,
        json!({ "items": [common::orders(), connected], "nextCursor": null,
                "watchCursor": null }),
    );
    click(cx, window, "submit");
    let sent = last(&fixture, "bindDatabase");
    assert!(
        sent.path.ends_with(&format!("/databases/{CACHE}")),
        "{}",
        sent.path
    );
    assert_eq!(sent.body, json!({ "serviceId": WORKER }));
    assert_eq!(sent.expected_version, Some(4));
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(
        tree.contains("cache, SQLite, Connected to Example Worker"),
        "{tree}"
    );
    assert!(tree.contains("Disconnect cache"), "{tree}");
}

#[gpui_kit::test]
async fn a_binding_conflict_requires_reopening_on_the_refreshed_version(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    click(cx, window, format!("connect-{ORDERS}"));
    let change = dialog(cx, &shell);
    // The service it is connected to is chosen first; sending it again
    // changes nothing.
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &change),
        Stage::Editing(Some(errors::ALREADY_CONNECTED))
    );
    assert_eq!(count(&fixture, "bindDatabase"), 0);

    // Someone changed the database meanwhile: the dialog says so and the
    // list is read again.
    click(cx, window, format!("service-{WORKER}"));
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::problem(412, "version_conflict"),
    );
    let mut latest = common::databases();
    latest["items"][0]["version"] = json!(5);
    answer_reload(&fixture, latest.clone());
    click(cx, window, "submit");
    assert_eq!(stage(cx, &change), Stage::Stale);
    assert_eq!(count(&fixture, "listDatabases"), 2);
    assert!(spoken(cx, window).contains(errors::REOPEN_CHANGED.then.as_ref()));
    assert_eq!(disabled(cx, window, "submit"), Some(true));
    assert_eq!(count(&fixture, "bindDatabase"), 1);
    click(cx, window, "cancel");

    // Reopening takes the current version. A second conflict must block
    // resubmission of Disconnect in exactly the same way.
    click(cx, window, format!("disconnect-{ORDERS}"));
    let disconnect = dialog(cx, &shell);
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::problem(412, "version_conflict"),
    );
    answer_reload(&fixture, latest);
    click(cx, window, "submit");
    assert_eq!(last(&fixture, "bindDatabase").expected_version, Some(5));
    assert_eq!(stage(cx, &disconnect), Stage::Stale);
    assert_eq!(disabled(cx, window, "submit"), Some(true));
}

#[gpui_kit::test]
async fn a_database_is_disconnected_with_an_explicit_null(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    click(cx, window, format!("disconnect-{ORDERS}"));
    let disconnect = dialog(cx, &shell);
    assert!(spoken(cx, window).contains(words::DISCONNECT_INTRO));
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::problem(403, "permission_denied"),
    );
    click(cx, window, "submit");
    assert_eq!(stage(cx, &disconnect), refused(ErrorCode::PermissionDenied));
    let mut disconnected = common::orders();
    disconnected["serviceId"] = Value::Null;
    disconnected["version"] = json!(5);
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::new(200, json!({ "version": 5 })),
    );
    answer_reload(
        &fixture,
        json!({ "items": [disconnected, common::cache()], "nextCursor": null,
                "watchCursor": null }),
    );
    click(cx, window, "submit");
    let sent = last(&fixture, "bindDatabase");
    assert!(
        sent.path.ends_with(&format!("/databases/{ORDERS}")),
        "{}",
        sent.path
    );
    // Disconnecting sends the field, as null.
    assert_eq!(sent.body, json!({ "serviceId": null }));
    assert!(sent.body.as_object().unwrap().contains_key("serviceId"));
    assert_eq!(sent.expected_version, Some(4));
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("orders, PostgreSQL, Not connected"), "{tree}");
    assert!(!tree.contains("Disconnect orders"), "{tree}");
}
