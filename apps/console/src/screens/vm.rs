//! One permanent virtual machine, reached from the Virtual machines screen:
//! its spec under plain labels, its conditions and replicas, and its edit,
//! management and deletion. It says what the API does not offer yet.

use std::rc::Rc;

use canaveral_sdk::types::{Id, VmResource};
use gpui_kit::{
    div, AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, Session, WithSpec},
    kit,
    model::{
        route::Route,
        specs,
        text::{permanent as shared, vms as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, Done, Form},
    permanent::{self, Reload},
    vms::{vm_choices, vm_fields, vm_form, VmText},
    Navigate,
};

pub struct VmScreen {
    organisation: Id,
    project: Id,
    id: Id,
    session: Entity<Session>,
    vm: Entity<Live<WithSpec<VmResource>>>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl VmScreen {
    pub fn new(
        organisation: Id,
        project: Id,
        id: Id,
        navigate: Navigate,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let vm = live::vm(organisation, project, id, cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&vm, |_, _, cx| cx.notify()),
            ],
            organisation,
            project,
            id,
            session,
            vm,
            navigate,
            dialog: None,
        }
    }

    pub fn vm(&self) -> &Entity<Live<WithSpec<VmResource>>> {
        &self.vm
    }

    /// The dialog that changes the virtual machine, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn open(
        &mut self,
        change: Change,
        form: Form,
        done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = change_dialog::open_form(change, form, done, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Reads the virtual machine again, and the list it is in.
    fn reload(&self) -> Reload {
        let (organisation, project, vm) = (self.organisation, self.project, self.vm.clone());
        Rc::new(move |cx| {
            vm.update(cx, |live, cx| live.reload(cx));
            live::reload_vms(organisation, project, cx);
        })
    }

    fn place(&self) -> api::Place {
        (self.organisation, self.project, self.id)
    }

    fn loaded(&self, cx: &Context<Self>) -> Option<WithSpec<VmResource>> {
        self.vm.read(cx).state().loaded().cloned()
    }

    /// Opens the form that edits the virtual machine, filled in as it was
    /// read.
    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let fill = specs::vm_fill(&read.resource.spec);
        let (place, version, reload) = (self.place(), read.resource.version, self.reload());
        let spec = read.spec;
        let change = Change::new(
            words::EDIT_TITLE,
            words::EDIT_INTRO,
            vm_fields(VmText {
                name: fill.name,
                image: fill.image,
                resources: fill.resources,
                secrets: fill.secrets,
                volumes: fill.volumes,
            }),
            shared::SAVE,
            Box::new(move |values, cx| {
                let entry = specs::vm(&vm_form(values))?;
                let reload = reload.clone();
                api::edit_vm(place, version, &spec, &entry, move |cx| reload(cx), cx)
            }),
        );
        self.open(
            change,
            vm_choices(fill.architecture, fill.platform),
            None,
            window,
            cx,
        );
    }

    /// Opens the dialog that edits the spec as JSON.
    pub fn edit_as_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let change = permanent::edit_as_json(
            Kind::Vm,
            words::EDIT_JSON_TITLE,
            self.place(),
            read.resource.version,
            api::spec_text(&read.spec),
            self.reload(),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that changes who manages the virtual machine.
    pub fn manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, form) =
            permanent::manage(Kind::Vm, self.place(), read.resource.version, self.reload());
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that deletes the virtual machine, then goes back to
    /// the list.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, done) = permanent::delete(
            Kind::Vm,
            (words::DELETE_TITLE, words::DELETE_INTRO),
            self.place(),
            read.resource.version,
            self.reload(),
            (self.navigate.clone(), Route::VirtualMachines),
        );
        self.open(change, Form::default(), Some(done), window, cx);
    }

    fn actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let name = self
            .loaded(cx)
            .map(|read| read.resource.spec.name)
            .unwrap_or_default();
        kit::row(
            "vm-changes",
            vec![
                kit::action(
                    "edit",
                    shared::EDIT,
                    Some(shared::edit_name(&name)),
                    true,
                    cx.listener(|this, _, window, cx| this.edit(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "edit-json",
                    shared::EDIT_JSON,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.edit_as_json(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "manage",
                    shared::MANAGE,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.manage(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "delete",
                    shared::DELETE,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.delete(window, cx)),
                )
                .into_any_element(),
            ],
        )
        .into_any_element()
    }
}

impl Render for VmScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let vm = self.vm.clone();
        let loaded = self.vm.read(cx).state().loaded().is_some();
        let actions = loaded.then(|| self.actions(cx));
        let details = kit::live(
            "vm-data",
            self.vm.read(cx).state(),
            kit::LiveText {
                loading: words::VM_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| vm.update(cx, |live, cx| live.reload(cx)),
            |read| kit::fields("vm-fields", words::details(&read.resource), cx).into_any_element(),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(kit::section(
                "details",
                words::DETAILS_SECTION,
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(actions)
                    .child(details),
                cx,
            ))
            .child(kit::section(
                "vm-gaps",
                words::GAPS_SECTION,
                kit::paragraphs("gaps", words::gaps(), cx),
                cx,
            ))
            .into_any_element()
    }
}
