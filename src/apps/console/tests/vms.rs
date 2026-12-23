//! The Virtual machines screens, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{
        errors,
        live::LiveState,
        route::Route,
        text::{permanent as shared, vms as words},
    },
    screens::{change_dialog::Stage, vm::VmScreen},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id, ErrorCode};
use common::{
    click, dialog_open, open, operations, press, retype, settle, spoken, visit, Fixture, BUILDER,
    IMAGE, LAB, PROJECT,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::json;

const DOCS: &str = "9b000000-0000-4000-8000-000000000002";
const STACK: &str = "3c000000-0000-4000-8000-000000000009";

/// Ada Example, signed in, on the Virtual machines screen, which shows the
/// virtual machines of Example Website.
async fn on_vms(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_vms();
    visit(cx, window, &shell, Route::VirtualMachines);
    (window, shell)
}

/// Ada Example on the screen of Example Builder.
async fn on_builder(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_vms(cx, fixture).await;
    fixture
        .api
        .reply("getVm", FakeResponse::new(200, common::builder()));
    click(cx, window, format!("open-{BUILDER}"));
    settle(cx);
    (window, shell)
}

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn builder_route() -> Route {
    Route::Vm(id(LAB), id(PROJECT), id(BUILDER))
}

fn vm_screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<VmScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .vm(id(LAB), id(PROJECT), id(BUILDER))
            .expect("the virtual machine is on screen")
            .clone()
    })
}

fn list_dialog(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
) -> Entity<canaveral_console::screens::change_dialog::ChangeDialog> {
    cx.update(|cx| {
        let screen = shell.read(cx).screens().vms().unwrap().read(cx);
        screen.dialog().expect("a dialog is open")
    })
}

fn detail_dialog(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
) -> Entity<canaveral_console::screens::change_dialog::ChangeDialog> {
    let screen = vm_screen(cx, shell);
    cx.update(|cx| screen.read(cx).dialog().expect("a dialog is open"))
}

fn stage(
    cx: &mut TestAppContext,
    dialog: &Entity<canaveral_console::screens::change_dialog::ChangeDialog>,
) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn field(
    cx: &mut TestAppContext,
    dialog: &Entity<canaveral_console::screens::change_dialog::ChangeDialog>,
    index: usize,
) -> canaveral_console::kit::Field {
    cx.update(|cx| dialog.read(cx).fields()[index].clone())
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

#[gpui_kit::test]
async fn the_virtual_machines_of_a_project_are_listed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_vms(cx, &fixture).await;
    let list = request(&fixture, "listVms");
    assert!(
        list.path.contains(LAB) && list.path.contains(PROJECT),
        "{}",
        list.path
    );
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Organisation""#,
        r#""label": "Project""#,
        r#""label": "Example Website""#,
        "Example Builder, Desired, x86-64, reported ready",
        // A block reason is worded, not given as a code.
        "Example Mac, Desired, ARM64 (aarch64), placement blocked, no node has its architecture",
        "Open virtual machine Example Builder",
        words::NEW,
        shared::NEW_JSON,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // What the API does not offer is said where a person would look for it.
    for gap in words::gaps() {
        assert!(tree.contains(&gap), "lacks {gap}: {tree}");
    }
    assert!(!tree.contains(r#""label": "Start""#), "{tree}");

    // Another project lists its own; this one has none.
    fixture.api.reply(
        "listVms",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": "v" }),
        ),
    );
    click(cx, window, format!("project-{DOCS}"));
    settle(cx);
    assert!(request(&fixture, "listVms").path.contains(DOCS));
    let vms = cx.update(|cx| {
        let screen = shell.read(cx).screens().vms().unwrap().read(cx);
        screen.vms().unwrap().read(cx).state().clone()
    });
    assert_eq!(vms, LiveState::Empty);
    assert!(spoken(cx, window).contains(words::EMPTY));
}

#[gpui_kit::test]
async fn a_virtual_machine_shows_its_spec_in_plain_labels(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_builder(cx, &fixture).await;
    assert_eq!(cx.update(|cx| shell.read(cx).route()), builder_route());
    assert!(request(&fixture, "getVm").path.ends_with(BUILDER));
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Virtual machine""#,
        "Example Builder",
        &format!("Linux from image {IMAGE}"),
        "Replica 0 is ready, after 1 restarts.",
        "Direct changes",
        BUILDER,
        shared::EDIT_JSON,
        shared::MANAGE,
        "Edit Example Builder",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    for gap in words::gaps() {
        assert!(tree.contains(&gap), "lacks {gap}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_virtual_machine_is_created_from_the_form(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_vms(cx, &fixture).await;
    click(cx, window, "new-vm");
    let dialog = list_dialog(cx, &shell);
    // The form starts with its first field, from the keyboard.
    assert_eq!(
        common::focused(cx, window),
        canaveral_console::model::text::NAME
    );
    let typed = ["Example Runner", IMAGE, "1500, 2 GiB, 20 GiB, 0", "", ""];
    for (index, text) in typed.into_iter().enumerate() {
        let field = field(cx, &dialog, index);
        retype(cx, window, &field, text);
    }
    click(cx, window, "platform-windows");
    fixture
        .api
        .reply("createVm", FakeResponse::new(201, common::builder()));
    fixture
        .api
        .reply("listVms", FakeResponse::new(200, common::vms()));
    click(cx, window, "submit");
    let create = request(&fixture, "createVm");
    assert!(create.path.contains(PROJECT));
    let spec = &create.body["spec"];
    assert_eq!(spec["name"], "Example Runner");
    assert_eq!(spec["schemaVersion"], 1);
    assert_eq!(spec["workload"]["kind"], "vm");
    let config = &spec["workload"]["config"];
    assert_eq!(config["architecture"], "x86_64");
    assert_eq!(
        config["boot"],
        json!({ "platform": "windows", "installMedia": { "id": IMAGE },
                "uefi": true, "vtpm": true })
    );
    assert_eq!(
        config["resources"],
        json!({ "cpuMillicores": 1500, "memoryBytes": 2_147_483_648_u64,
                "diskBytes": 21_474_836_480_u64, "gpuMemoryBytes": 0 })
    );
    assert_eq!(config["secrets"], json!([]));
    assert!(create.body.get("manager").is_none(), "{}", create.body);
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "listVms"), 2);
}

#[gpui_kit::test]
async fn windows_install_media_guidance_follows_the_vm_form(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_vms(cx, &fixture).await;
    click(cx, window, "new-vm");
    assert!(!spoken(cx, window).contains(words::WINDOWS_MEDIA));

    click(cx, window, "platform-windows");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::WINDOWS_MEDIA), "{tree}");
    assert!(tree.contains(words::OPEN_WINDOWS_ISO), "{tree}");
    assert_eq!(cx.opened_url(), None);
    click(cx, window, "open-windows-iso");
    let x64 = "https://www.microsoft.com/en-us/software-download/windows11";
    assert_eq!(cx.opened_url().as_deref(), Some(x64));

    click(cx, window, "architecture-aarch64");
    let tree = spoken(cx, window);
    assert!(
        tree.contains(words::WINDOWS_ARCHITECTURE_REQUIRED),
        "{tree}"
    );
    assert!(!tree.contains(words::WINDOWS_MEDIA), "{tree}");
    assert!(!tree.contains(words::OPEN_WINDOWS_ISO), "{tree}");
    assert_eq!(cx.opened_url().as_deref(), Some(x64));
    click(cx, window, "platform-macos");
    let tree = spoken(cx, window);
    assert!(
        !tree.contains(words::WINDOWS_ARCHITECTURE_REQUIRED),
        "{tree}"
    );
    assert!(!tree.contains(words::WINDOWS_MEDIA), "{tree}");
    assert!(!tree.contains(words::OPEN_WINDOWS_ISO), "{tree}");
    click(cx, window, "cancel");

    let mut vm = common::builder();
    vm["spec"]["workload"]["config"]["boot"] = json!({
        "platform": "windows", "installMedia": { "id": IMAGE }, "uefi": true, "vtpm": true
    });
    fixture.api.reply("getVm", FakeResponse::new(200, vm));
    click(cx, window, format!("open-{BUILDER}"));
    click(cx, window, "edit");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::WINDOWS_MEDIA), "{tree}");
    assert!(tree.contains(words::OPEN_WINDOWS_ISO), "{tree}");
    click(cx, window, "architecture-aarch64");
    let tree = spoken(cx, window);
    assert!(
        tree.contains(words::WINDOWS_ARCHITECTURE_REQUIRED),
        "{tree}"
    );
    assert!(!tree.contains(words::WINDOWS_MEDIA), "{tree}");
    assert!(!tree.contains(words::OPEN_WINDOWS_ISO), "{tree}");

    click(cx, window, "architecture-x86_64");
    let tree = spoken(cx, window);
    assert!(
        !tree.contains(words::WINDOWS_ARCHITECTURE_REQUIRED),
        "{tree}"
    );
    assert!(tree.contains(words::WINDOWS_MEDIA), "{tree}");
    assert!(tree.contains(words::OPEN_WINDOWS_ISO), "{tree}");
    assert_eq!(cx.opened_url().as_deref(), Some(x64));
    assert_eq!(count(&fixture, "createVm"), 0);
    assert_eq!(count(&fixture, "editVm"), 0);
}

#[gpui_kit::test]
async fn a_form_that_does_not_check_out_sends_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_vms(cx, &fixture).await;
    click(cx, window, "new-vm");
    let dialog = list_dialog(cx, &shell);
    let name = field(cx, &dialog, 0);
    retype(cx, window, &name, "Example Runner");
    let image = field(cx, &dialog, 1);
    retype(cx, window, &image, "not an id");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::IMAGE_ID_INVALID))
    );
    assert_eq!(count(&fixture, "createVm"), 0);
}

#[gpui_kit::test]
async fn a_virtual_machine_is_created_from_json(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_vms(cx, &fixture).await;
    click(cx, window, "new-vm-json");
    let dialog = list_dialog(cx, &shell);
    let spec_field = field(cx, &dialog, 0);

    // A field this version does not know is refused, as the tool refuses it.
    let mut spec = common::builder()["spec"].clone();
    retype(cx, window, &spec_field, &spec.to_string());
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SPEC_UNKNOWN))
    );
    retype(cx, window, &spec_field, "[1, 2]");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SPEC_NOT_JSON))
    );
    assert_eq!(count(&fixture, "createVm"), 0);

    spec.as_object_mut().unwrap().remove("future");
    retype(cx, window, &spec_field, &spec.to_string());
    fixture
        .api
        .reply("createVm", FakeResponse::new(201, common::builder()));
    fixture
        .api
        .reply("listVms", FakeResponse::new(200, common::vms()));
    click(cx, window, "submit");
    assert_eq!(request(&fixture, "createVm").body, json!({ "spec": spec }));
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn an_edit_keeps_unknown_fields_and_a_conflict_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_builder(cx, &fixture).await;
    click(cx, window, "edit");
    let dialog = detail_dialog(cx, &shell);
    // The form starts as the virtual machine was read; sending it as it is
    // changes nothing and is refused before sending.
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::NOTHING_CHANGED))
    );
    let resources = field(cx, &dialog, 2);
    retype(cx, window, &resources, "3000, 4 GiB, 40 GiB, 0");
    fixture
        .api
        .reply("editVm", FakeResponse::problem(412, "version_conflict"));
    fixture
        .api
        .reply("getVm", FakeResponse::new(200, common::builder()));
    fixture
        .api
        .reply("listVms", FakeResponse::new(200, common::vms()));
    click(cx, window, "submit");
    let edit = request(&fixture, "editVm");
    assert_eq!(edit.expected_version, Some(4));
    let spec = &edit.body["spec"];
    assert_eq!(spec["future"], "kept", "an unknown field is never dropped");
    assert_eq!(
        spec["workload"]["config"]["resources"]["cpuMillicores"],
        3000
    );
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::CHANGED_MEANWHILE))
    );
    assert_eq!(count(&fixture, "getVm"), 2, "a conflict reads it again");

    // Edit as JSON starts with the whole spec as read, and sends what is
    // typed as it is.
    press(cx, window, &["escape"]);
    click(cx, window, "edit-json");
    let dialog = detail_dialog(cx, &shell);
    let json_field = field(cx, &dialog, 0);
    let shown: serde_json::Value = serde_json::from_str(&common::value(cx, &json_field)).unwrap();
    assert_eq!(shown, common::builder()["spec"]);
    let mut changed = shown;
    changed["later"] = json!({ "kept": true });
    retype(cx, window, &json_field, &changed.to_string());
    fixture
        .api
        .reply("editVm", FakeResponse::new(200, common::builder()));
    fixture
        .api
        .reply("getVm", FakeResponse::new(200, common::builder()));
    fixture
        .api
        .reply("listVms", FakeResponse::new(200, common::vms()));
    click(cx, window, "submit");
    assert_eq!(request(&fixture, "editVm").body, json!({ "spec": changed }));
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn management_changes_on_the_version_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_builder(cx, &fixture).await;
    click(cx, window, "manage");
    let dialog = detail_dialog(cx, &shell);
    click(cx, window, "manager-stack");
    let stack = field(cx, &dialog, 0);
    retype(cx, window, &stack, "not a stack");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::STACK_ID_INVALID))
    );
    retype(cx, window, &stack, STACK);
    fixture.api.reply(
        "manageVm",
        FakeResponse::problem(409, "permanent_management_conflict"),
    );
    click(cx, window, "submit");
    let manage = request(&fixture, "manageVm");
    assert_eq!(manage.expected_version, Some(4));
    assert_eq!(
        manage.body,
        json!({ "manager": { "kind": "stack", "id": STACK } })
    );
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::code(&ErrorCode::PermanentManagementConflict)))
    );
    assert!(
        spoken(cx, window).contains(&*errors::code(&ErrorCode::PermanentManagementConflict).what)
    );

    // Releasing it to direct changes.
    click(cx, window, "manager-direct");
    fixture
        .api
        .reply("manageVm", FakeResponse::new(200, common::builder()));
    fixture
        .api
        .reply("getVm", FakeResponse::new(200, common::builder()));
    fixture
        .api
        .reply("listVms", FakeResponse::new(200, common::vms()));
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "manageVm").body,
        json!({ "manager": { "kind": "direct" } })
    );
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_refused_deletion_is_worded_and_a_deletion_goes_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_builder(cx, &fixture).await;
    click(cx, window, "delete");
    let dialog = detail_dialog(cx, &shell);
    // A dialog without fields opens on its button.
    assert_eq!(common::focused(cx, window), shared::DELETE_SUBMIT);
    fixture
        .api
        .reply("deleteVm", FakeResponse::problem(409, "volume_referenced"));
    click(cx, window, "submit");
    assert_eq!(request(&fixture, "deleteVm").expected_version, Some(4));
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::code(&ErrorCode::VolumeReferenced)))
    );
    assert!(dialog_open(cx, window));

    fixture
        .api
        .reply("deleteVm", FakeResponse::new(202, json!({ "version": 5 })));
    fixture
        .api
        .reply("getVm", FakeResponse::new(200, common::builder()));
    fixture
        .api
        .reply("listVms", FakeResponse::new(200, common::vms()));
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::VirtualMachines
    );
}

#[gpui_kit::test]
async fn the_project_is_chosen_from_the_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_vms(cx, &fixture).await;
    // The choice of the project is one Tab stop, entered on the project
    // chosen.
    for _ in 0..12 {
        if common::focused(cx, window) == "Example Website" {
            break;
        }
        press(cx, window, &["tab"]);
    }
    assert_eq!(common::focused(cx, window), "Example Website");
    fixture.api.reply(
        "listVms",
        FakeResponse::new(
            200,
            json!({ "items": [common::mac()], "nextCursor": null,
                                       "watchCursor": "v" }),
        ),
    );
    press(cx, window, &["down"]);
    assert_eq!(common::focused(cx, window), "Example Docs");
    assert!(request(&fixture, "listVms").path.contains(DOCS));
    assert!(spoken(cx, window).contains("Open virtual machine Example Mac"));
}
