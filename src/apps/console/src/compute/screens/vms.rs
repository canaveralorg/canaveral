//! The permanent virtual machines of a project. The screen first offers the
//! organisations and their projects, then lists the virtual machines of the
//! project chosen, with their state and where their placement stands, and
//! creates one from a form or from JSON. It says what the API does not offer
//! yet, where a person would look for it.

use canaveral_sdk::types::{Id, PermanentVmConfigArchitecture, VmResource};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, Session},
    kit::{self, ListRow},
    model::{
        route::Route,
        specs::{self, VmForm},
        text,
        text::{permanent as shared, vms as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Form, Values},
    permanent::{self, field},
    scope::ProjectChoice,
    Navigate,
};

/// The project chosen, and its virtual machines.
struct Chosen {
    key: (Id, Id),
    vms: Entity<Live<Vec<VmResource>>>,
    _observing: Subscription,
}

pub struct VmsScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    chosen: Option<Chosen>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl VmsScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = cx.new(ProjectChoice::new);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&choice, |this, _, cx| this.follow(cx)),
            ],
            session,
            choice,
            chosen: None,
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// The virtual machines of the project chosen.
    pub fn vms(&self) -> Option<&Entity<Live<Vec<VmResource>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.vms)
    }

    /// The dialog that creates a virtual machine, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads the virtual machines of the project chosen, once it changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let vms = live::vms(organisation, project, cx);
            Chosen {
                key,
                _observing: cx.observe(&vms, |_, _, cx| cx.notify()),
                vms,
            }
        });
        cx.notify();
    }

    /// Opens the dialog that creates a virtual machine from its form.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let reload = permanent::reload_list(Kind::Vm, organisation, project);
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            vm_fields(Default::default()),
            shared::CREATE,
            Box::new(move |values, cx| {
                let entry = specs::vm(&vm_form(values))?;
                let reload = reload.clone();
                api::create_vm(organisation, project, &entry, move |cx| reload(cx), cx)
            }),
        );
        let dialog =
            change_dialog::open_form(change, vm_choices(Some(0), Some(0)), None, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that creates a virtual machine from JSON.
    pub fn create_from_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let change = permanent::create_from_json(Kind::Vm, words::NEW_JSON_TITLE, key);
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Chosen { key, vms, .. } = self.chosen.as_ref()?;
        let (organisation, project) = *key;
        let reload = vms.clone();
        let navigate = self.navigate.clone();
        let list = kit::live(
            "vms-data",
            vms.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |vms| {
                let rows = vms
                    .iter()
                    .map(|vm| {
                        let navigate = navigate.clone();
                        let route = Route::Vm(organisation, project, vm.id);
                        ListRow {
                            main: vm.spec.name.clone(),
                            beside: words::row_detail(vm),
                            name: words::row_name(vm),
                            current: false,
                            actions: vec![kit::action(
                                ElementId::Name(format!("open-{}", vm.id).into()),
                                shared::OPEN,
                                Some(words::open(vm)),
                                true,
                                move |_, window, cx| navigate(route, window, cx),
                            )
                            .into_any_element()],
                        }
                    })
                    .collect();
                kit::rows("vms", words::LIST, rows, cx).into_any_element()
            },
            cx,
        );
        let actions = kit::row(
            "vm-actions",
            vec![
                kit::action(
                    "new-vm",
                    words::NEW,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "new-vm-json",
                    shared::NEW_JSON,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create_from_json(window, cx)),
                )
                .into_any_element(),
            ],
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(actions)
                .child(list)
                .into_any_element(),
        )
    }
}

/// What the form of a virtual machine holds when it opens.
#[derive(Default)]
pub(super) struct VmText {
    pub name: String,
    pub image: String,
    pub resources: String,
    pub secrets: String,
    pub volumes: String,
}

/// The text fields of the form of a virtual machine, in order.
pub(super) fn vm_fields(text: VmText) -> Vec<change_dialog::FieldSpec> {
    vec![
        field("vm-name", text::NAME, text.name),
        field("vm-image", words::IMAGE, text.image),
        field("vm-resources", words::RESOURCES, text.resources),
        field("vm-secrets", words::SECRETS, text.secrets),
        field("vm-volumes", words::VOLUMES, text.volumes),
    ]
}

/// The choices of the form of a virtual machine: its architecture and its
/// platform.
pub(super) fn vm_choices(architecture: Option<usize>, platform: Option<usize>) -> Form {
    Form {
        choices: vec![
            ChoiceSpec {
                id: "vm-architecture",
                name: words::ARCHITECTURE,
                options: words::architecture_options(),
                selected: architecture,
            },
            ChoiceSpec {
                id: "vm-platform",
                name: words::PLATFORM,
                options: words::platform_options(),
                selected: platform,
            },
        ],
        choice_help: Some(windows_media_help),
        ..Form::default()
    }
}

fn windows_media_help(choices: &[ChoiceSpec], cx: &App) -> Option<AnyElement> {
    let [architecture, platform] = choices else {
        return None;
    };
    if platform
        .selected
        .and_then(|index| specs::PLATFORMS.get(index))
        != Some(&specs::Platform::Windows)
    {
        return None;
    }

    if architecture
        .selected
        .and_then(|index| specs::ARCHITECTURES.get(index))
        != Some(&PermanentVmConfigArchitecture::X8664)
    {
        return Some(
            kit::paragraphs(
                "windows-architecture-required",
                vec![words::WINDOWS_ARCHITECTURE_REQUIRED.into()],
                cx,
            )
            .into_any_element(),
        );
    }

    Some(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(kit::paragraphs(
                "windows-media-help",
                vec![words::WINDOWS_MEDIA.into()],
                cx,
            ))
            .child(kit::button(
                "open-windows-iso",
                words::OPEN_WINDOWS_ISO,
                |_, _, cx| {
                    cx.open_url("https://www.microsoft.com/en-us/software-download/windows11");
                },
            ))
            .into_any_element(),
    )
}

/// What the form of a virtual machine holds, to check.
pub(super) fn vm_form(values: &Values) -> VmForm<'_> {
    VmForm {
        name: &values.text[0],
        image: &values.text[1],
        resources: &values.text[2],
        secrets: &values.text[3],
        volumes: &values.text[4],
        architecture: values.choices[0],
        platform: values.choices[1],
    }
}

impl Render for VmsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let list = self.list(cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w_128()
            .child(self.choice.clone())
            .children(list)
            .child(kit::section(
                "vm-gaps",
                words::GAPS_SECTION,
                kit::paragraphs("gaps", words::gaps(), cx),
                cx,
            ))
            .into_any_element()
    }
}
