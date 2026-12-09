#![cfg(not(target_arch = "wasm32"))]

use fret_core::EventKind;
use std::sync::Arc;

use accesskit::{Action, ActionData, ActionRequest, Node, NodeId as AccessId, TreeId, TreeUpdate};
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_base::BaseRuntime;
use fret_core::{
    ActionId, ChangeSource, CommitPolicy, EditMode, EditPhase, NodeId, NodeKind, NodeStyle, PathId,
    UiAction, UiTree, UiValue, WriteBinding,
    behaviors::{Layer, LayerKind, PlacementTarget},
    layout::{Length, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsNode, SemanticsNumeric},
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{DataStore, frame::SurfaceFrameInput, parse_blueprint, patch::MountedBlueprint};
use fret_host::{
    SurfaceId,
    a11y::{Accessibility, GraftTarget},
    session::{HostApp, HostedSurface},
};
use fret_render::{Rect, UiSurface};

#[track_caller]
fn access_id(bridge: &Accessibility, id: NodeId) -> AccessId {
    bridge.published_id(id).expect("published AccessKit ID")
}

fn node(update: &TreeUpdate, id: AccessId) -> &Node {
    &update.nodes.iter().find(|(key, _)| *key == id).unwrap().1
}

fn spawn_box(tree: &mut UiTree) -> NodeId {
    tree.spawn(NodeKind::Box, NodeStyle::default())
}

fn spawn_input(tree: &mut UiTree, parent: NodeId, value: &str) -> NodeId {
    let input = tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(parent, input).unwrap();
    tree.set_text_input(input, Some(Default::default()));
    input
}

fn update(
    bridge: &mut Accessibility,
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
) -> TreeUpdate {
    let updates = bridge.update(
        tree,
        root,
        text,
        GraftTarget {
            tree_id: TreeId::ROOT,
            scale: 1.0,
        },
    );
    let [update]: [TreeUpdate; 1] = updates.try_into().unwrap();
    update
}

#[track_caller]
fn request(
    bridge: &Accessibility,
    id: NodeId,
    action: Action,
    data: Option<ActionData>,
) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: access_id(bridge, id),
        data,
    }
}

#[test]
fn replacement_chrome_preserves_pointer_focus_actions_and_accessibility() {
    use fret_core::{
        input::{PointerButton, PointerId, PointerPhase},
        layout::{LayoutPass, ViewportMetrics},
    };
    use fret_data::{DataStore, parse_blueprint};

    for (source, template, id) in [
        (
            r#"
@fret(1)

action select() = "select"
template TabRail {
    button &tab {
        key: "tab"
        value: "Document"
        class: "rail-tab"
        width: 80px
        height: 24px
        on click => emit select()
    }
}
"#,
            "TabRail",
            "tab",
        ),
        (
            r#"
                @fret(1)

                action select() = "select"
                template PanelBar {
                    box {
                        class: "panel-bar"
                        padding: 12px
                        box {
                            class: "button-wrap"
                            button &entry {
                                key: "entry"
                                value: "Document"
                                class: "panel-entry"
                                width: 120px
                                height: 36px
                                on click => emit select()
                            }
                        }
                    }
                }
                "#,
            "PanelBar",
            "entry",
        ),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = parse_blueprint(source)
            .unwrap()
            .compile(fret_base::CONTROL_TAGS)
            .unwrap()
            .mount(&mut tree, &mut store, template, Default::default())
            .unwrap();
        let root = mount.root();
        let tab = tree.find_by_key(root, id).unwrap();
        let mut text = TextLayoutCache::new();
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([400.0, 300.0])).with_text(&mut text, 1.0),
        );
        let button = tree.bounds(tab).unwrap();
        let point = [
            button.x + button.width * 0.5,
            button.y + button.height * 0.5,
        ];
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let _ = tree.dispatch(root, phase.at(PointerId::Mouse, point), Default::default());
        }
        assert_eq!(tree.focused(), Some(tab));
        let actions = store.drain_actions(&mut tree);
        assert!(matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == tab));

        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let projected = update(&mut bridge, &tree, root, &mut text);
        assert_eq!(projected.focus, access_id(&bridge, tab));
        assert_eq!(
            node(&projected, access_id(&bridge, tab)).role(),
            accesskit::Role::Button
        );
    }
}

#[test]
fn property_row_custom_slot_keeps_the_control_labelled() {
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    use fret_data::asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    };
    use fret_ui_assets::BuiltinAssetProvider;

    let source = br#"
        @fret(1)
        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/property_row.fret"
        template Inspector {
            PropertyRow(label: "Exposure") {
                slot label { text &custom_label { key: "custom_label"; value: "EV" } }
                slot control(label_ref) { text_input &editor { key: "editor"; labelled-by: label_ref } }
            }
        }
        "#;
    let entry = AssetUri::new("property-row-test.fret").unwrap();
    let mut sources = MemoryAssetProvider::default();
    sources
        .insert(entry.as_str(), AssetBytes::Static(source))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(sources, BuiltinAssetProvider::new()).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &entry).unwrap() else {
        panic!("expected ready property row blueprint");
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = blueprint
        .compile(fret_base::CONTROL_TAGS)
        .unwrap()
        .mount(&mut tree, &mut store, "Inspector", Default::default())
        .unwrap();
    let root = mount.root();
    let column = mount
        .live_nodes()
        .find(|&node| mount.part(node) == Some("label-column"))
        .unwrap();
    let custom = tree.find_by_key(root, "custom_label").unwrap();
    let editor = tree.find_by_key(root, "editor").unwrap();
    assert_eq!(tree.parent(custom), Some(column));
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([300.0, 60.0])).with_text(&mut text, 1.0));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let projected = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&projected, access_id(&bridge, editor)).labelled_by(),
        [access_id(&bridge, column)]
    );
    assert_eq!(
        node(&projected, access_id(&bridge, column)).label(),
        Some("Exposure")
    );
}

#[derive(Default)]
struct SemanticHost {
    requests: Vec<SemanticActionRequest>,
    claim: bool,
    finish_gesture: bool,
    scroll_before_fallback: Option<(NodeId, [f32; 2])>,
}

impl HostApp for SemanticHost {
    fn handle_semantic_action(
        &mut self,
        _: SurfaceId,
        ui: &mut HostedSurface,
        action: SemanticActionRequest,
    ) -> bool {
        self.requests.push(action);
        if self.finish_gesture {
            ui.tree.reset_interactive_state(action.target);
        }
        if let Some((viewport, offset)) = self.scroll_before_fallback.take() {
            assert!(ui.tree.set_scroll_offset(viewport, offset));
        }
        self.claim
    }
}

struct HostedAccessibility {
    ui: HostedSurface,
    mount: MountedBlueprint,
    bridge: Accessibility,
    text: TextLayoutCache,
}

impl HostedAccessibility {
    fn new(body: &str) -> Self {
        Self::with_actions("", body)
    }

    fn with_actions(actions: &str, body: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut controls = BaseRuntime::default();
        let source = format!("@fret(1)\n{actions}\ntemplate Surface {{ col {{ {body} }} }}");
        let mount = controls
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(&source).unwrap(),
                "Surface",
                Default::default(),
            )
            .unwrap();
        let root = mount.root();
        let mut text = TextLayoutCache::new();
        assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        Self {
            ui: HostedSurface::new(tree, store, controls, root),
            mount,
            bridge,
            text,
        }
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.ui.tree.key(node) == Some(key))
            .unwrap()
    }

    fn frame_input(&self, seconds: f32) -> SurfaceFrameInput {
        SurfaceFrameInput::new(
            self.ui.root,
            ViewportMetrics::new([320.0, 240.0]),
            1.0,
            seconds,
        )
    }

    fn tick(&mut self, seconds: f32) {
        self.ui
            .step(self.frame_input(seconds), &mut self.text, [&mut self.mount])
            .unwrap();
    }

    fn publish(&mut self) -> TreeUpdate {
        self.ui
            .layout(self.frame_input(0.0).render_surface(), &mut self.text);
        update(
            &mut self.bridge,
            &self.ui.tree,
            self.ui.root,
            &mut self.text,
        )
    }

    #[track_caller]
    fn send(&mut self, id: NodeId, action: Action, data: Option<ActionData>) {
        let mut app = SemanticHost::default();
        assert!(
            self.ui.accessibility_action(
                SurfaceId::ROOT,
                &mut app,
                &self.bridge,
                request(&self.bridge, id, action, data),
            ),
            "{action:?} was not handled for {id:?}; host requests: {:?}",
            app.requests
        );
    }

    fn assert_trigger(&mut self, target: NodeId, name: &str, argument: Option<&str>) {
        let actions = self.ui.store.drain_actions(&mut self.ui.tree);
        let [
            UiAction::Trigger {
                source,
                action,
                payload,
                source_kind: ChangeSource::Programmatic,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one {name} trigger, got {actions:?}");
        };
        assert_eq!(*source, target);
        assert_eq!(self.ui.store.action_interner().resolve(*action), Some(name));
        assert_eq!(payload.as_ref().and_then(UiValue::as_str), argument);
    }
}

struct IgnoreAccessibilityChanges;

impl TreeChangeHandler for IgnoreAccessibilityChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    fn node_removed(&mut self, _: &NodeRef) {}
}

#[test]
fn native_hold_click_wakes_an_idle_surface_and_confirms_once_after_a_tick() {
    let mut surface = HostedAccessibility::with_actions(
        "action seal()",
        r#"
        hold_button {
            hold-duration: 250ms
            on press => emit seal()
            box &trigger @part(trigger) { key: "trigger"; width: 100px; height: 34px; aria-label: "Seal" }
        }
        "#,
    );
    let trigger = surface.node("trigger");
    surface.tick(0.0);
    let snapshot = surface.publish();
    assert!(node(&snapshot, access_id(&surface.bridge, trigger)).supports_action(Action::Click));
    assert_eq!(
        surface.ui.wake_demand(0).demand,
        fret_core::WakeDemand::Parked
    );

    surface.send(trigger, Action::Click, None);
    assert_eq!(
        surface.ui.tree.state_attr(trigger, "data-state"),
        Some("holding")
    );
    assert_eq!(
        surface.ui.wake_demand(0).demand,
        fret_core::WakeDemand::ContinuousFrame
    );
    assert!(surface.ui.tree.pending_actions().is_empty());

    for _ in 0..4 {
        surface.tick(0.05);
        assert_eq!(
            surface.ui.wake_demand(0).demand,
            fret_core::WakeDemand::ContinuousFrame
        );
    }
    surface.tick(0.05);
    assert_eq!(
        surface.ui.tree.state_attr(trigger, "data-state"),
        Some("ready")
    );
    assert!(surface.ui.tree.pending_actions().is_empty());
    surface.publish();

    surface.send(trigger, Action::Click, None);
    surface.assert_trigger(trigger, "seal", None);
    assert_eq!(
        surface.ui.tree.state_attr(trigger, "data-state"),
        Some("idle")
    );
    surface.tick(0.25);
    assert_eq!(
        surface.ui.wake_demand(0).demand,
        fret_core::WakeDemand::Parked
    );
    assert!(surface.ui.tree.pending_actions().is_empty());
}

#[test]
fn native_edits_open_and_refilter_editable_collections_in_the_published_tree() {
    for kind in ["combobox", "autocomplete"] {
        let mut surface = HostedAccessibility::new(&format!(
            r#"
            {kind} {{
                text_input &editor @part(input) {{ key: "editor"; width: 160px; height: 24px; aria-label: "Tree species" }}
                box &popup @part(content) {{
                    key: "popup"
                    width: 160px
                    flex-direction: "column"
                    text &cedar @part(option) {{ key: "cedar"; value: "Cedar"; item-key: "cedar"; height: 24px }}
                    text &maple @part(option) {{ key: "maple"; value: "Maple"; item-key: "maple"; height: 24px }}
                }}
            }}
            "#,
        ));
        let editor = surface.node("editor");
        let popup = surface.node("popup");
        let cedar = surface.node("cedar");
        let maple = surface.node("maple");
        let mut consumer = Tree::new(surface.publish(), true);
        let editor_node = consumer
            .state()
            .node_by_tree_local_id(access_id(&surface.bridge, editor), TreeId::ROOT)
            .unwrap();
        assert_eq!(
            editor_node.role(),
            accesskit::Role::EditableComboBox,
            "{kind}"
        );
        assert_eq!(editor_node.data().is_expanded(), Some(false), "{kind}");
        assert!(editor_node.active_descendant().is_none(), "{kind}");
        assert!(
            editor_node.data().supports_action(Action::SetValue),
            "{kind}"
        );
        assert!(surface.bridge.published_id(popup).is_none(), "{kind}");

        surface.send(
            editor,
            Action::SetValue,
            Some(ActionData::Value("Cedar".into())),
        );
        consumer.update_and_process_changes(surface.publish(), &mut IgnoreAccessibilityChanges);
        let assert_results =
            |consumer: &Tree, bridge: &Accessibility, value: &str, active, filtered| {
                let editor_node = consumer
                    .state()
                    .node_by_tree_local_id(access_id(bridge, editor), TreeId::ROOT)
                    .unwrap();
                assert_eq!(editor_node.value().as_deref(), Some(value), "{kind}");
                assert_eq!(editor_node.data().is_expanded(), Some(true), "{kind}");
                let list = editor_node.controls().next().unwrap();
                assert_eq!(list.locate().0, access_id(bridge, popup), "{kind}");
                assert_eq!(list.role(), accesskit::Role::ListBox, "{kind}");
                let option = editor_node.active_descendant().unwrap();
                assert_eq!(option.locate().0, access_id(bridge, active), "{kind}");
                assert_eq!(option.role(), accesskit::Role::ListBoxOption, "{kind}");
                assert!(bridge.published_id(filtered).is_none(), "{kind}");
            };
        assert_results(&consumer, &surface.bridge, "Cedar", cedar, maple);
        let cedar_id = access_id(&surface.bridge, cedar);

        let editor_node = consumer
            .state()
            .node_by_tree_local_id(access_id(&surface.bridge, editor), TreeId::ROOT)
            .unwrap();
        assert!(
            editor_node
                .data()
                .supports_action(Action::ReplaceSelectedText)
        );
        let end = editor_node.data().text_selection().unwrap().focus;
        let selection = accesskit::TextSelection {
            anchor: accesskit::TextPosition {
                character_index: 0,
                ..end
            },
            focus: end,
        };
        surface.send(
            editor,
            Action::SetTextSelection,
            Some(ActionData::SetTextSelection(selection)),
        );
        consumer.update_and_process_changes(surface.publish(), &mut IgnoreAccessibilityChanges);
        surface.send(
            editor,
            Action::ReplaceSelectedText,
            Some(ActionData::Value("Maple".into())),
        );
        consumer.update_and_process_changes(surface.publish(), &mut IgnoreAccessibilityChanges);
        assert_results(&consumer, &surface.bridge, "Maple", maple, cedar);
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(cedar_id, TreeId::ROOT)
                .is_none()
        );
    }
}

#[test]
fn native_text_replacements_commit_and_invalidate_field_feedback() {
    for (action, replacement, expected) in [
        (Action::SetValue, "Updated", "Updated"),
        (Action::ReplaceSelectedText, " title", "Draft title"),
    ] {
        let mut surface = HostedAccessibility::new(
            r#"
            field &title { key: "title"; value <=> title using enter
                text_input &editor @part(input) { key: "editor"; width: 160px; height: 28px }
            }
            "#,
        );
        let path = surface.ui.store.path("title");
        assert!(surface.ui.store.set(path, UiValue::from("Draft")));
        surface.tick(0.0);
        let field = surface.node("title");
        let control = surface.ui.controls.control(field).unwrap();
        let editor = surface.node("editor");
        let validation = surface
            .ui
            .controls
            .begin_field_validation(&mut surface.ui.tree, control)
            .unwrap();
        assert!(surface.ui.tree.set_text_selection_utf16(editor, [5, 5]));
        surface.publish();

        surface.send(editor, action, Some(ActionData::Value(replacement.into())));

        assert_eq!(
            surface.ui.tree.state_attr(field, "data-dirty"),
            Some("true")
        );
        assert!(!surface.ui.controls.resolve_field_validation(
            &mut surface.ui.tree,
            validation,
            Ok(()),
        ));
        let actions: Vec<_> = surface.ui.tree.drain_actions().collect();
        assert!(actions.iter().any(|action| matches!(action,
            UiAction::SetPath { path: target, phase: EditPhase::Commit, mode: EditMode::Absolute(value), .. }
                if *target == path && value.as_str() == Some(expected)
        )), "{actions:?}");
    }
}

#[test]
fn native_number_field_set_value_commits_text_and_numeric_requests_as_edits() {
    for (data, pending_draft) in [
        (ActionData::Value("7".into()), false),
        (ActionData::NumericValue(7.0), false),
        (ActionData::Value("7".into()), true),
    ] {
        let mut surface = HostedAccessibility::new(
            r#"
            field &field { key: "field"
                box @part(input) {
                    drag_number &number { key: "number"
                        default-value: 1
                        min: 0
                        max: 10
                        text_input &editor @part(input) { key: "editor"; width: 160px; height: 28px }
                    }
                }
            }
        "#,
        );
        let field = surface.node("field");
        let editor = surface.node("editor");
        let field_control = surface.ui.controls.control(field).unwrap();
        let number = surface.ui.controls.control(surface.node("number")).unwrap();
        assert_eq!(
            surface.ui.controls.state(number).unwrap().accepted_value(),
            &UiValue::I64(1)
        );
        let validation = surface
            .ui
            .controls
            .begin_field_validation(&mut surface.ui.tree, field_control)
            .unwrap();
        let draft_revision = pending_draft.then(|| {
            let ui = &mut surface.ui;
            assert!(ui.tree.set_focus_in(ui.root, editor));
            assert!(ui.tree.set_text_selection_utf16(editor, [0, 1]));
            ui.controls.dispatch(
                &mut ui.tree,
                &mut ui.store,
                ui.root,
                fret_core::InputEvent::TextCommit("7".into()),
                Default::default(),
            );
            let edit = ui.tree.text_edit(editor).unwrap();
            assert_eq!(edit.draft(), "7");
            assert_eq!(
                ui.controls.state(number).unwrap().accepted_value(),
                &UiValue::I64(1)
            );
            edit.content_revision()
        });
        surface.publish();

        surface.send(editor, Action::SetValue, Some(data));

        assert_eq!(
            surface
                .ui
                .controls
                .state(number)
                .unwrap()
                .accepted_value()
                .as_f64(),
            Some(7.0)
        );
        assert_eq!(surface.ui.tree.text_edit(editor).unwrap().draft(), "7");
        if let Some(revision) = draft_revision {
            assert_eq!(
                surface
                    .ui
                    .tree
                    .text_edit(editor)
                    .unwrap()
                    .content_revision(),
                revision
            );
        }
        assert_eq!(
            surface.ui.tree.state_attr(field, "data-dirty"),
            Some("true")
        );
        assert!(!surface.ui.controls.resolve_field_validation(
            &mut surface.ui.tree,
            validation,
            Ok(())
        ));
    }
}

#[test]
fn native_select_click_delivers_the_closing_trigger_and_option_actions_once() {
    let mut surface = HostedAccessibility::with_actions(
        "action toggle_options()\naction pick_two()",
        r#"
        select &select {
            key: "select"
            default-value: "one"
            button &trigger @part(trigger) {
                key: "trigger"
                value: "Options"
                width: 100px
                height: 24px
                on click => emit toggle_options()
            }
            box @part(content) {
                width: 100px
                flex-direction: "column"
                button @part(option) { value: "One"; item-key: "one"; height: 24px }
                button &two @part(option) { key: "two"; value: "Two"; item-key: "two"; height: 24px; on click => emit pick_two() }
            }
        }
        "#,
    );
    let trigger = surface.node("trigger");
    let option = surface.node("two");
    surface.publish();
    surface.send(trigger, Action::Click, None);
    surface.assert_trigger(trigger, "toggle_options", None);
    assert!(
        surface
            .ui
            .tree
            .layers()
            .top_overlay(surface.ui.root)
            .is_some()
    );
    surface.publish();
    surface.send(trigger, Action::Click, None);
    surface.assert_trigger(trigger, "toggle_options", None);
    assert!(
        surface
            .ui
            .tree
            .layers()
            .top_overlay(surface.ui.root)
            .is_none()
    );

    surface.publish();
    surface.send(trigger, Action::Click, None);
    surface.assert_trigger(trigger, "toggle_options", None);
    surface.publish();
    surface.send(option, Action::Click, None);
    surface.assert_trigger(option, "pick_two", None);
    assert!(
        surface
            .ui
            .tree
            .layers()
            .top_overlay(surface.ui.root)
            .is_none()
    );
    let control = surface.ui.controls.control(surface.node("select")).unwrap();
    assert_eq!(
        surface
            .ui
            .controls
            .state(control)
            .unwrap()
            .accepted_value()
            .as_str(),
        Some("two")
    );
}

#[test]
fn native_listbox_option_click_selects_and_delivers_the_authored_action_once() {
    let mut surface = HostedAccessibility::with_actions(
        "action pick_two()",
        r#"
        listbox &list {
            default-value: "one"
            box @part(content) {
                width: 100px
                flex-direction: "column"
                button @part(option) { value: "One"; item-key: "one"; height: 24px }
                button &two @part(option) { key: "two"; value: "Two"; item-key: "two"; height: 24px; on click => emit pick_two() }
            }
        }
        "#,
    );
    let option = surface.node("two");
    surface.publish();
    surface.send(option, Action::Click, None);
    surface.assert_trigger(option, "pick_two", None);
    let snapshot = surface.publish();
    assert_eq!(
        node(&snapshot, access_id(&surface.bridge, option)).is_selected(),
        Some(true)
    );
}

#[test]
fn native_custom_palette_option_click_delivers_the_authored_action_once() {
    let mut surface = HostedAccessibility::with_actions(
        "action pick_command(String)",
        r#"
        command_palette &palette {
            authored-results: true
            button &trigger @part(trigger) { key: "trigger"; value: "Commands"; width: 100px; height: 24px }
            box @part(content) {
                width: 160px
                flex-direction: "column"
                text_input @part(input) { width: 160px; height: 24px }
                box @part(results) {
                    button &run @part(option) {
                        key: "run"
                        value: "Run"
                        item-key: "run"
                        on click => emit pick_command("run")
                        height: 24px
                    }
                }
            }
        }
        "#,
    );
    let trigger = surface.node("trigger");
    let option = surface.node("run");
    surface.publish();
    surface.send(trigger, Action::Click, None);
    let snapshot = surface.publish();
    assert!(node(&snapshot, access_id(&surface.bridge, option)).supports_action(Action::Click));
    surface.send(option, Action::Click, None);
    surface.assert_trigger(option, "pick_command", Some("run"));
}

#[test]
fn native_show_context_menu_opens_and_relocates_the_same_menu() {
    let mut surface = HostedAccessibility::new(
        r#"
        box &spacer { key: "spacer"; height: 24px; flex-shrink: 0 }
        context_menu {
            width: 180px
            height: 40px
            box &trigger @part(trigger) { key: "trigger"; width: 180px; height: 40px; aria-label: "Scene" }
            box &menu @part(content) {
                key: "menu"
                width: 110px
                height: 32px
                box @part(entry) { aria-label: "Rename"; width: 110px; height: 32px }
            }
        }
        "#,
    );
    let trigger = surface.node("trigger");
    let menu = surface.node("menu");
    let spacer = surface.node("spacer");
    let placement = |ui: &HostedSurface| {
        let mut menus = ui
            .tree
            .surface_layers(ui.root)
            .filter(|layer| layer.kind == LayerKind::Menu);
        let layer = menus.next().unwrap();
        assert_eq!(layer.root, menu);
        assert!(menus.next().is_none());
        layer.placement_target
    };
    let anchor = |ui: &HostedSurface| {
        let bounds = ui.tree.bounds(trigger).unwrap();
        Some(PlacementTarget::Point([bounds.x, bounds.y + bounds.height]))
    };
    let snapshot = surface.publish();
    assert!(
        node(&snapshot, access_id(&surface.bridge, trigger))
            .supports_action(Action::ShowContextMenu)
    );
    assert!(
        surface
            .ui
            .tree
            .layers()
            .top_overlay(surface.ui.root)
            .is_none()
    );
    let original_anchor = anchor(&surface.ui);
    surface.send(trigger, Action::ShowContextMenu, None);
    assert_eq!(placement(&surface.ui), original_anchor);

    surface
        .ui
        .tree
        .node_mut(spacer)
        .unwrap()
        .edit_style(|style| style.height = Length::Px(64.0))
        .unwrap();
    surface.tick(0.0);
    surface.publish();
    let new_anchor = anchor(&surface.ui);
    assert_ne!(new_anchor, original_anchor);
    assert_eq!(placement(&surface.ui), original_anchor);
    surface.send(trigger, Action::ShowContextMenu, None);
    assert_eq!(placement(&surface.ui), new_anchor);
}

#[test]
fn native_context_menu_routes_from_the_requested_row_to_its_outliner_handler() {
    use fret_core::{ContextTag, SeatId, semantics::SemanticsRole};

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let outliner = spawn_box(&mut tree);
    let row = spawn_box(&mut tree);
    let focus = spawn_box(&mut tree);
    tree.append_child(root, outliner).unwrap();
    tree.append_child(outliner, row).unwrap();
    tree.append_child(root, focus).unwrap();
    for (id, bounds) in [
        (root, Rect::new(0.0, 0.0, 200.0, 140.0)),
        (outliner, Rect::new(4.0, 8.0, 180.0, 60.0)),
        (row, Rect::new(12.0, 20.0, 120.0, 24.0)),
        (focus, Rect::new(4.0, 80.0, 180.0, 40.0)),
    ] {
        tree.node_mut(id).unwrap().set_bounds(bounds).unwrap();
    }
    tree.node_mut(row)
        .and_then(|mut node| node.set_semantics(Some(SemanticsNode::new(SemanticsRole::TreeItem))))
        .unwrap();
    tree.set_event_actions(outliner, &[(EventKind::ContextMenu, ActionId(17))]);
    tree.set_key_context(outliner, Some(ContextTag("Outliner".into())));
    tree.set_command_entity(outliner, Some(UiValue::I64(1)));
    tree.set_command_entity(row, Some(UiValue::I64(73)));
    tree.node_mut(focus)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
        .unwrap();
    assert!(tree.set_focus_in(root, focus));

    let mut ui = HostedSurface::new(tree, Default::default(), BaseRuntime::default(), root);
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let snapshot = update(&mut bridge, &ui.tree, root, &mut text);
    assert!(node(&snapshot, access_id(&bridge, row)).supports_action(Action::ShowContextMenu));
    assert!(ui.accessibility_action(
        SurfaceId::ROOT,
        &mut SemanticHost::default(),
        &bridge,
        request(&bridge, row, Action::ShowContextMenu, None),
    ));

    let [
        UiAction::Trigger {
            source,
            action: ActionId(17),
            seat: SeatId::PRIMARY,
            point: Some(point),
            surface,
            command_context: Some(context),
            ..
        },
    ] = ui.tree.pending_actions()
    else {
        panic!(
            "expected a context menu request: {:?}",
            ui.tree.pending_actions()
        );
    };
    assert_eq!(*source, outliner);
    assert_eq!(*point, [12.0, 44.0]);
    assert_eq!(*surface, ui.surface_origin());
    assert_eq!(context.target(), row);
    assert_eq!(context.focus(), Some(focus));
    assert_eq!(context.entity(), Some(&UiValue::I64(73)));
    assert_eq!(context.tags(), &[ContextTag("Outliner".into())]);
}

#[test]
fn the_host_remeasures_intrinsic_text_after_a_font_change() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Text("Hello world".into()), NodeStyle::default());
    let mut ui = HostedSurface::new(
        tree,
        fret_data::DataStore::new(),
        BaseRuntime::default(),
        root,
    );
    let mut text = TextLayoutCache::new();
    let surface = UiSurface::ScreenOverlay {
        width: 400.0,
        height: 80.0,
        scale_factor: 1.0,
    };
    let register = |cache: &mut TextLayoutCache, bytes: &'static [u8]| {
        let fonts = cache.font_collection_mut();
        fonts.clear();
        let family = fonts.register_fonts(Blob::new(Arc::new(bytes)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            family.into_iter().map(|(id, _)| id),
        );
    };
    register(&mut text, ttf_noto_sans::REGULAR);
    ui.layout(surface, &mut text);
    let original = ui.tree.bounds(root).unwrap().width;
    assert!(original > 0.0);
    ui.tree.clear_dirty();
    let mut cursor = ui.tree.subscribe_a11y();
    text.font_collection_mut().clear();
    ui.layout(surface, &mut text);
    assert!((ui.tree.bounds(root).unwrap().width - original).abs() > 0.5);
    assert!(cursor.pull(&ui.tree).unwrap().any(|(id, _)| id == root));

    let revision = text.font_db_rev();
    text = TextLayoutCache::new();
    text.font_collection_mut().clear();
    register(&mut text, ttf_noto_sans::REGULAR);
    assert_eq!(text.font_db_rev(), revision);
    ui.layout(surface, &mut text);
    assert_eq!(ui.tree.bounds(root).unwrap().width, original);
}

#[test]
fn host_gets_first_claim_before_all_bound_widget_actions() {
    use SemanticsActions as A;
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.actions = A::all();
                node.numeric = Some(SemanticsNumeric {
                    value: 5.0,
                    min: 0.0,
                    max: 10.0,
                    step: 1.0,
                });
            })))
        })
        .unwrap();
    tree.set_event_actions(
        root,
        &[
            (EventKind::Click, ActionId(1)),
            (EventKind::Expand, ActionId(2)),
            (EventKind::Collapse, ActionId(3)),
        ],
    );
    tree.set_write_bindings(
        root,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit: CommitPolicy::Change,
            },
        )],
    );
    let mut ui = HostedSurface::new(tree, Default::default(), BaseRuntime::default(), root);
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &ui.tree, root, &mut text);
    let mut app = SemanticHost::default();
    for (native, action, numeric, trigger) in [
        (Action::Click, A::ACTIVATE, None, Some(ActionId(1))),
        (Action::SetValue, A::SET_VALUE, Some(10.0), None),
        (Action::Increment, A::INCREMENT, Some(6.0), None),
        (Action::Decrement, A::DECREMENT, Some(4.0), None),
        (Action::Expand, A::EXPAND, None, Some(ActionId(2))),
        (Action::Collapse, A::COLLAPSE, None, Some(ActionId(3))),
    ] {
        for claim in [true, false] {
            app.claim = claim;
            let data = (native == Action::SetValue).then_some(ActionData::NumericValue(100.0));
            assert!(ui.accessibility_action(
                SurfaceId(1),
                &mut app,
                &bridge,
                request(&bridge, root, native, data)
            ));
            assert_eq!(
                app.requests.pop(),
                Some(SemanticActionRequest {
                    target: root,
                    semantics_id: ui.tree.semantics_id(root),
                    action,
                    numeric
                })
            );
            let origin = ui.surface_origin();
            let mut actions = ui.tree.drain_actions();
            if !claim {
                if let Some(action) = trigger {
                    assert!(matches!(actions.next(), Some(UiAction::Trigger {
                        source, action: actual, payload: None, source_kind: ChangeSource::Programmatic, ..
                    }) if (source, actual) == (root, action)));
                } else {
                    assert!(matches!(actions.next(), Some(UiAction::SetPath {
                        source, path: PathId(7), mode: EditMode::Absolute(UiValue::F64(value)),
                        phase: EditPhase::Commit, source_kind: ChangeSource::Programmatic,
                        surface, channel: None, .. }) if source == root && surface == origin && Some(value) == numeric));
                }
            }
            assert!(actions.next().is_none());
        }
    }
    ui.tree.set_event_actions(root, &[]);
    assert!(!ui.accessibility_action(
        SurfaceId(1),
        &mut app,
        &bridge,
        request(&bridge, root, Action::Click, None)
    ));

    use fret_core::{PointerButton, PointerId, input::PointerCapture};
    assert!(ui.tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        target: root,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true
    }));
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(true));
    app.claim = true;
    app.finish_gesture = true;
    assert!(ui.accessibility_action(
        SurfaceId(1),
        &mut app,
        &bridge,
        request(&bridge, root, Action::Click, None)
    ));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
}

#[test]
fn accessibility_can_close_an_open_select_via_only_its_trigger() {
    let mut tree = UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut controls = BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            fret_data::parse_blueprint(
                r#"
    @fret(1)

    action activate_peer() = "peer"
    template Surface {
        box {
            width: 200px
            height: 140px
            flex-direction: "column"
            select {
                default-value: "One"
                button &trigger @part(trigger) {
                    key: "trigger"
                    value: "Options"
                    width: 80px
                    height: 24px
                }
                box @part(content) {
                    flex-direction: "column"
                    button @part(option) {
                        value: "One"
                        item-key: "One"
                    }
                    button @part(option) {
                        value: "Two"
                        item-key: "Two"
                    }
                }
            }
            button &peer {
                key: "peer"
                value: "Peer"
                on click => emit activate_peer()
                width: 80px
                height: 24px
            }
        }
    }
    "#,
            )
            .unwrap(),
            "Surface",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let menu = tree.find_by_key(root, "trigger").unwrap();
    let peer = tree.find_by_key(root, "peer").unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    ui.layout(
        UiSurface::ScreenOverlay {
            width: 200.0,
            height: 140.0,
            scale_factor: 1.0,
        },
        &mut text,
    );
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &ui.tree, root, &mut text);
    let mut app = SemanticHost::default();
    let menu_click = request(&bridge, menu, Action::Click, None);
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, menu_click.clone()));
    assert_eq!(
        ui.tree.layers().top_overlay(ui.root).unwrap().kind,
        LayerKind::Popover
    );
    update(&mut bridge, &ui.tree, root, &mut text);
    let peer_click = request(&bridge, peer, Action::Click, None);
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, peer_click));
    assert!(ui.tree.layers().top_overlay(ui.root).is_some());
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, menu_click));
    assert!(ui.tree.layers().top_overlay(ui.root).is_none());
    assert!(
        matches!(ui.store.drain_actions(&mut ui.tree).as_slice(), [UiAction::Trigger { source, .. }] if *source == peer)
    );
    assert_eq!(
        app.requests.iter().map(|r| r.target).collect::<Vec<_>>(),
        [menu, peer, menu]
    );
}

#[test]
fn host_and_default_scrollbar_handler_use_live_signed_offsets_between_frames() {
    let mut tree = UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut controls = BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            fret_data::parse_blueprint(
                r#"
    @fret(1)

    template Surface {
        box {
            scroll_bar &bar {
                orientation: "vertical"
                width: 140px
                height: 100px
                step: 40
                scroll_view &viewport @part(viewport) {
                    key: "viewport"
                    width: 120px
                    height: 100px
                    scroll-axis: "vertical"
                    flex-direction: "column-reverse"
                    box {
                        height: 200px
                        flex-shrink: 0
                    }
                }
                box @part(track) {
                    width: 14px
                    height: 100px
                    box &thumb @part(thumb) {
                        key: "thumb"
                        width: 14px
                        height: 12px
                        aria-label: "Scroll"
                    }
                }
            }
        }
    }
    "#,
            )
            .unwrap(),
            "Surface",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let viewport = tree.find_by_key(root, "viewport").unwrap();
    let bar = tree.find_by_key(root, "thumb").unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let mut text = TextLayoutCache::new();
    ui.layout(
        UiSurface::ScreenOverlay {
            width: 220.0,
            height: 180.0,
            scale_factor: 1.0,
        },
        &mut text,
    );
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &ui.tree, root, &mut text);
    assert_eq!(
        node(&first, access_id(&bridge, bar)).numeric_value(),
        Some(0.0)
    );
    assert_eq!(ui.tree.scroll_limit(viewport), [0.0, -100.0]);
    assert!(ui.tree.set_scroll_offset(viewport, [0.0, -80.0]));

    let mut app = SemanticHost {
        claim: true,
        ..Default::default()
    };
    for (claim, action, proposed, offset) in [
        (true, Action::Increment, -40.0, -80.0),
        (true, Action::Decrement, -100.0, -80.0),
        (false, Action::Increment, -40.0, -40.0),
        (false, Action::Decrement, -80.0, -80.0),
    ] {
        app.claim = claim;
        assert!(ui.accessibility_action(
            SurfaceId(1),
            &mut app,
            &bridge,
            request(&bridge, bar, action, None)
        ));
        assert_eq!(app.requests.pop().unwrap().numeric, Some(proposed));
        assert_eq!(ui.tree.scroll_offset(viewport), [0.0, offset]);
    }
    app.scroll_before_fallback = Some((viewport, [0.0, -60.0]));
    assert!(ui.accessibility_action(
        SurfaceId(1),
        &mut app,
        &bridge,
        request(&bridge, bar, Action::Increment, None),
    ));
    assert_eq!(app.requests.pop().unwrap().numeric, Some(-40.0));
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, -20.0]);
}

#[test]
fn modal_and_focus_scope_block_every_background_semantic_request() {
    use fret_core::behaviors::FocusScope;
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let field = spawn_input(&mut tree, root, "before");
    tree.node_mut(field)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.actions = SemanticsActions::all();
                node.numeric = Some(SemanticsNumeric {
                    value: 4.0,
                    min: 0.0,
                    max: 10.0,
                    step: 1.0,
                });
            })))
        })
        .unwrap();
    let trap = spawn_box(&mut tree);
    let inside = spawn_input(&mut tree, trap, "inside");
    tree.append_child(root, trap).unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), BaseRuntime::default(), root);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &ui.tree, root, &mut text);
    let selection = *node(&first, access_id(&bridge, field))
        .text_selection()
        .unwrap();
    let mut app = SemanticHost {
        claim: true,
        ..Default::default()
    };
    ui.tree.set_focus(Some(inside));
    ui.tree.set_focus_scope(
        trap,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    for modal in [false, true] {
        if modal {
            ui.tree
                .open_layer(
                    ui.root,
                    Layer::new(trap, LayerKind::Modal).with(|layer| {
                        layer.block_shortcuts = true;
                    }),
                )
                .unwrap();
        }
        for (action, data) in [
            (Action::Click, None),
            (Action::Focus, None),
            (Action::SetValue, Some(ActionData::Value("blocked".into()))),
            (Action::SetValue, Some(ActionData::NumericValue(9.0))),
            (
                Action::SetTextSelection,
                Some(ActionData::SetTextSelection(selection)),
            ),
            (
                Action::ReplaceSelectedText,
                Some(ActionData::Value("blocked".into())),
            ),
            (Action::Increment, None),
            (Action::Decrement, None),
            (Action::Expand, None),
            (Action::Collapse, None),
        ] {
            assert!(
                !ui.accessibility_action(
                    SurfaceId(1),
                    &mut app,
                    &bridge,
                    request(&bridge, field, action, data)
                ),
                "{action:?}"
            );
        }
        assert_eq!(ui.tree.focused(), Some(inside));
        assert_eq!(ui.tree.kind(field), Some(&NodeKind::Text("before".into())));
        assert!(ui.tree.pending_actions().is_empty());
        assert!(app.requests.is_empty());
    }
}
