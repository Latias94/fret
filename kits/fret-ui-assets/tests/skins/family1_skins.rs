use std::time::Duration;

use accesskit_consumer::{NodeRef, Tree};
use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{self, Role, TreeId},
};
use fret_base::{CONTROL_TAGS, PartId, PortMode};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, PointerButton, PointerId, UiAction,
    input::PointerPhase, text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue};
use fret_test::{Finder, FretTester};

use super::common::{IgnoreChanges, node};

const OFFICIAL: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Input } from "@fret_ui/app/components/field.fret"

import { Form } from "@fret_ui/app/components/form.fret"

import { ScrollArea } from "@fret_ui/app/components/scroll_area.fret"

import "@fret_ui/studio/components/split_panel.fret" as studio

import { studio_dark } from "@fret_ui/studio/themes/dark.fret"

extern issue: String = "issue"

state title: String = "Origin"

state split_ratio: Number = 0.65

action save() = "save"

export component Main() {
    col(w: 350px, h: 380px, gap: 10px) @theme(apply: studio_dark) {
        Form(show_submit: true) {
            on submit => emit save()
            fill label {
                text &heading("Project settings", key: "heading")
            }
            Input(label: "Title", description: "Public title", error: issue, value <=> title, required: true) {
                fill prefix {
                    toggle &prefix_toggle(value: true, disabled: true) {
                        frame(w: 18px, h: 18px) as part trigger
                    }
                }
            }
        }
        ScrollArea(orientation: "both", visibility: "always", w: 220px, h: 95px) {
            frame(w: 460px, h: 280px)
        }
        studio::SplitPanel(key: "split_panel", label: "Primary pane", value <=> split_ratio, reset_ratio: 0, w: 220px, h: 50px) {
            fill first {
                text("Primary")
            }
            fill second {
                text("Secondary")
            }
        }
    }
}
"#;

const INDEPENDENT: &str = r##"@fret(1)

extern issue: String = "issue"

state title: String = "Origin"

action save() = "save"

export component Main() {
    col(w: 350px, h: 380px, gap: 10px) {
        form &form(key: "form") {
            on submit => emit save()
            text &heading("Project settings", key: "heading", h: 20px) as part label
            field &field(key: "field", error: issue, required: true) {
                text("Title", h: 20px) as part label
                frame(h: 30px) as part input {
                    text_input &input(key: "input", value <=> title, described_by: &help, w: 180px, h: 30px)
                }
                text &help("Public title", key: "help", h: 20px)
                text &field_error("", key: "field_error", h: 20px) as part error
            }
            button &form_submit(a11y_label: "Submit", w: 130px, h: 28px) as part trigger
        }
        scroll_area &scroll_area(key: "scroll_area", w: 220px, h: 95px) {
            scroll_view(w: 220px, h: 95px, axis: .both) as part viewport {
                frame(w: 460px, h: 280px)
            }
            frame &scroll_area_track(key: "scroll_area_track", w: 10px) as part vertical_track {
                frame(w: 10px) as part vertical_thumb
            }
            frame &scroll_area_horizontal_track(key: "scroll_area_horizontal_track", h: 10px) as part horizontal_track {
                frame(h: 10px) as part horizontal_thumb
            }
        }
        split_pane &split_panel(key: "split_panel", w: 220px, h: 50px, default_value: 0.65) {
            frame() as part first
            frame &divider(key: "divider", w: 4px, a11y_label: "Primary pane") as part handle
            frame() as part second
        }
    }
}
"##;

const INSPECTOR: &str = r#"@fret(1)

import "@fret_ui/studio/themes/dark.fret"

import { PropertyInspector } from "@fret_ui/studio/components/workbench_inspector.fret"

extern readonly driven: Bool

export component Main() {
    PropertyInspector(model: { groups: [{ id: 1u64, label: "Physics", fields: [{
        id: 2u64,
        label: "Mass",
        status: { overridden: true, keyframed: true, driven: driven, read_only: true,
                  reason: "Locked by permissions" },
        channels: [{ id: 3u64, label: "", value: 42.0, read_only: true,
                     reason: "Locked by permissions" }],
    }] }] })
}
"#;

const APP_EDITORS: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Field, NumberField } from "@fret_ui/app/components/field.fret"

import { Fieldset } from "@fret_ui/app/components/fieldset.fret"

import { Form } from "@fret_ui/app/components/form.fret"

import { PasswordInput } from "@fret_ui/app/components/password_input.fret"

import { Slider } from "@fret_ui/app/components/slider.fret"

import { TextArea } from "@fret_ui/app/components/text_area.fret"

state quantity: Int = 2

state ratio: Number = 5.0

state password: Secret<String> = ""

state notes: String = "Notes"

export component Main() {
    Form(label: "Settings") {
        Fieldset(key: "fieldset") {
            NumberField(value: quantity, step: 1)
            Slider(value <=> ratio, max: 10)
            PasswordInput(label: "Password", value <=> password)
            Field(label: "", required: true) {
                TextArea(value: notes, label: "Notes", height: 48)
            }
        }
    }
}
"#;

fn mount(source: &'static str) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(source);
    let mut store = DataStore::new();
    let issue = store.path("issue");
    assert!(store.set(issue, "".into()));
    let driven = store.path("driven");
    assert!(store.set(driven, false.into()));
    let tags: Vec<_> = CONTROL_TAGS
        .iter()
        .copied()
        .chain([fret_inspector::ModelInspectorParts::TAG_SPEC])
        .collect();
    let mut ui =
        FretTester::mount_with_store(blueprint, "Main", (350.0, 380.0), &tags, store).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn key(ui: &mut FretTester, key: KeyCode) {
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Default::default()),
            repeat: false,
        })
        .consumed
    );
}

#[derive(Default)]
struct Replay {
    bridge: Accessibility,
    text: TextLayoutCache,
    consumer: Option<Tree>,
}

impl Replay {
    fn update(&mut self, ui: &FretTester) {
        if self.consumer.is_none() {
            self.bridge.set_active(true);
        }
        for update in self.bridge.update(
            &ui.tree,
            ui.root(),
            &mut self.text,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        ) {
            if let Some(tree) = &mut self.consumer {
                tree.update_and_process_changes(update, &mut IgnoreChanges);
            } else {
                self.consumer = Some(Tree::new(update, true));
            }
        }
    }

    fn node<'a>(&'a self, ui: &FretTester, key: &str) -> NodeRef<'a> {
        self.published(node(ui, key))
    }

    fn published(&self, node: fret_core::NodeId) -> NodeRef<'_> {
        let id = self.bridge.published_id(node).unwrap();
        self.consumer
            .as_ref()
            .unwrap()
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap_or_else(|| panic!("no AccessKit node for {node:?}"))
    }
}

#[test]
fn form_feedback_keeps_an_active_submit_stable_during_consumer_replay() {
    for source in [OFFICIAL, INDEPENDENT] {
        let mut ui = mount(source);
        let mut replay = Replay::default();
        replay.update(&ui);
        let form = replay.node(&ui, "form");
        assert_eq!(form.data().role(), Role::Form);
        let form_control = ui.base.control(node(&ui, "form")).unwrap();
        let label = ui
            .base
            .state(form_control)
            .unwrap()
            .part(PartId("label"))
            .unwrap();
        assert_eq!(
            ui.tree.find_by_key(label, "heading"),
            Some(node(&ui, "heading"))
        );
        assert_eq!(
            form.data().labelled_by(),
            [replay.bridge.published_id(label).unwrap()]
        );
        let input_node = node(&ui, "input");
        let input_occupant = ui.tree.occupant_id(input_node);
        let input_id = replay.node(&ui, "input").id();
        assert!(replay.node(&ui, "input").data().is_required());
        let save = ui
            .base
            .state(form_control)
            .unwrap()
            .part(PartId("trigger"))
            .unwrap();
        let bounds = ui.tree.visual_bounds(save).unwrap();
        let point = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        let issue = ui.store.find_path("issue").unwrap();
        for (message, submitted) in [("The title is already used", false), ("", true)] {
            let blurred_editor = ui.tree.focused() == Some(input_node);
            ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
            assert!(ui.store.set(issue, message.into()));
            ui.pump(Duration::ZERO).unwrap();
            assert_eq!(ui.tree.visual_bounds(save), Some(bounds));
            assert_eq!(node(&ui, "input"), input_node);
            assert_eq!(ui.tree.occupant_id(input_node), input_occupant);
            replay.update(&ui);
            let editor = replay.node(&ui, "input");
            if blurred_editor {
                // Blurring an active text session advances DocRevision to revoke stale actions.
                assert_ne!(editor.id(), input_id);
            } else {
                // Pure validation feedback must not rotate the idle editor's AccessKit exposure.
                assert_eq!(editor.id(), input_id);
            }
            assert!(!editor.data().described_by().is_empty());
            assert_eq!(
                editor.data().invalid() == Some(accesskit::Invalid::True),
                !submitted
            );
            assert_eq!(editor.data().error_message().is_none(), submitted);
            if source == OFFICIAL && !submitted {
                assert_eq!(replay.node(&ui, "field_error").data().role(), Role::Alert);
            }
            ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
            let actions = ui.take_output().actions;
            assert_eq!(
                actions
                    .iter()
                    .filter(|action| matches!(action, UiAction::Trigger { action, .. }
                if ui.store.action_interner().resolve(*action) == Some("save")))
                    .count(),
                usize::from(submitted)
            );
        }
    }
}

#[test]
fn app_input_submits_against_the_editor_even_with_a_prefix_control() {
    let mut ui = mount(OFFICIAL);
    let input = node(&ui, "input");
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, input));
    assert!(ui.tree.set_text_selection_utf16(input, [0, 6]));
    key(&mut ui, KeyCode::Backspace);
    ui.pump(Duration::ZERO).unwrap();

    let form = ui.base.control(node(&ui, "form")).unwrap();
    let submit = ui
        .base
        .state(form)
        .unwrap()
        .part(PartId("trigger"))
        .unwrap();
    let bounds = ui.tree.visual_bounds(submit).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, point));
    }
    assert!(
        !ui.take_output()
            .actions
            .iter()
            .any(|action| matches!(action, UiAction::Trigger { .. }))
    );
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(
        ui.tree.state_attr(input, "data-error-code"),
        Some("valueMissing")
    );
}

#[test]
fn app_custom_field_error_replaces_default_text_in_the_alert() {
    let ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Field } from "@fret_ui/app/components/field.fret"

export component Main() {
    Field(error: "Default error") {
        fill error {
            text &custom_error("Custom error", key: "custom_error")
        }
        text_input &editor(h: 24px)
    }
}
"#,
    );
    let alert = node(&ui, "field_error");
    let custom = node(&ui, "custom_error");
    let bounds = ui.tree.bounds(alert).unwrap();
    let text = ui.tree.bounds(custom).unwrap();
    assert!(
        bounds.height >= 18.0 && bounds.height <= 24.0,
        "unexpected single-line feedback height: {} {:?}",
        bounds.height,
        ui.tree.style(custom)
    );
    assert!(text.y >= bounds.y && text.y < bounds.y + bounds.height);
    assert_eq!(ui.tree.children(alert), [custom]);
    let mut replay = Replay::default();
    replay.update(&ui);
    assert_eq!(replay.node(&ui, "field_error").data().role(), Role::Alert);
}

#[test]
fn dual_axis_and_split_publish_stable_independent_targets() {
    for source in [OFFICIAL, INDEPENDENT] {
        let mut ui = mount(source);
        let horizontal = ui
            .tree
            .bounds(node(&ui, "scroll_area_horizontal_track"))
            .unwrap();
        let vertical = ui.tree.bounds(node(&ui, "scroll_area_track")).unwrap();
        assert!(horizontal.x + horizontal.width <= vertical.x);
        assert!(vertical.y + vertical.height <= horizontal.y);

        if source == OFFICIAL {
            let viewport = node(&ui, "scroll_area_viewport");
            let root = ui.root();
            assert!(ui.tree.set_focus_in(root, viewport));
            key(&mut ui, KeyCode::PageDown);
            let [x, y] = ui.tree.scroll_offset(viewport);
            assert_eq!(x, 0.0);
            assert!(y > 0.0);
            ui.dispatch(InputEvent::KeyDown {
                stroke: KeyStroke::logical(
                    KeyCode::PageDown,
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                ),
                repeat: false,
            });
            let [x, after_y] = ui.tree.scroll_offset(viewport);
            assert!(x > 0.0);
            assert_eq!(after_y, y);
        }

        let split = ui.base.control(node(&ui, "split_panel")).unwrap();
        let expected_mode = if source == OFFICIAL {
            PortMode::TwoWay
        } else {
            PortMode::Local
        };
        assert_eq!(ui.base.state(split).unwrap().port().mode(), expected_mode);
        let divider = ui
            .base
            .state(split)
            .unwrap()
            .part(PartId("handle"))
            .unwrap();
        let root = ui.root();
        assert!(ui.tree.set_focus_in(root, divider));
        let mut replay = Replay::default();
        replay.update(&ui);
        let id = replay.published(divider).id();
        for accepted in [0.0, 0.65] {
            key(&mut ui, KeyCode::Enter);
            ui.pump(Duration::ZERO).unwrap();
            assert_eq!(
                ui.base.state(split).unwrap().accepted_value(),
                &UiValue::F64(accepted)
            );
            replay.update(&ui);
            let node = replay.published(divider);
            assert_eq!(node.id(), id);
            assert_eq!(node.data().role(), Role::Splitter);
            assert_eq!(node.data().label(), Some("Primary pane"));
            assert_eq!(node.data().numeric_value(), Some(accepted));
            assert!(ui.take_output().actions.is_empty());
        }
    }
}

#[test]
fn app_composite_editors_register_and_text_area_keeps_its_label() {
    let ui = mount(APP_EDITORS);
    let mut replay = Replay::default();
    replay.update(&ui);
    assert_eq!(replay.node(&ui, "form").data().label(), Some("Settings"));
    assert_eq!(
        replay.node(&ui, "number_input").data().role(),
        Role::SpinButton
    );
    assert_eq!(replay.node(&ui, "slider_thumb").data().role(), Role::Slider);
    assert!(
        !replay
            .node(&ui, "password_input")
            .data()
            .labelled_by()
            .is_empty()
    );
    let notes = replay.node(&ui, "text_area");
    assert_eq!(notes.data().role(), Role::MultilineTextInput);
    assert!(notes.data().is_required());
    assert!(!notes.data().labelled_by().is_empty());
    let fieldset = node(&ui, "fieldset");
    assert_eq!(ui.tree.state_attr(fieldset, "data-filled"), Some("true"));
}

#[test]
fn studio_numeric_row_is_focusable_and_distinguishes_driven_from_read_only() {
    let mut ui = mount(INSPECTOR);
    let surface = ui.root();
    let driven_path = ui.store.path("driven");
    let mut replay = Replay::default();
    let finder = Finder::Label("Mass").and(Finder::Role(
        fret_core::semantics::SemanticsRole::SpinButton,
    ));
    let [editor] = finder.find(&ui.snapshot()).try_into().unwrap();
    for driven in [false, true] {
        let _ = ui.store.set(driven_path, driven.into());
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(finder.find(&ui.snapshot()), [editor]);
        assert!(ui.tree.set_focus_in(surface, editor));
        replay.update(&ui);
        let id = replay.bridge.published_id(editor).unwrap();
        let spin = replay
            .consumer
            .as_ref()
            .unwrap()
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap();
        assert!(spin.data().is_read_only());
        assert!(!spin.data().is_disabled());
        assert_eq!(
            ui.tree.node_ids().any(|node| matches!(
                ui.tree.text_content(node),
                Some(fret_core::text::TextContent::Plain("Driven")),
            )),
            driven
        );
    }
}
