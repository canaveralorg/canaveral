//! What the screens of permanent virtual machines and routes share: the
//! dialogs that create or edit one as JSON, change who manages it and delete
//! it, and the reads they make again afterwards.

use std::rc::Rc;

use canaveral_sdk::types::Id;
use gpui_kit::App;

use super::{
    change_dialog::{Change, ChoiceSpec, Done, FieldSpec, Form},
    Navigate,
};
use crate::{
    api::{self, live, Kind, Place},
    model::{route::Route, specs, text::permanent as words},
};

/// What a change of one resource reads again.
pub type Reload = Rc<dyn Fn(&mut App)>;

/// A field of a form, with what it holds when the dialog opens.
pub fn field(id: &'static str, label: &'static str, value: String) -> FieldSpec {
    FieldSpec {
        id,
        label,
        secret: false,
        value,
    }
}

/// Reads the list of `kind` of a project again.
pub fn reload_list(kind: Kind, organisation: Id, project: Id) -> Reload {
    Rc::new(move |cx| match kind {
        Kind::Vm => live::reload_vms(organisation, project, cx),
        Kind::Route => live::reload_routes(organisation, project, cx),
    })
}

/// The dialog that creates a resource of `kind` from a spec typed as JSON.
pub fn create_from_json(
    kind: Kind,
    title: &'static str,
    (organisation, project): (Id, Id),
) -> Change {
    let reload = reload_list(kind, organisation, project);
    Change::new(
        title,
        words::NEW_JSON_INTRO,
        vec![field("spec-json", words::SPEC_JSON, String::new())],
        words::CREATE,
        Box::new(move |values, cx| {
            let reload = reload.clone();
            api::create_from_json(
                kind,
                organisation,
                project,
                &values.text[0],
                move |cx| reload(cx),
                cx,
            )
        }),
    )
}

/// The dialog that edits a resource of `kind` as JSON, starting with `spec`
/// as it was read, on `version`.
pub fn edit_as_json(
    kind: Kind,
    title: &'static str,
    place: Place,
    version: u64,
    spec: String,
    reload: Reload,
) -> Change {
    Change::new(
        title,
        words::EDIT_JSON_INTRO,
        vec![field("spec-json", words::SPEC_JSON, spec)],
        words::SAVE,
        Box::new(move |values, cx| {
            let reload = reload.clone();
            api::edit_from_json(
                kind,
                place,
                version,
                &values.text[0],
                move |cx| reload(cx),
                cx,
            )
        }),
    )
}

/// The dialog that changes who manages a resource of `kind`, on `version`:
/// direct changes, or a stack whose ID it asks for.
pub fn manage(kind: Kind, place: Place, version: u64, reload: Reload) -> (Change, Form) {
    let change = Change::new(
        words::MANAGE_TITLE,
        words::MANAGE_INTRO,
        vec![field("stack-id", words::STACK_ID, String::new())],
        words::MANAGE_SUBMIT,
        Box::new(move |values, cx| {
            let manager = specs::manager(values.choices[0], &values.text[0])?;
            let reload = reload.clone();
            api::manage(kind, place, version, manager, move |cx| reload(cx), cx)
        }),
    );
    let form = Form {
        choices: vec![ChoiceSpec {
            id: "manager",
            name: words::MANAGED_BY_CHOICE,
            options: vec![
                ("manager-direct".into(), words::DIRECT.into()),
                ("manager-stack".into(), words::STACK.into()),
            ],
            selected: Some(0),
        }],
        ..Form::default()
    };
    (change, form)
}

/// The dialog that deletes a resource of `kind`, on `version`. Once it is
/// done, the Console goes back to `back`.
pub fn delete(
    kind: Kind,
    (title, intro): (&'static str, &'static str),
    place: Place,
    version: u64,
    reload: Reload,
    back: (Navigate, Route),
) -> (Change, Done) {
    let change = Change::new(
        title,
        intro,
        Vec::new(),
        words::DELETE_SUBMIT,
        Box::new(move |_, cx| {
            let reload = reload.clone();
            api::delete(kind, place, version, move |cx| reload(cx), cx)
        }),
    );
    let (navigate, route) = back;
    let done: Done = Box::new(move |window, cx| navigate(route, window, cx));
    (change, done)
}
