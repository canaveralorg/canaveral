//! The Projects screens and who has access to a project, against a fake API
//! with made-up data.

mod common;

use canaveral_console::{
    model::{errors, live::LiveState, route::Route, text::projects as words},
    screens::{change_dialog::Stage, project::ProjectScreen},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id};
use common::{
    click, dialog_open, open, operations, retype, settle, spoken, visit, Fixture, ADA,
    GRACE_IN_PROJECT, LAB, LIN, PROJECT,
};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
use serde_json::{json, Value};

const WORKS: &str = "7e000000-0000-4000-8000-000000000002";
const ADA_IN_PROJECT: &str = "8c000000-0000-4000-8000-000000000001";

/// Ada Example, signed in, on the Projects screen, which shows Example Lab.
async fn on_projects(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    visit(cx, window, &shell, Route::Projects);
    (window, shell)
}

fn website() -> Route {
    Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap())
}

/// Ada Example on the screen of Example Website.
async fn on_website(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_projects(cx, fixture).await;
    fixture.answer_project();
    click(cx, window, format!("open-{PROJECT}"));
    settle(cx);
    (window, shell)
}

fn route(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Route {
    cx.update(|cx| shell.read(cx).route())
}

fn project_screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ProjectScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project(LAB.parse().unwrap(), PROJECT.parse().unwrap())
            .expect("the project is on screen")
            .clone()
    })
}

fn stage(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Stage {
    let screen = project_screen(cx, shell);
    cx.update(|cx| {
        let dialog = screen.read(cx).dialog().expect("a dialog is open");
        dialog.read(cx).stage().clone()
    })
}

fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rfind(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation}"))
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|sent| *sent == operation)
        .count()
}

fn member(id: &str, organisation_member: &str, name: &str, role: &str, version: u64) -> Value {
    json!({
        "id": id, "createdAt": 1_765_843_200, "version": version, "displayName": name,
        "organisationMemberId": organisation_member, "role": role,
        "project": { "organisationId": LAB, "projectId": PROJECT },
    })
}

#[gpui_kit::test]
async fn an_organisation_is_chosen_and_its_projects_are_listed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_projects(cx, &fixture).await;
    // The first organisation is chosen at first.
    assert!(request(&fixture, "listProjects").path.contains(LAB));
    let tree = spoken(cx, window);
    for expected in [
        r#""role": "RadioGroup""#,
        r#""label": "Organisation""#,
        r#""label": "Example Lab""#,
        r#""label": "Example Works""#,
        "Example Website, Created 15 December 2025",
        "Example Docs, Created 16 December 2025",
        "Open project Example Website",
        // Ada Example owns Example Lab, so she may create a project in it.
        words::NEW,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    // Another organisation lists its own projects; this one has none.
    fixture.api.reply(
        "listProjects",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    click(cx, window, format!("organisation-{WORKS}"));
    settle(cx);
    assert!(request(&fixture, "listProjects").path.contains(WORKS));
    let projects = cx.update(|cx| {
        let screen = shell.read(cx).screens().projects().unwrap().read(cx);
        screen.projects().unwrap().read(cx).state().clone()
    });
    assert_eq!(projects, LiveState::Empty);
    let tree = spoken(cx, window);
    assert!(tree.contains(words::EMPTY), "{tree}");
    // Ada Example is only a member of Example Works.
    assert!(!tree.contains(words::NEW), "{tree}");
}

#[gpui_kit::test]
async fn without_organisations_there_is_nothing_to_choose(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Projects);
    assert!(spoken(cx, window).contains(words::NO_ORGANISATION));
    assert_eq!(count(&fixture, "listProjects"), 0);
}

#[gpui_kit::test]
async fn an_owner_creates_a_project(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_projects(cx, &fixture).await;
    click(cx, window, "new-project");
    assert!(spoken(cx, window).contains("first admin of the new project"));
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().projects().unwrap().read(cx);
        screen.dialog().expect("the dialog is open")
    });
    let name = cx.update(|cx| dialog.read(cx).fields()[0].clone());
    retype(cx, window, &name, "Example Shop");
    let mut created = common::project();
    created["name"] = json!("Example Shop");
    fixture
        .api
        .reply("createProject", FakeResponse::new(201, created));
    fixture.answer_projects();
    click(cx, window, "submit");
    let create = request(&fixture, "createProject");
    assert_eq!(create.body["name"], "Example Shop");
    // The first admin's access gets an ID of its own.
    let first_owner: Id = create.body["firstOwnerId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(first_owner.to_string(), ADA);
    assert!(create.path.contains(LAB));
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "listProjects"), 2);
}

#[gpui_kit::test]
async fn a_project_opens_and_back_and_forward_work(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    assert_eq!(route(cx, &shell), website());
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Project""#,
        "Example Website",
        PROJECT,
        "Ada Example, Admin",
        "Grace Example, Member",
        "Deploy, Created 15 December 2025, Read the project, Change permanent workloads",
        words::GRANT,
        words::NEW_KEY,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_back(window, cx));
    })
    .unwrap();
    assert_eq!(route(cx, &shell), Route::Projects);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_forward(window, cx));
    })
    .unwrap();
    settle(cx);
    assert_eq!(route(cx, &shell), website());
    // Both screens are kept, so neither reads again.
    assert_eq!(count(&fixture, "getProject"), 1);
    assert_eq!(count(&fixture, "listProjects"), 1);
}

#[gpui_kit::test]
async fn a_project_renamed_meanwhile_is_read_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    click(cx, window, "rename-project");
    let screen = project_screen(cx, &shell);
    let name = cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[0].clone());
    assert_eq!(common::value(cx, &name), "Example Website");
    retype(cx, window, &name, "Example Site");
    fixture.api.reply(
        "editProject",
        FakeResponse::problem(412, "version_conflict"),
    );
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, common::project()));
    fixture.answer_projects();
    click(cx, window, "submit");
    let edit = request(&fixture, "editProject");
    assert_eq!(edit.body, json!({ "name": "Example Site" }));
    assert_eq!(edit.expected_version, Some(3));
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHANGED_MEANWHILE))
    );
    assert_eq!(count(&fixture, "getProject"), 2);
}

#[gpui_kit::test]
async fn a_project_that_is_not_empty_is_not_deleted(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    click(cx, window, "delete-project");
    assert!(spoken(cx, window).contains(words::DELETE_INTRO));
    fixture.api.reply(
        "deleteProject",
        FakeResponse::problem(409, "parent_not_empty"),
    );
    click(cx, window, "submit");
    assert_eq!(request(&fixture, "deleteProject").expected_version, Some(3));
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::PROJECT_NOT_EMPTY))
    );
    assert!(spoken(cx, window).contains(errors::PROJECT_NOT_EMPTY.what.as_ref()));
    assert_eq!(route(cx, &shell), website());

    // Once it is empty, the deletion goes through and the Console goes back
    // to the projects.
    fixture
        .api
        .reply("deleteProject", FakeResponse::new(204, Value::Null));
    fixture
        .api
        .reply("getProject", FakeResponse::problem(404, "not_found"));
    fixture.answer_projects();
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert_eq!(route(cx, &shell), Route::Projects);
    assert_eq!(count(&fixture, "listProjects"), 2);
}

#[gpui_kit::test]
async fn access_is_granted_to_a_candidate(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    click(cx, window, "grant-access");
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Lin Example""#,
        r#""label": "Admin""#,
        r#""label": "Member""#,
        words::ROLE_INTRO,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(r#""label": "Viewer""#), "{tree}");
    // A member and a role are both needed.
    click(cx, window, format!("candidate-{LIN}"));
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHOICE_MISSING))
    );
    click(cx, window, "project-role-member");
    assert_eq!(count(&fixture, "createProjectMember"), 0);
    fixture.api.reply(
        "createProjectMember",
        FakeResponse::new(
            201,
            member(
                "8c000000-0000-4000-8000-000000000003",
                LIN,
                "Lin Example",
                "member",
                1,
            ),
        ),
    );
    let mut members = common::project_members();
    members["items"].as_array_mut().unwrap().push(member(
        "8c000000-0000-4000-8000-000000000003",
        LIN,
        "Lin Example",
        "member",
        1,
    ));
    fixture
        .api
        .reply("listProjectMembers", FakeResponse::new(200, members));
    fixture.api.reply(
        "listGrantCandidates",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    click(cx, window, "submit");
    let grant = request(&fixture, "createProjectMember");
    assert_eq!(
        grant.body,
        json!({ "organisationMemberId": LIN, "role": "member" })
    );
    assert!(grant.operation_id.is_some());
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("Lin Example, Member"), "{tree}");
    // Nobody is left to grant access to.
    assert!(tree.contains(words::CANDIDATES_EMPTY), "{tree}");
    let candidates = request(&fixture, "listGrantCandidates");
    assert!(candidates
        .query
        .contains(&("organisationId".to_owned(), LAB.to_owned())));
}

#[gpui_kit::test]
async fn a_role_is_changed_and_access_removed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_website(cx, &fixture).await;
    click(cx, window, format!("grant-role-{GRACE_IN_PROJECT}"));
    let tree = spoken(cx, window);
    assert!(tree.contains(words::ROLE_INTRO), "{tree}");
    assert!(tree.contains(r#""label": "Admin""#), "{tree}");
    assert!(!tree.contains(r#""label": "Viewer""#), "{tree}");
    click(cx, window, "project-role-owner");
    assert_eq!(count(&fixture, "editProjectMember"), 0);
    fixture.api.reply(
        "editProjectMember",
        FakeResponse::new(
            200,
            member(GRACE_IN_PROJECT, common::GRACE, "Grace Example", "owner", 5),
        ),
    );
    fixture.answer_project_access();
    click(cx, window, "submit");
    let edit = request(&fixture, "editProjectMember");
    assert_eq!(edit.body, json!({ "role": "owner" }));
    assert_eq!(edit.expected_version, Some(4));
    assert!(!dialog_open(cx, window));

    click(cx, window, format!("grant-remove-{GRACE_IN_PROJECT}"));
    assert!(spoken(cx, window).contains(words::REMOVE_INTRO));
    fixture
        .api
        .reply("deleteProjectMember", FakeResponse::new(204, Value::Null));
    fixture.answer_project_access();
    click(cx, window, "submit");
    let delete = request(&fixture, "deleteProjectMember");
    assert!(delete.path.ends_with(GRACE_IN_PROJECT));
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "listProjectMembers"), 3);
}

#[gpui_kit::test]
async fn existing_viewer_and_unknown_roles_require_an_explicit_choice(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let unknown = "8c000000-0000-4000-8000-000000000003";
    let mut members = common::project_members();
    members["items"][1]["role"] = json!("viewer");
    members["items"].as_array_mut().unwrap().push(member(
        unknown,
        LIN,
        "Lin Example",
        "auditor",
        1,
    ));
    fixture
        .api
        .reply("listProjectMembers", FakeResponse::new(200, members));
    let (window, shell) = on_website(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains("Grace Example, Viewer"), "{tree}");
    assert!(tree.contains("Lin Example, Unknown role"), "{tree}");

    for id in [GRACE_IN_PROJECT, unknown] {
        click(cx, window, format!("grant-role-{id}"));
        click(cx, window, "submit");
        assert_eq!(
            stage(cx, &shell),
            Stage::Editing(Some(errors::CHOICE_MISSING))
        );
        click(cx, window, "cancel");
    }
    assert_eq!(count(&fixture, "editProjectMember"), 0);
}

#[gpui_kit::test]
async fn last_admin_refusals_name_the_project_role(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    for (action, operation) in [
        ("role", "editProjectMember"),
        ("remove", "deleteProjectMember"),
    ] {
        click(cx, window, format!("grant-{action}-{ADA_IN_PROJECT}"));
        if action == "role" {
            click(cx, window, "project-role-member");
        }
        fixture
            .api
            .reply(operation, FakeResponse::problem(409, "last_owner"));
        click(cx, window, "submit");
        assert_eq!(
            stage(cx, &shell),
            Stage::Editing(Some(errors::LAST_PROJECT_ADMIN))
        );
        let tree = spoken(cx, window);
        assert!(tree.contains("last admin"), "{tree}");
        assert!(tree.contains("Make someone else an admin first."), "{tree}");
        click(cx, window, "cancel");
    }
}

#[gpui_kit::test]
async fn the_organisation_is_chosen_from_the_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_projects(cx, &fixture).await;
    // The choice is one Tab stop, which Tab enters on the organisation chosen.
    for _ in 0..12 {
        if common::focused(cx, window) == "Example Lab" {
            break;
        }
        common::press(cx, window, &["tab"]);
    }
    assert_eq!(common::focused(cx, window), "Example Lab");
    fixture.api.reply(
        "listProjects",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    common::press(cx, window, &["down"]);
    assert_eq!(common::focused(cx, window), "Example Works");
    assert!(request(&fixture, "listProjects").path.contains(WORKS));
}
