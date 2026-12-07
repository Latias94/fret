#![cfg(not(target_arch = "wasm32"))]

use std::{sync::Arc, time::Duration};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{self, Role, TreeId},
};
use fret_base::{CONTROL_TAGS, PartId, PortMode};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId, UiAction,
    input::PointerPhase, text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    asset::{
        AssetBytes, AssetProvider, AssetUri, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
};
use fret_test::FretTester;
use fret_ui_assets::BuiltinAssetProvider;

const OFFICIAL: &str = r#"
@fret(1)

import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/components/field.fret"
import "@fret-ui/app/components/form.fret"
import "@fret-ui/app/components/scroll_area.fret"
import "@fret-ui/studio/components/split_panel.fret" as studio
theme dark @theme(palette: "dark") {
    import "@fret-ui/studio/themes/dark.fret" as studio
}
extern issue: String = "issue"
state title: String = "Origin"
action save() = "save"
template Main {
    box {
        width: 350px
        height: 380px
        flex-direction: "column"
        gap: 10px
        Form(show_submit: true) {
            on submit => emit save()
            slot label {
                text &heading {
                    key: "heading"
                    value: "Project settings"
                }
            }
            Input(label: "Title", description: "Public title", error: issue, value <=> title, required: true) {
                slot prefix {
                    toggle &prefix_toggle {
                        default-value: true
                        disabled: true
                        box @part(trigger) {
                            width: 18px
                            height: 18px
                        }
                    }
                }
            }
        }
        ScrollArea(orientation: "both", visibility: "always") {
            root { width: 220px; height: 95px }
            box {
                width: 460px
                height: 280px
                flex-shrink: 0
            }
        }
        studio::SplitPanel(default_ratio: 0.65, reset_ratio: 0) {
            root { width: 220px; height: 50px }
            slot first {
                text {
                    value: "Primary"
                }
            }
            slot second {
                text {
                    value: "Secondary"
                }
            }
        }
    }
}
"#;

const INDEPENDENT: &str = r##"
@fret(1)

extern issue: String = "issue"
state title: String = "Origin"
action save() = "save"
template Main {
    box {
        width: 350px
        height: 380px
        flex-direction: "column"
        gap: 10px
        form &form {
            key: "form"
            on submit => emit save()
            flex-direction: "column"
            text &heading @part(label) {
                key: "heading"
                value: "Project settings"
                height: 20px
            }
            field &field {
                key: "field"
                error: issue
                required: true
                flex-direction: "column"
                text @part(label) {
                    value: "Title"
                    height: 20px
                }
                box @part(input) {
                    height: 30px
                    text_input &input {
                        key: "input"
                        value <=> title
                        described-by: "#help"
                        width: 180px
                        height: 30px
                    }
                }
                text &help {
                    key: "help"
                    value: "Public title"
                    height: 20px
                }
                text &field_error @part(error) {
                    key: "field_error"
                    value: ""
                    height: 20px
                }
            }
            button &form_submit @part(trigger) {
                value: "Submit"
                width: 130px
                height: 28px
            }
        }
        scroll_area &scroll_area {
            key: "scroll_area"
            width: 220px
            height: 95px
            scroll_view @part(viewport) {
                width: 220px
                height: 95px
                scroll-axis: "both"
                box {
                    width: 460px
                    height: 280px
                    flex-shrink: 0
                }
            }
            box &scroll_area_track @part(vertical-track) {
                key: "scroll_area_track"
                width: 10px
                box @part(vertical-thumb) {
                    width: 10px
                }
            }
            box &scroll_area_horizontal_track @part(horizontal-track) {
                key: "scroll_area_horizontal_track"
                height: 10px
                box @part(horizontal-thumb) {
                    height: 10px
                }
            }
        }
        split_pane &split_panel {
            key: "split_panel"
            width: 220px
            height: 50px
            default-value: 0.65
            box @part(first)
            box &divider @part(handle) {
                key: "divider"
                width: 4px
                aria-label: "Primary pane"
            }
            box @part(second)
        }
    }
}
"##;

const INSPECTOR: &str = r#"
@fret(1)

import "@fret-ui/studio/themes/dark.fret"
import "@fret-ui/studio/components/workbench_inspector.fret"
template Main {
    PropertyInspector(row_status: { mass: { overridden: true, keyframed: true } })
}
"#;

const APP_EDITORS: &str = r#"
@fret(1)

import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/components/field.fret"
import "@fret-ui/app/components/fieldset.fret"
import "@fret-ui/app/components/form.fret"
import "@fret-ui/app/components/password_input.fret"
import "@fret-ui/app/components/slider.fret"
import "@fret-ui/app/components/text_area.fret"
state quantity: Int = 2
state ratio: Int = 5
state notes: String = "Notes"
template Main {
    Form(label: "Settings") {
        Fieldset() {
            NumberField(value: quantity, step: 1)
            Slider(value: ratio, max: 10)
            PasswordInput(label: "Password")
            Field(label: "", required: true) {
                TextArea(value: notes, label: "Notes", height: 48)
            }
        }
    }
}
"#;

fn mount(source: &'static str) -> FretTester {
    let builtin = BuiltinAssetProvider::new();
    let memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    let mut assets = CompositeAssetProvider::new(memory, builtin).unwrap();
    assets
        .primary_mut()
        .insert("family.fret", AssetBytes::Static(source.as_bytes()))
        .unwrap();
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut assets, &AssetUri::new("family.fret").unwrap()).unwrap()
    else {
        panic!("fixture must be embedded");
    };
    let mut store = DataStore::new();
    let issue = store.path("issue");
    assert!(store.set(issue, "".into()));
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

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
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

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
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
        let id = self.bridge.published_id(node(ui, key)).unwrap();
        self.consumer
            .as_ref()
            .unwrap()
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap_or_else(|| panic!("no AccessKit node for {key}"))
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
        r#"
        @fret(1)

        import "@fret-ui/app/themes/light.fret"
        import "@fret-ui/app/components/field.fret"
        template Main {
            Field(error: "Default error") {
                text_input &editor {
                    height: 24px
                }
                slot error {
                    text &custom_error {
                        key: "custom_error"
                        value: "Custom error"
                    }
                }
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
        "unexpected single-line feedback height: {}",
        bounds.height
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
        assert_eq!(ui.base.state(split).unwrap().port().mode(), PortMode::Local);
        let divider = node(&ui, "divider");
        let root = ui.root();
        assert!(ui.tree.set_focus_in(root, divider));
        let mut replay = Replay::default();
        replay.update(&ui);
        let id = replay.node(&ui, "divider").id();
        for accepted in [0.0, 0.65] {
            key(&mut ui, KeyCode::Enter);
            ui.pump(Duration::ZERO).unwrap();
            assert_eq!(
                ui.base.state(split).unwrap().accepted_value(),
                &UiValue::F64(accepted)
            );
            replay.update(&ui);
            let node = replay.node(&ui, "divider");
            assert_eq!(node.id(), id);
            assert_eq!(node.data().role(), Role::Splitter);
            assert_eq!(node.data().label(), Some("Primary pane"));
            assert_eq!(node.data().numeric_value(), Some(accepted));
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
    let inspector = node(&ui, "property-inspector");
    let surface = ui.root();
    let mut replay = Replay::default();
    let object = |fields: &[(&str, UiValue)]| {
        UiValue::Object(Arc::new(
            fields
                .iter()
                .map(|(key, value)| ((*key).into(), value.clone()))
                .collect(),
        ))
    };
    for driven in [false, true] {
        let channel = object(&[
            ("id", "mass/value".into()),
            ("label", "".into()),
            ("value", object(&[("Same", 42.0.into())])),
            ("editable", false.into()),
            ("read_only_reason", "Locked by permissions".into()),
            ("driven", driven.into()),
        ]);
        let unavailable = object(&[("Unavailable", "Unavailable".into())]);
        let scalar = object(&[
            ("id", "mass/scalar".into()),
            ("kind", "unavailable".into()),
            ("number", unavailable.clone()),
            ("boolean", unavailable.clone()),
            ("text", unavailable),
            ("choices", UiValue::List([].into())),
            ("editable", false.into()),
            ("driven", false.into()),
            ("read_only_reason", UiValue::Null),
        ]);
        let row = object(&[
            ("scalar", scalar),
            ("id", "mass".into()),
            ("label", "Mass".into()),
            ("channels", UiValue::List([channel].into())),
        ]);
        assert!(
            ui.with_mount(|_, store, _, mount| mount.publish_typed_controller_output(
                store,
                inspector,
                "rows",
                &UiValue::List([row].into()),
            ))
            .unwrap()
        );
        ui.pump(Duration::ZERO).unwrap();
        let editor = node(&ui, "input");
        assert!(ui.tree.set_focus_in(surface, editor));
        replay.update(&ui);
        let spin = replay.node(&ui, "input");
        assert_eq!(spin.data().role(), Role::SpinButton);
        assert!(spin.data().is_read_only());
        assert!(!spin.data().is_disabled());
        assert_eq!(ui.tree.find_by_key(surface, "keyframe").is_some(), driven);
        if driven {
            assert_eq!(
                replay.node(&ui, "keyframe").data().label(),
                Some("Driven Mass")
            );
        }
        let animation = replay.node(&ui, "animation-status");
        assert_eq!(
            animation.data().label(),
            Some(if driven {
                "Mass: Driven"
            } else {
                "Mass: Animated"
            })
        );
    }
}
