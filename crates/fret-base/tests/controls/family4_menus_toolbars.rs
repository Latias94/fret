use std::time::Duration;

use fret_base::{BaseRuntime, ControlEvent, ControlInput, EditKey, PortDelta, WriteOutcome};
use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers,
    NavDirection, NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree,
    behaviors::{DismissReason, FocusScope, Interaction, LayerKind, PlacementTarget},
    input::InputDeviceId,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{HasPopup, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, patch::MountedBlueprint};

const SOURCE: &str = r#"
@fret(1)
action select_leaf() = "select_leaf"
extern one: Bool = "one"
extern two: Bool = "two"
extern show_two: Bool = "show_two"
extern first_open: Bool = "first_open"
extern second_open: Bool = "second_open"
extern third_open: Bool = "third_open"
extern dial_visible: Bool = "dial_visible"
extern replace_trigger: Bool? = "replace_trigger"
extern edit_open: Bool? = "edit_open"
action open_changed(Bool) = "open_changed"
action radio_changed(Bool) = "radio_changed"
component RequestedMenu(key: String, open: Bool) wraps headless::Menu {
    event open_change(Bool)
    menu(key: key, open: open) as export part entry { slot }
}
component RequestedContext(open: Bool) wraps headless::ContextMenu {
    event open_change(Bool)
    context_menu(key: "context", open: open, w: 240px, h: 50px) { slot }
}
component RequestedCheckbox(checked: Bool) wraps headless::MenuItemCheckbox {
    event change(Bool)
    menu_item_checkbox(key: "check", value: checked, a11y_label: "Remember files", h: 32px) as export part entry
}
component RequestedRadio(key: String, checked: Bool, label: String) wraps headless::MenuItemRadio {
    event change(Bool)
    menu_item_radio(key: key, value: checked, a11y_label: label, group: "mode", h: 28px) as export part entry
}
export component Main() {
    col &surface(key: "surface", w: 760px, h: 510px) {
        button &before(key: "before", value: "Before", w: 80px, h: 32px)
        menu_bar &bar(key: "bar", h: 32px) {
            row {
                menu &first(key: "first") as export part entry {
                    text &first_trigger(
                        "File",
                        hit: .opaque,
                        key: "first_trigger",
                        a11y_label: "File",
                        w: 88px,
                        h: 32px,
                    ) as export part trigger
                    col &first_panel(key: "first_panel", w: 132px, h: 100px) as export part content {
                        menu &second(key: "second") as export part entry {
                            row &second_trigger(
                                key: "second_trigger",
                                a11y_label: "Recent",
                                w: 132px,
                                h: 32px,
                            ) as export part trigger
                            col &second_panel(key: "second_panel", w: 132px, h: 96px) as export part content {
                                menu &third(key: "third") as export part entry {
                                    row &third_trigger(
                                        key: "third_trigger",
                                        a11y_label: "Projects",
                                        w: 132px,
                                        h: 32px,
                                    ) as export part trigger
                                    col &third_panel(
                                        key: "third_panel",
                                        w: 138px,
                                        h: 76px,
                                    ) as export part content {
                                        scroll_view &scroll(
                                            key: "scroll",
                                            w: 138px,
                                            h: 76px,
                                            axis: .y,
                                            focusable: false,
                                        ) {
                                            col(w: 138px) {
                                                menu_item &leaf(
                                                    key: "leaf",
                                                    a11y_label: "Open project",
                                                    h: 28px,
                                                ) as export part entry {
                                                    on select => emit select_leaf()
                                                }
                                                row &plain(
                                                    key: "plain",
                                                    a11y_label: "Open archive",
                                                    h: 28px,
                                                ) as export part entry
                                                row(h: 240px)
                                            }
                                        }
                                    }
                                }
                                row &other(key: "other", a11y_label: "Old", h: 32px) as export part item
                            }
                        }
                        menu_item_checkbox &check(
                            key: "check",
                            a11y_label: "Remember files",
                            w: 132px,
                            h: 32px,
                        ) as export part entry
                        row &disabled(
                            key: "disabled",
                            a11y_label: "Recent duplicates",
                            disabled: true,
                            w: 132px,
                            h: 32px,
                        ) as export part item
                    }
                }
                menu &edit(key: "edit") as export part entry {
                    text &edit_trigger(
                        "Edit",
                        hit: .opaque,
                        key: "edit_trigger",
                        a11y_label: "Edit",
                        w: 88px,
                        h: 32px,
                    ) as export part trigger
                    col &edit_panel(key: "edit_panel", w: 120px, h: 60px) as export part content {
                        menu_item_radio &one(
                            key: "one",
                            group: "mode",
                            a11y_label: "One",
                            value: one,
                            w: 120px,
                            h: 28px,
                        ) as export part entry
                        if show_two {
                            menu_item_radio &two(
                                key: "two",
                                group: "mode",
                                a11y_label: "Two",
                                value: two,
                                w: 120px,
                                h: 28px,
                            ) as export part entry
                        }
                    }
                }
            }
        }
        button &after(key: "after", value: "After", w: 80px, h: 32px)
        context_menu &context(key: "context", w: 240px, h: 50px) {
            row &context_trigger(
                key: "context_trigger",
                w: 240px,
                h: 50px,
                a11y_label: "Scene",
            ) as export part trigger
            row &context_panel(key: "context_panel", w: 110px, h: 32px) as export part content {
                row(a11y_label: "Rename", w: 110px, h: 32px) as export part entry
            }
        }
        if dial_visible {
            radial_menu &dial(key: "dial", w: 200px, h: 150px) {
                row &east(
                    key: "east",
                    item_key: "east",
                    a11y_label: "East",
                    offset_x: 151px,
                    offset_y: 62px,
                    w: 36px,
                    h: 26px,
                ) as export part item
                row &south(
                    key: "south",
                    item_key: "south",
                    a11y_label: "South",
                    offset_x: 82px,
                    offset_y: 111px,
                    w: 36px,
                    h: 26px,
                ) as export part item
                row &west(
                    key: "west",
                    item_key: "west",
                    a11y_label: "West",
                    offset_x: 13px,
                    offset_y: 62px,
                    w: 36px,
                    h: 26px,
                ) as export part item
                row &north(
                    key: "north",
                    item_key: "north",
                    a11y_label: "North",
                    offset_x: 82px,
                    offset_y: 13px,
                    w: 36px,
                    h: 26px,
                ) as export part item
            }
        }
        toolbar &toolbar(key: "toolbar", orientation: "vertical", w: 130px, h: 80px) {
            button &create(key: "create", value: "Create", h: 28px) as export part item
            button &delete(key: "delete", value: "Delete", h: 28px) as export part item
        }
    }
}
"#;

const CHECK_ITEM: &str = r#"menu_item_checkbox &check(
                            key: "check",
                            a11y_label: "Remember files",
                            w: 132px,
                            h: 32px,
                        ) as export part entry"#;

struct Ui {
    tree: UiTree,
    base: BaseRuntime,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    frame: u64,
}

impl Ui {
    fn new(source: &str) -> Self {
        let mut store = DataStore::new();
        for (key, value) in [
            ("one", true),
            ("two", true),
            ("show_two", true),
            ("first_open", false),
            ("second_open", false),
            ("third_open", false),
            ("dial_visible", true),
        ] {
            let path = store.path(key);
            assert!(store.set(path, value.into()));
        }
        for key in ["replace_trigger", "edit_open", "rtl"] {
            store.path(key);
        }
        let (base, tree, store, mount) = crate::common::mount(source, "Main", store);
        let mut ui = Self {
            tree,
            base,
            store,
            mount,
            text: TextLayoutCache::new(),
            frame: 0,
        };
        ui.pump(0);
        ui
    }

    fn pump(&mut self, millis: u64) {
        let elapsed = Duration::from_millis(millis);
        self.frame += 1;
        let _ = self.tree.tick_animations(elapsed.as_secs_f32());
        let _ = self.tree.advance_keymap_clock(elapsed);
        self.base
            .advance(&mut self.tree, &mut self.store, self.frame, elapsed);
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([760.0, 510.0])).with_text(&mut self.text, 1.0),
        );
        self.base.sync_layout(&mut self.tree);
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                crate::fixture::matches_key(&self.tree, &self.store, &self.mount, node, key)
            })
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn set(&mut self, key: &str, value: bool) {
        let path = self.store.path(key);
        let _ = self.store.set(path, value.into());
    }

    fn value(&self, control: &str) -> &UiValue {
        self.base
            .state(self.base.control(self.node(control)).unwrap())
            .unwrap()
            .accepted_value()
    }

    fn activate(&mut self, key: &str, seat: SeatId) -> Option<EditKey> {
        let target = self.node(key);
        let root = self.root();
        self.base.handle(
            &mut self.tree,
            &mut self.store,
            root,
            ControlInput {
                target,
                seat,
                source: ChangeSource::Gamepad,
                event: ControlEvent::Activate,
            },
        )
    }

    fn dispatch(&mut self, event: InputEvent) {
        let root = self.root();
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
        );
    }

    fn key(&mut self, key: KeyCode) {
        self.dispatch(crate::common::key_down(key));
    }

    fn center(&self, key: &str) -> [f32; 2] {
        crate::common::center(&self.tree, self.node(key))
    }

    fn hover(&mut self, key: &str) {
        self.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: self.center(key),
            delta: [0.0; 2],
        });
    }

    fn open(&self, panel: &str) -> bool {
        self.tree.layer_surface(self.node(panel)) == Some(self.root())
            && !self
                .tree
                .pseudo_state(self.node(panel))
                .contains(PseudoState::EXITING)
    }

    fn receipt(&mut self, menu: &str, open: bool) -> EditKey {
        self.take_receipt(menu, open)
            .unwrap_or_else(|| panic!("missing request {menu}={open}"))
    }

    fn take_receipt(&mut self, menu: &str, open: bool) -> Option<EditKey> {
        let root = self.node(menu);
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .iter()
            .find_map(|action| match action {
                UiAction::Trigger {
                    source,
                    payload: Some(UiValue::Bool(value)),
                    ..
                } if *source == root && *value == open => self.base.edit_key_for_action(action),
                _ => None,
            })
    }

    fn acknowledge(&mut self, key: EditKey, canonical: bool, revision: u64) -> bool {
        let accepted = self.base.acknowledge_write(
            &mut self.tree,
            &mut self.store,
            key,
            WriteOutcome::Accepted {
                canonical: canonical.into(),
                revision,
            },
        );
        self.pump(0);
        accepted
    }
}

fn controlled_bar_source() -> String {
    SOURCE
        .replace("menu &first(key: \"first\") as export part entry {", "RequestedMenu &first(key: \"first\", open: first_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)")
        .replace("menu &edit(key: \"edit\") as export part entry {", "RequestedMenu &edit(key: \"edit\", open: edit_open ?? false) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)")
}

#[test]
fn menubar_supersedes_pending_opens_and_honors_a_live_sibling_close_veto() {
    let source = controlled_bar_source();
    for newer_first in [false, true] {
        let mut ui = Ui::new(&source);
        ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
        let old = ui.receipt("first", true);
        ui.activate("edit_trigger", SeatId::PRIMARY).unwrap();
        let new = ui.receipt("edit", true);
        if newer_first {
            assert!(ui.acknowledge(new, true, 1));
            assert!(!ui.acknowledge(old, true, 1));
        } else {
            assert!(!ui.acknowledge(old, true, 1));
            assert!(ui.acknowledge(new, true, 1));
        }
        assert!(ui.open("edit_panel") && !ui.open("first_panel"));
        ui.key(KeyCode::Arrow(NavDirection::Left));
        let close = ui.receipt("edit", false);
        assert!(ui.acknowledge(close, true, 2));
        assert!(ui.open("edit_panel") && !ui.open("first_panel"));
        assert!(ui.take_receipt("first", true).is_none());
    }
}

#[test]
fn simultaneous_external_menubar_opens_admit_one_interactive_branch() {
    let mut ui = Ui::new(&controlled_bar_source());
    ui.set("first_open", true);
    ui.set("edit_open", true);
    ui.pump(0);
    assert_ne!(ui.open("first_panel"), ui.open("edit_panel"));
    let (active, candidate, active_panel, candidate_panel) = if ui.open("first_panel") {
        ("first", "edit", "first_panel", "edit_panel")
    } else {
        ("edit", "first", "edit_panel", "first_panel")
    };
    let item = ui.node(if active == "first" { "check" } else { "one" });
    assert!(ui.tree.set_focus_in(ui.root(), item));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    let close = ui.receipt(active, false);
    assert!(ui.acknowledge(close, true, 3));
    assert!(ui.open(active_panel) && !ui.open(candidate_panel));
    assert!(ui.take_receipt(candidate, true).is_none());
}

#[test]
fn readonly_open_menu_leaves_tab_escape_and_the_outside_pointer_available() {
    let source = SOURCE.replace(
        "menu &first(key: \"first\") as export part entry {",
        "menu &first(key: \"first\", open: first_open) as export part entry {",
    );
    let mut ui = Ui::new(&source);
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, ui.node("before")));
    ui.set("first_open", true);
    ui.pump(0);
    assert!(ui.open("first_panel"));
    assert_eq!(ui.tree.focused(), Some(ui.node("before")));
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("first_trigger")));
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("after")));
    ui.key(KeyCode::Escape);
    click_at(&mut ui, "before", PointerId::Mouse, PointerButton::Primary);
    assert_eq!(ui.tree.focused(), Some(ui.node("before")));
    assert!(ui.open("first_panel"));
}

fn click_at(ui: &mut Ui, key: &str, id: PointerId, button: PointerButton) {
    let point = ui.center(key);
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    ui.dispatch(InputEvent::PointerUp { id, button, point });
}

fn standalone_menu_source() -> String {
    SOURCE
        .replace("menu_bar &bar", "row &bar")
        .replace(
            "menu &first(key: \"first\") as export part entry",
            "menu &first(key: \"first\")",
        )
        .replace(
            "menu &edit(key: \"edit\") as export part entry",
            "menu &edit(key: \"edit\")",
        )
}

#[test]
fn standalone_menu_trigger_requests_one_trigger_toggle_close() {
    let source = standalone_menu_source().replace(
        "menu &first(key: \"first\")",
        "menu &first(key: \"first\", open <=> first_open)",
    );
    let mut ui = Ui::new(&source);
    ui.set("first_open", true);
    ui.pump(0);
    assert!(ui.open("first_panel"));

    click_at(
        &mut ui,
        "first_trigger",
        PointerId::Mouse,
        PointerButton::Primary,
    );
    let path = ui.store.path("first_open");
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let commits: Vec<_> = actions
        .iter()
        .filter(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )
        })
        .collect();
    assert!(
        matches!(
            commits.as_slice(),
            [UiAction::SetPath {
                path: actual,
                mode: EditMode::Absolute(UiValue::Bool(false)),
                reason: ChangeReason::TriggerToggle,
                source_kind: ChangeSource::Mouse,
                ..
            }] if *actual == path
        ),
        "{actions:?}"
    );
    let close = ui.base.edit_key_for_action(commits[0]).unwrap();
    ui.set("first_open", false);
    assert!(ui.acknowledge(close, false, ui.store.revision(path).unwrap()));
    assert!(!ui.open("first_panel"));
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn menubar_trigger_closes_on_press_and_stays_closed_on_release() {
    let mut ui = Ui::new(SOURCE);
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    click_at(&mut ui, "first_trigger", id, button);
    ui.pump(0);
    assert!(ui.open("first_panel"));

    let point = ui.center("first_trigger");
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    assert!(!ui.open("first_panel"));
    ui.dispatch(InputEvent::PointerUp { id, button, point });
    ui.pump(0);
    assert!(!ui.open("first_panel"));
    assert!(ui.tree.pointer_capture(id).is_none());
}

#[test]
fn standalone_root_trigger_closes_the_entire_submenu_chain() {
    let mut ui = Ui::new(&standalone_menu_source());
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    click_at(&mut ui, "first_trigger", id, button);
    ui.pump(0);
    for trigger in ["second_trigger", "third_trigger"] {
        ui.activate(trigger, SeatId::PRIMARY).unwrap();
        ui.pump(0);
    }
    let panels = ["first_panel", "second_panel", "third_panel"];
    assert!(panels.iter().all(|panel| ui.open(panel)));

    click_at(&mut ui, "first_trigger", id, button);
    ui.pump(0);
    assert!(panels.iter().all(|panel| !ui.open(panel)));
}

#[test]
fn checkbox_activation_closes_only_for_enter_or_an_explicit_override() {
    for (key, override_value, closed) in [
        (Some(KeyCode::Enter), None, true),
        (Some(KeyCode::NumpadEnter), None, true),
        (Some(KeyCode::Space), None, false),
        (None, None, false),
        (Some(KeyCode::Enter), Some(false), false),
        (Some(KeyCode::Space), Some(true), true),
        (None, Some(true), true),
    ] {
        let source = override_value.map_or_else(
            || SOURCE.to_owned(),
            |value| {
                SOURCE.replace(
                    "key: \"check\",",
                    &format!("key: \"check\", close_on_select: {value},"),
                )
            },
        );
        let mut ui = Ui::new(&source);
        ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
        ui.pump(0);
        if let Some(key) = key {
            assert!(ui.tree.set_focus_in(ui.root(), ui.node("check")));
            ui.key(key);
        } else {
            click_at(&mut ui, "check", PointerId::Mouse, PointerButton::Primary);
        }
        assert_eq!(ui.value("check"), &UiValue::Bool(true));
        assert_eq!(!ui.open("first_panel"), closed);
    }
}

#[test]
fn controlled_checkbox_closes_on_acceptance_and_stays_open_on_veto() {
    let source = SOURCE.replace(
        CHECK_ITEM,
        r#"RequestedCheckbox &check(checked: first_open) as export part entry = entry {
                        on change(value) => emit radio_changed(value)
                    }"#,
    );
    let mut ui = Ui::new(&source);
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    assert!(ui.tree.set_focus_in(ui.root(), ui.node("check")));
    ui.key(KeyCode::Enter);
    let vetoed = ui.receipt("check", true);
    assert!(ui.open("first_panel"));
    assert!(ui.acknowledge(vetoed, false, 1));
    assert!(ui.open("first_panel"));
    assert_eq!(ui.value("check"), &UiValue::Bool(false));
    ui.key(KeyCode::NumpadEnter);
    let accepted = ui.receipt("check", true);
    assert!(ui.open("first_panel"));
    assert!(ui.acknowledge(accepted, true, 2));
    assert!(!ui.open("first_panel"));
    assert_eq!(ui.value("check"), &UiValue::Bool(true));
}

#[test]
fn radio_enter_on_selected_item_closes_and_group_writes_back_the_loser() {
    let source = SOURCE
        .replace("value: one", "value <=> one")
        .replace("value: two", "value <=> two");
    let mut ui = Ui::new(&source);
    ui.set("one", true);
    ui.set("two", false);
    ui.pump(0);
    ui.activate("edit_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    assert!(ui.tree.set_focus_in(ui.root(), ui.node("one")));
    ui.key(KeyCode::Enter);
    assert!(!ui.open("edit_panel"));
    ui.activate("edit_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    assert!(ui.tree.set_focus_in(ui.root(), ui.node("two")));
    ui.key(KeyCode::Space);
    let one = ui.store.path("one");
    let two = ui.store.path("two");
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let receipt = |target, checked| {
        actions
            .iter()
            .find_map(|action| match action {
                UiAction::SetPath {
                    path,
                    phase: EditPhase::Commit,
                    mode: EditMode::Absolute(UiValue::Bool(value)),
                    ..
                } if *path == target && *value == checked => ui.base.edit_key_for_action(action),
                _ => None,
            })
            .unwrap()
    };
    let loser_key = receipt(one, false);
    let winner_key = receipt(two, true);
    assert_eq!(loser_key.tx, winner_key.tx);
    assert!(ui.acknowledge(winner_key, true, 10));
    assert_eq!(ui.value("one"), &UiValue::Bool(true));
    assert_eq!(ui.value("two"), &UiValue::Bool(false));
    ui.set("one", false);
    assert!(ui.acknowledge(loser_key, false, 11));
    ui.set("two", true);
    assert_eq!(ui.store.get(one), Some(&UiValue::Bool(false)));
    assert_eq!(ui.store.get(two), Some(&UiValue::Bool(true)));
    assert_eq!(ui.value("one"), &UiValue::Bool(false));
    assert!(ui.open("edit_panel"));
}

#[test]
fn context_target_preserves_child_tab_stop_and_ignores_primary_activation() {
    let source = SOURCE.replace("a11y_label: \"Scene\",\n            ) as export part trigger", "a11y_label: \"Scene\",\n            ) as export part trigger {\n                button &child(key: \"child\", value: \"Child\", w: 100px, h: 45px)\n            }");
    let mut ui = Ui::new(&source);
    assert!(ui.tree.set_focus_in(ui.root(), ui.node("after")));
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("child")));
    let target = ui.node("context_trigger");
    assert_ne!(
        ui.tree.semantic_node(target).unwrap().role,
        SemanticsRole::Button
    );
    assert!(
        !ui.tree
            .semantic_node(target)
            .unwrap()
            .actions
            .contains(SemanticsActions::ACTIVATE)
    );
    for key in [KeyCode::Enter, KeyCode::Space] {
        ui.key(key);
        assert!(!ui.open("context_panel"));
    }
    for pointer in [PointerId::Mouse, PointerId::Touch(1)] {
        click_at(&mut ui, "child", pointer, PointerButton::Primary);
        assert!(!ui.open("context_panel"));
    }
    assert!(ui.tree.set_focus_in(ui.root(), ui.node("child")));
    ui.key(KeyCode::ContextMenu);
    assert!(ui.open("context_panel"));
    let panel = ui.tree.semantic_node(ui.node("context_panel")).unwrap();
    assert_eq!(panel.labelled_by, Some(target));
}

#[test]
fn context_trigger_relocates_on_secondary_click_and_dismisses_on_primary_click() {
    let mut ui = Ui::new(SOURCE);
    let [x, y] = ui.center("context_trigger");
    let first = [x + 90.0, y];
    let second = [x - 90.0, y];
    let id = PointerId::Mouse;
    for point in [first, second] {
        let button = PointerButton::Secondary;
        ui.dispatch(InputEvent::PointerDown { id, button, point });
        ui.dispatch(InputEvent::PointerUp { id, button, point });
        ui.pump(0);
        assert!(ui.open("context_panel"));
        let layer = ui.tree.surface_layers(ui.root()).next().unwrap();
        assert_eq!(layer.placement_target, Some(PlacementTarget::Point(point)));
    }

    assert!(
        ui.tree
            .visual_bounds(ui.node("context_trigger"))
            .unwrap()
            .contains(first[0], first[1])
    );
    assert!(
        !ui.tree
            .visual_bounds(ui.node("context_panel"))
            .unwrap()
            .contains(first[0], first[1])
    );
    let button = PointerButton::Primary;
    let point = first;
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    assert!(ui.open("context_panel"));
    ui.dispatch(InputEvent::PointerUp { id, button, point });
    assert!(!ui.open("context_panel"));
    assert_eq!(ui.value("context"), &UiValue::Bool(false));
}

#[test]
fn anchor_only_context_menu_dismisses_without_activating_the_occluded_anchor() {
    let source = SOURCE
        .replace("context_menu &context(key: \"context\",", "context_menu &context(key: \"context\", open <=> first_open,")
        .replace(
            "action select_leaf()",
            "action anchor_click() = \"anchor_click\"\naction select_leaf()",
        )
        .replace(
            "a11y_label: \"Scene\",\n            ) as export part trigger",
            "a11y_label: \"Scene\",\n            ) as export part trigger { on click => emit anchor_click() }",
        );
    let mut ui = Ui::new(&source);
    let anchor = ui.node("context_trigger");
    assert!(ui.tree.set_focus_in(ui.root(), anchor));
    ui.set("first_open", true);
    ui.pump(0);
    assert!(ui.open("context_panel"));
    let menu = ui.tree.surface_layers(ui.root()).next().unwrap();
    assert_eq!(menu.anchor, Some(anchor));
    assert!(!menu.toggle_opener);
    assert!(!matches!(
        menu.placement_target,
        Some(PlacementTarget::Point(_))
    ));
    click_at(
        &mut ui,
        "context_trigger",
        PointerId::Mouse,
        PointerButton::Primary,
    );
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            ..
        },
        action @ UiAction::SetPath {
            phase: EditPhase::Commit,
            reason: ChangeReason::OutsidePress,
            mode: EditMode::Absolute(UiValue::Bool(false)),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected only an outside dismissal, got {actions:?}");
    };
    let close = ui.base.edit_key_for_action(action).unwrap();
    let path = ui.store.path("first_open");
    ui.set("first_open", false);
    assert!(ui.acknowledge(close, false, ui.store.revision(path).unwrap()));
    assert!(!ui.open("context_panel"));
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn read_only_context_menu_delegates_tab_and_shift_tab() {
    let source = SOURCE
        .replace(
            "action select_leaf()",
            "action dismiss_context() = \"dismiss_context\"\naction select_leaf()",
        )
        .replace("context_menu &context(key: \"context\",", "context_menu &context(key: \"context\", open: first_open,")
        .replace(
            "key: \"context_panel\", w: 110px, h: 32px) as export part content {\n                row(a11y_label: \"Rename\", w: 110px, h: 32px) as export part entry\n            }",
            "key: \"context_panel\", w: 110px, h: 32px) as export part content {\n                on dismiss => emit dismiss_context()\n                row(a11y_label: \"Rename\", w: 110px, h: 32px) as export part entry\n            }",
        );
    for shift in [false, true] {
        let mut ui = Ui::new(&source);
        ui.set("first_open", true);
        ui.pump(0);
        assert!(ui.open("context_panel"));
        let focused = ui.tree.focused();
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Tab,
                Modifiers {
                    shift,
                    ..Default::default()
                },
            ),
            repeat: false,
        });
        assert!(ui.open("context_panel"));
        assert_eq!(ui.tree.focused(), focused);
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == ui.node("context_panel"))
        );
    }
}

#[test]
fn a_submenu_outside_press_delegates_to_the_top_level_context_panel() {
    let mut ui = Ui::new(
        r#"
@fret(1)
extern first_open: Bool
action dismiss() = "dismiss"
export component Main() {
    row(w: 760px, h: 510px) {
        context_menu(open: first_open) {
            row(w: 100px, h: 30px) as export part trigger
            row(key: "context_panel", w: 130px, h: 30px) as export part content {
                on dismiss => emit dismiss()
                menu as export part entry {
                    row(key: "child_trigger", w: 130px, h: 30px) as export part trigger
                    row(key: "child_panel", w: 100px, h: 30px) as export part content
                }
            }
        }
    }
}
"#,
    );
    ui.set("first_open", true);
    ui.pump(0);
    assert!(ui.open("context_panel"));
    ui.activate("child_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    assert!(ui.open("child_panel"));
    let root = ui.root();
    let panel = ui.node("context_panel");
    let child = ui.node("child_panel");
    let point = [600.0, 400.0];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    let event = InputEvent::PointerUp { id, button, point };
    let snapshot = ui.base.capture_input(&ui.tree, &event);
    let mut response = ui.tree.dispatch(root, event.clone(), Default::default());
    ui.base.route_host_input(
        &mut ui.tree,
        &mut ui.store,
        root,
        &event,
        snapshot,
        &mut response,
    );
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    let [attempt] = attempts.as_slice() else {
        panic!("expected one dismissal receipt, got {attempts:?}");
    };
    assert_eq!(attempt.root, child);
    assert_eq!(attempt.reason, DismissReason::PointerDownOutside);
    assert!(
        ui.base
            .dismiss_attempt(&mut ui.tree, &mut ui.store, *attempt)
    );
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == panel));
    ui.pump(0);
    assert!(ui.open("context_panel") && ui.open("child_panel"));
    ui.set("first_open", false);
    ui.pump(0);
    assert!(!ui.open("context_panel") && !ui.open("child_panel"));
}

#[test]
fn delegated_tab_resumes_from_the_invoker_only_if_focus_is_unchanged() {
    let source = r#"
@fret(1)
extern first_open: Bool
action dismiss() = "dismiss"
export component Main() {
    col(w: 760px, h: 510px) {
        button(key: "before", value: "Before", w: 80px, h: 32px)
        context_menu(open: first_open) {
            row(key: "invoker", focusable: true, w: 100px, h: 32px) as export part trigger
            col(key: "panel", w: 130px, h: 80px) as export part content {
                on dismiss => emit dismiss()
                button(key: "inside_a", value: "One", h: 32px)
                button(key: "inside_b", value: "Two", h: 32px)
            }
        }
        button(key: "after", value: "After", w: 80px, h: 32px)
    }
}
"#;
    for (backwards, override_focus, initial, expected) in [
        (false, false, "before", "after"),
        (true, false, "after", "before"),
        (false, true, "before", "before"),
    ] {
        let mut ui = Ui::new(source);
        let root = ui.root();
        assert!(ui.tree.set_focus_in(root, ui.node(initial)));
        ui.set("first_open", true);
        ui.pump(0);
        assert!(ui.open("panel"));
        let inside = ui.node("inside_a");
        assert!(ui.tree.set_focus_in(root, inside));
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Tab,
                Modifiers {
                    shift: backwards,
                    ..Default::default()
                },
            ),
            repeat: false,
        });
        assert_eq!(ui.tree.focused(), Some(inside));
        assert!(ui.open("panel"));
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == ui.node("panel"))
        );
        if override_focus {
            assert!(ui.tree.set_focus_in(root, ui.node("inside_b")));
            assert!(ui.tree.set_focus_in(root, inside));
        }
        ui.set("first_open", false);
        ui.pump(0);
        assert!(!ui.open("panel"));
        assert_eq!(ui.tree.focused(), Some(ui.node(expected)));
    }
}

const DELEGATED_SUBMENU_SOURCE: &str = r#"
@fret(1)
extern first_open: Bool
extern second_open: Bool
extern show_two: Bool
extern third_open: Bool
action dismiss() = "dismiss"
export component Main() {
    col(w: 760px, h: 510px) {
        button(key: "before", value: "Before", w: 80px, h: 32px)
        if show_two { menu_item }
        menu(key: "menu", open <=> second_open) {
            row(key: "invoker", w: 100px, h: 32px) as export part trigger
            col(key: "panel", w: 130px, h: 64px) as export part content {
                if third_open {
                    menu(key: "child", open: first_open) as export part entry {
                        row(key: "submenu_trigger", w: 130px, h: 32px) as export part trigger
                        col(key: "submenu", w: 100px, h: 32px) as export part content {
                            on dismiss => emit dismiss()
                            menu_item(key: "inside", h: 32px) as export part entry
                        }
                    }
                }
            }
        }
        button(key: "after", value: "After", w: 80px, h: 32px)
    }
}
"#;

#[test]
fn accepting_submenu_only_dismissal_closes_the_writable_menu_and_continues_tab() {
    for shift in [false, true] {
        let mut ui = Ui::new(DELEGATED_SUBMENU_SOURCE);
        ui.set("show_two", false);
        ui.set("third_open", true);
        ui.set("second_open", true);
        ui.pump(0);
        ui.set("first_open", true);
        ui.pump(0);
        assert!(ui.open("panel") && ui.open("submenu"));
        let inside = ui.node("inside");
        assert!(ui.tree.set_focus_in(ui.root(), inside));
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Tab,
                Modifiers {
                    shift,
                    ..Default::default()
                },
            ),
            repeat: false,
        });
        assert!(ui.open("panel") && ui.open("submenu"));
        assert_eq!(ui.tree.focused(), Some(inside));
        assert!(
            matches!(ui.store.publish_frame(&mut ui.tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::Trigger { source, .. }] if *source == ui.node("submenu"))
        );

        ui.set("first_open", false);
        ui.pump(0);
        assert!(ui.open("panel") && !ui.open("submenu"));
        let path = ui.store.path("second_open");
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let close = actions
            .iter()
            .find(|action| {
                matches!(action,
                    UiAction::SetPath { path: target, phase: EditPhase::Commit,
                        mode: EditMode::Absolute(UiValue::Bool(false)), .. } if *target == path
                )
            })
            .unwrap_or_else(|| panic!("expected a parent close request, got {actions:?}"));
        let receipt = ui.base.edit_key_for_action(close).unwrap();
        ui.set("second_open", false);
        assert!(ui.acknowledge(receipt, false, ui.store.revision(path).unwrap()));
        ui.pump(0);
        assert!(!ui.open("panel"));
        assert_eq!(
            ui.tree.focused(),
            Some(ui.node(if shift { "before" } else { "after" }))
        );
    }
}

fn request_delegated_submenu_tab(submenu_first: bool, shift: bool) -> Ui {
    let mut ui = Ui::new(DELEGATED_SUBMENU_SOURCE);
    // Recycle an earlier control slot for the submenu to reverse the reconcile order.
    if submenu_first {
        ui.set("show_two", false);
        ui.pump(0);
    }
    ui.set("third_open", true);
    ui.pump(0);
    let parent = ui.node("menu");
    let submenu = ui.node("child");
    assert_eq!(submenu < parent, submenu_first);
    assert_eq!(
        ui.base.control(submenu).unwrap() < ui.base.control(parent).unwrap(),
        submenu_first
    );

    assert!(
        ui.tree
            .set_focus_in(ui.root(), ui.node(if shift { "after" } else { "before" }))
    );
    ui.set("show_two", false);
    ui.set("second_open", true);
    ui.pump(0);
    ui.set("first_open", true);
    ui.pump(0);
    assert!(ui.open("panel") && ui.open("submenu"));
    let inside = ui.node("inside");
    assert!(ui.tree.set_focus_in(ui.root(), inside));
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Tab,
            Modifiers {
                shift,
                ..Default::default()
            },
        ),
        repeat: false,
    });
    assert!(ui.open("panel") && ui.open("submenu"));
    assert_eq!(ui.tree.focused(), Some(inside));
    assert!(
        matches!(ui.store.publish_frame(&mut ui.tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { source, .. }] if *source == ui.node("submenu"))
    );
    ui
}

fn host_closes_delegated_submenu_and_parent_before_tab_continues(submenu_first: bool, shift: bool) {
    let mut ui = request_delegated_submenu_tab(submenu_first, shift);
    ui.set("first_open", false);
    ui.set("second_open", false);
    ui.pump(0);
    assert!(!ui.open("panel") && !ui.open("submenu"));
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(
        ui.tree.focused(),
        Some(ui.node(if shift { "before" } else { "after" }))
    );
}

#[test]
fn delegated_submenu_tab_continues_after_host_closes_both_parent_first() {
    host_closes_delegated_submenu_and_parent_before_tab_continues(false, false);
}

#[test]
fn delegated_submenu_shift_tab_continues_after_host_closes_both_parent_first() {
    host_closes_delegated_submenu_and_parent_before_tab_continues(false, true);
}

#[test]
fn delegated_submenu_tab_continues_after_host_closes_both_submenu_first() {
    host_closes_delegated_submenu_and_parent_before_tab_continues(true, false);
}

#[test]
fn delegated_submenu_shift_tab_continues_after_host_closes_both_submenu_first() {
    host_closes_delegated_submenu_and_parent_before_tab_continues(true, true);
}

#[test]
fn delegated_submenu_tab_respects_explicit_focus_when_host_closes_both() {
    for submenu_first in [false, true] {
        let mut ui = request_delegated_submenu_tab(submenu_first, false);
        assert!(ui.tree.set_focus_in(ui.root(), ui.node("inside")));
        ui.set("first_open", false);
        ui.set("second_open", false);
        ui.pump(0);
        assert!(!ui.open("panel") && !ui.open("submenu"));
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(ui.tree.focused(), Some(ui.node("before")));
    }
}

#[test]
fn delegated_submenu_tab_requires_authored_submenu_acceptance() {
    let mut ui = request_delegated_submenu_tab(false, false);
    ui.set("second_open", false);
    ui.pump(0);
    assert!(!ui.open("panel") && !ui.open("submenu"));
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(ui.tree.focused(), Some(ui.node("before")));
}

#[test]
fn delegated_submenu_tab_is_stale_if_the_submenu_reopens_before_the_parent_receipt() {
    let mut ui = request_delegated_submenu_tab(false, false);
    ui.set("first_open", false);
    ui.pump(0);
    assert!(ui.open("panel") && !ui.open("submenu"));
    let path = ui.store.path("second_open");
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(actions.as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, .. },
        UiAction::SetPath { path: target, phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::Bool(false)), .. }
    ] if *target == path));
    let receipt = ui.base.edit_key_for_action(&actions[1]).unwrap();

    ui.set("first_open", true);
    ui.pump(0);
    assert!(ui.open("panel") && ui.open("submenu"));
    assert_eq!(ui.tree.focused(), Some(ui.node("inside")));

    ui.set("second_open", false);
    assert!(ui.acknowledge(receipt, false, ui.store.revision(path).unwrap()));
    assert!(!ui.open("panel") && !ui.open("submenu"));
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(ui.tree.focused(), Some(ui.node("before")));
}

#[test]
fn menubar_press_drag_switch_waits_for_slop_and_selects_in_the_new_panel() {
    let source = SOURCE
        .replace("menu_item_radio &two(", "menu_item_checkbox &two(")
        .replace("group: \"mode\",\n                                a11y_label: \"Two\",\n                                value: two,", "a11y_label: \"Two\",\n                                default_value: false,");
    let mut ui = Ui::new(&source);
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let edit = ui.tree.visual_bounds(ui.node("edit_trigger")).unwrap();
    let y = edit.y + edit.height * 0.5;
    ui.dispatch(InputEvent::PointerDown {
        id,
        button,
        point: [edit.x - 1.0, y],
    });
    ui.pump(0);
    assert!(ui.open("first_panel"));
    ui.dispatch(InputEvent::PointerMove {
        id,
        point: [edit.x + 1.0, y],
        delta: [2.0, 0.0],
    });
    assert!(ui.open("first_panel") && !ui.open("edit_panel"));
    ui.hover("edit_trigger");
    ui.pump(0);
    assert!(ui.open("edit_panel") && !ui.open("first_panel"));
    assert_eq!(
        ui.tree.pointer_capture(id).unwrap().target,
        ui.node("edit_panel")
    );
    assert_eq!(
        ui.tree.state_attr(ui.node("edit_panel"), "data-instant"),
        Some("group")
    );
    ui.hover("two");
    ui.dispatch(InputEvent::PointerUp {
        id,
        button,
        point: ui.center("two"),
    });
    assert_eq!(ui.value("two"), &UiValue::Bool(true));
    assert!(ui.open("edit_panel"));
}

#[test]
fn menubar_transfers_capture_to_the_panel_for_the_mouse_that_pressed() {
    let source = SOURCE
        .replace("menu_item_radio &two(", "menu_item_checkbox &two(")
        .replace("group: \"mode\",\n                                a11y_label: \"Two\",\n                                value: two,", "a11y_label: \"Two\",\n                                default_value: false,");
    let mut ui = Ui::new(&source);
    let root = ui.root();
    let owner = InputDeviceId(1);
    let other = InputDeviceId(2);
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let dispatch = |ui: &mut Ui, device, event| {
        ui.base.dispatch_for_pointer(
            &mut ui.tree,
            &mut ui.store,
            root,
            event,
            Default::default(),
            (Some(device), None),
        );
    };
    let trigger = ui.center("edit_trigger");
    dispatch(
        &mut ui,
        owner,
        InputEvent::PointerDown {
            id,
            button,
            point: trigger,
        },
    );
    ui.pump(0);
    let panel = ui.node("edit_panel");
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(owner, id)
            .unwrap()
            .target,
        panel
    );
    let point = ui.center("two");
    dispatch(&mut ui, other, InputEvent::PointerCancel { id });
    dispatch(&mut ui, other, InputEvent::PointerUp { id, button, point });
    assert_eq!(ui.value("two"), &UiValue::Bool(false));
    assert!(ui.tree.pointer_capture_for_device(owner, id).is_some());
    dispatch(&mut ui, owner, InputEvent::PointerUp { id, button, point });
    assert_eq!(ui.value("two"), &UiValue::Bool(true));
}

#[test]
fn disabled_root_or_trigger_is_skipped_and_invalidates_pending_open() {
    for name in ["first", "first_trigger"] {
        let mut ui = Ui::new(&controlled_bar_source());
        let trigger = ui.node("first_trigger");
        assert!(ui.tree.set_focus_in(ui.root(), trigger));
        ui.key(KeyCode::Arrow(NavDirection::Up));
        let pending = ui.receipt("first", true);
        ui.tree
            .set_pseudo_state(ui.node(name), PseudoState::DISABLED, true);
        assert!(ui.acknowledge(pending, true, 1));
        assert!(!ui.open("first_panel"));
        let edit = ui.node("edit_trigger");
        assert!(ui.tree.set_focus_in(ui.root(), edit));
        ui.key(KeyCode::Arrow(NavDirection::Right));
        assert_eq!(ui.tree.focused(), Some(edit));
    }
}

#[test]
fn initial_focus_direction_skips_disabled_endpoints_after_a_rejected_open() {
    let source = controlled_bar_source().replace(
        "a11y_label: \"Recent\"",
        "disabled: true, a11y_label: \"Recent\"",
    );
    let mut ui = Ui::new(&source);
    let trigger = ui.node("first_trigger");
    assert!(ui.tree.set_focus_in(ui.root(), trigger));
    ui.key(KeyCode::Arrow(NavDirection::Up));
    let rejected = ui.receipt("first", true);
    assert!(ui.acknowledge(rejected, false, 1));
    ui.key(KeyCode::Arrow(NavDirection::Down));
    let open = ui.receipt("first", true);
    assert!(ui.acknowledge(open, true, 2));
    assert_eq!(ui.tree.focused(), Some(ui.node("check")));
    ui.key(KeyCode::Escape);
    let close = ui.receipt("first", false);
    assert!(ui.acknowledge(close, false, 3));
    assert_eq!(ui.tree.focused(), Some(trigger));
    ui.key(KeyCode::Arrow(NavDirection::Up));
    let open = ui.receipt("first", true);
    assert!(ui.acknowledge(open, true, 4));
    assert_eq!(ui.tree.focused(), Some(ui.node("check")));
}

#[test]
fn tab_continues_past_the_bar_when_the_invoker_is_disabled_during_close() {
    let mut ui = Ui::new(&controlled_bar_source());
    assert!(ui.tree.set_focus_in(ui.root(), ui.node("before")));
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    let open = ui.receipt("first", true);
    assert!(ui.acknowledge(open, true, 1));
    ui.key(KeyCode::Tab);
    let close = ui.receipt("first", false);
    ui.tree
        .set_pseudo_state(ui.node("first_trigger"), PseudoState::DISABLED, true);
    assert!(ui.acknowledge(close, false, 2));
    assert_eq!(ui.tree.focused(), Some(ui.node("after")));
}

#[test]
fn right_click_replaces_an_in_flight_context_switch_and_dismisses_on_blank_space() {
    let source = SOURCE.replace("context_menu &context(key: \"context\", w: 240px, h: 50px) {", "RequestedContext &context(open: first_open) {\n            on open_change(open) => emit open_changed(open)")
        .replace("if dial_visible {", r#"
            context_menu(h: 50px) {
                row(key: "b_zone", w: 200px, h: 50px) as export part trigger
                row(key: "b_popup", w: 80px, h: 30px) as export part content
            }
            context_menu(h: 50px) {
                row(key: "c_zone", w: 200px, h: 50px) as export part trigger
                row(key: "c_popup", w: 80px, h: 30px) as export part content
            }
            if dial_visible {"#);
    let mut ui = Ui::new(&source);
    let id = PointerId::Mouse;
    let button = PointerButton::Secondary;
    click_at(&mut ui, "context_trigger", id, button);
    let open = ui.receipt("context", true);
    assert!(ui.acknowledge(open, true, 1));
    click_at(&mut ui, "b_zone", id, button);
    let close = ui.receipt("context", false);
    click_at(&mut ui, "c_zone", id, button);
    assert!(ui.acknowledge(close, false, 2));
    assert!(ui.open("c_popup") && !ui.open("b_popup") && !ui.open("context_panel"));
    let point = [740.0, 450.0];
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    assert!(!ui.open("c_popup"));
}

#[test]
fn pointer_leave_times_out_hover_submenus_and_preserves_keyboard_submenus() {
    for from_hover in [false, true] {
        let mut ui = Ui::new(SOURCE);
        ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
        ui.pump(0);
        if from_hover {
            ui.hover("second_trigger");
            ui.pump(200);
        } else {
            ui.key(KeyCode::Arrow(NavDirection::Right));
            ui.pump(0);
        }
        assert!(ui.open("second_panel"));
        ui.dispatch(InputEvent::PointerLeave {
            id: PointerId::Mouse,
        });
        ui.pump(75);
        assert!(ui.open("second_panel"));
        ui.hover("third_trigger");
        ui.pump(100);
        assert!(ui.open("second_panel"));
        ui.dispatch(InputEvent::PointerLeave {
            id: PointerId::Mouse,
        });
        ui.pump(200);
        assert_eq!(ui.open("second_panel"), !from_hover);
        assert!(ui.open("first_panel"));
    }
}

#[test]
fn blur_cancels_a_pending_pointer_open_receipt() {
    let mut ui = Ui::new(&controlled_bar_source());
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    ui.dispatch(InputEvent::PointerDown {
        id,
        button,
        point: ui.center("first_trigger"),
    });
    let open = ui.receipt("first", true);
    ui.dispatch(InputEvent::WindowFocus(false));
    assert!(!ui.acknowledge(open, true, 1));
    assert!(ui.tree.pointer_capture(id).is_none());
    assert!(!ui.open("first_panel"));
}

#[test]
fn controlled_submenu_siblings_share_the_parent_presentation_intent() {
    let source = SOURCE.replace("menu &second(key: \"second\") as export part entry {", "RequestedMenu &second(key: \"second\", open: second_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)")
        .replace("menu_item_checkbox &check(", r#"
            RequestedMenu &alternate(key: "alternate", open: edit_open ?? false) as export part entry = entry {
                on open_change(open) => emit open_changed(open)
                row(key: "alternate_trigger", w: 132px, h: 32px) as export part trigger
                row(key: "alternate_panel", w: 132px, h: 32px) as export part content
            }
            menu_item_checkbox &check("#);
    let mut ui = Ui::new(&source);
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    ui.activate("second_trigger", SeatId::PRIMARY).unwrap();
    let earlier = ui.receipt("second", true);
    ui.activate("alternate_trigger", SeatId::PRIMARY).unwrap();
    let latest = ui.receipt("alternate", true);
    assert!(ui.acknowledge(latest, true, 1));
    assert!(!ui.acknowledge(earlier, true, 1));
    assert!(ui.open("alternate_panel") && !ui.open("second_panel"));
    ui.hover("second_trigger");
    ui.pump(200);
    let close = ui.receipt("alternate", false);
    assert!(ui.acknowledge(close, true, 2));
    assert!(ui.open("alternate_panel") && !ui.open("second_panel"));
    assert!(ui.take_receipt("second", true).is_none());
}

#[test]
fn filtered_submenu_hover_cannot_open_on_a_timer_or_a_late_receipt() {
    let source = SOURCE.replace("menu &second(key: \"second\") as export part entry {", "RequestedMenu &second(key: \"second\", open: second_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)");
    let mut ui = Ui::new(&source);
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    let surface = ui.root();
    let trigger = ui.node("second_trigger");
    let event = InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: ui.center("second_trigger"),
        delta: [0.0; 2],
    };
    let filter = |node, _| node != trigger;
    let options = fret_core::input::DispatchOptions {
        hit_filter: Some(&filter),
        ..Default::default()
    };
    ui.base
        .dispatch(&mut ui.tree, &mut ui.store, surface, event.clone(), options);
    ui.pump(200);
    assert!(ui.take_receipt("second", true).is_none());
    ui.dispatch(event.clone());
    ui.pump(200);
    let pending = ui.receipt("second", true);
    ui.base
        .dispatch(&mut ui.tree, &mut ui.store, surface, event, options);
    assert!(!ui.acknowledge(pending, true, 1));
    assert!(!ui.open("second_panel"));
}

#[test]
fn context_keyboard_anchor_and_portaled_panel_use_the_invokers_rtl_direction() {
    let mut ui = Ui::new(&SOURCE.replace(
        "key: \"context_trigger\"",
        "key: \"context_trigger\", direction: .rtl",
    ));
    let root = ui.root();
    let trigger = ui.node("context_trigger");
    let bounds = ui.tree.visual_bounds(trigger).unwrap();
    assert!(ui.tree.set_focus_in(root, trigger));
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Function(10),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    });
    ui.pump(0);
    let panel = ui.node("context_panel");
    let layer = ui
        .tree
        .surface_layers(root)
        .find(|layer| layer.root == panel)
        .unwrap();
    assert_eq!(
        layer.placement_target,
        Some(PlacementTarget::Point([
            bounds.x + bounds.width,
            bounds.y + bounds.height
        ]))
    );
    assert_eq!(
        ui.tree.style(panel).unwrap().direction,
        fret_core::layout::LayoutDirection::Rtl
    );
    let positioned = ui.tree.visual_bounds(panel).unwrap();
    assert_eq!(positioned.x + positioned.width, bounds.x + bounds.width);
}

#[test]
fn window_blur_dismisses_a_context_submenu_chain_inside_a_dialog() {
    let source = r#"
@fret(1)
export component Main() {
    row {
        dialog(default_open: true) {
            row(key: "modal", w: 360px, h: 240px) as export part content {
                context_menu {
                    row(key: "context_trigger", w: 100px, h: 30px) as export part trigger
                    row(key: "context_panel", w: 130px, h: 30px) as export part content {
                        menu as export part entry {
                            row(key: "child_trigger", w: 130px, h: 30px) as export part trigger
                            row(key: "child_panel", w: 100px, h: 30px) as export part content
                        }
                    }
                }
            }
        }
    }
}
"#;
    let mut ui = Ui::new(source);
    assert!(ui.open("modal"));
    click_at(
        &mut ui,
        "context_trigger",
        PointerId::Mouse,
        PointerButton::Secondary,
    );
    ui.pump(0);
    assert!(ui.open("context_panel"));
    ui.activate("child_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    assert!(ui.open("child_panel"));
    ui.dispatch(InputEvent::WindowFocus(false));
    assert!(ui.open("modal"));
    assert!(!ui.open("context_panel") && !ui.open("child_panel"));
}

#[test]
fn stationary_scroll_reconciles_mouse_highlight_without_claiming_keyboard_focus() {
    let source = r#"
@fret(1)
export component Main() {
    row {
        menu {
            row(key: "trigger", w: 120px, h: 32px) as export part trigger
            row(key: "panel", w: 120px, h: 65px) as export part content {
                scroll_view(key: "scroller", w: 120px, h: 65px, axis: .y) {
                    col(w: 120px, h: 128px) {
                        menu_item(key: "one", w: 120px, h: 32px) as export part entry
                        menu_item(key: "two", w: 120px, h: 32px) as export part entry
                        menu_item(key: "three", w: 120px, h: 32px) as export part entry
                        menu_item(key: "four", w: 120px, h: 32px) as export part entry
                    }
                }
            }
        }
    }
}
"#;
    let mut ui = Ui::new(source);
    ui.activate("trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    ui.hover("one");
    assert_eq!(ui.tree.focused(), Some(ui.node("one")));
    let point = ui.center("one");
    assert_eq!(
        ui.tree.pointer_hit_in(ui.root(), PointerId::Mouse),
        Some(ui.node("one"))
    );
    let wheel = |delta| InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, delta],
        modifiers: Modifiers::default(),
    };
    ui.dispatch(wheel(32.0));
    ui.pump(450);
    assert_eq!(ui.tree.scroll_offset(ui.node("scroller")), [0.0, 32.0]);
    assert_eq!(
        ui.tree.pointer_hit_in(ui.root(), PointerId::Mouse),
        Some(ui.node("two"))
    );
    assert_eq!(ui.tree.focused(), Some(ui.node("two")));
    ui.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(ui.tree.focused(), Some(ui.node("three")));
    ui.dispatch(wheel(-32.0));
    ui.pump(450);
    assert_eq!(ui.tree.focused(), Some(ui.node("three")));
}

#[test]
fn mouse_hover_opens_three_levels_and_wheel_still_scrolls_the_deep_panel() {
    let mut ui = Ui::new(SOURCE);
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    for (trigger, panel) in [
        ("second_trigger", "second_panel"),
        ("third_trigger", "third_panel"),
    ] {
        ui.hover(trigger);
        ui.pump(100);
        assert!(!ui.open(panel));
        ui.pump(100);
        assert!(ui.open(panel), "{panel}");
    }
    ui.hover("leaf");
    for panel in ["first_panel", "second_panel"] {
        assert!(ui.tree.layers().active_descendant_lock(ui.node(panel)));
    }
    let scroll = ui.node("scroll");
    ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point: ui.center("leaf"),
        delta: [0.0, 42.0],
        modifiers: Modifiers::default(),
    });
    ui.pump(450);
    assert_ne!(ui.tree.scroll_offset(scroll), [0.0; 2]);
    assert!(ui.open("first_panel") && ui.open("second_panel") && ui.open("third_panel"));
    ui.key(KeyCode::Escape);
    assert!(ui.open("second_panel") && !ui.open("third_panel"));
    assert_eq!(ui.tree.focused(), Some(ui.node("third_trigger")));
}

#[test]
fn hovering_parent_siblings_closes_export_without_activating_them() {
    let source = SOURCE
        .replace(
            "key: \"first_panel\", w: 132px, h: 100px",
            "key: \"first_panel\", w: 132px, h: 160px",
        )
        .replace(
            "menu_item_checkbox &check(",
            r#"
                    menu_item &plain_sibling(key: "plain_sibling", a11y_label: "Preview", w: 132px, h: 32px) as export part entry {
                        on select => emit select_leaf()
                    }
                    menu_item_radio &radio_sibling(key: "radio_sibling", a11y_label: "Vector", w: 132px, h: 32px) as export part entry
                    menu_item_checkbox &check("#,
        )
        .replace("Remember files", "Include grid")
        .replace("Recent duplicates", "Unavailable")
        .replace("Recent\"", "Export\"")
        .replace("Projects\"", "PNG\"");
    for target in ["check", "plain_sibling", "radio_sibling", "disabled"] {
        let mut ui = Ui::new(&source);
        let panel = ui.node("second_panel");
        assert_eq!(ui.tree.state_attr(panel, "data-state"), Some("closed"));
        for key in ["first_trigger", "second_trigger"] {
            ui.activate(key, SeatId::PRIMARY).unwrap();
            ui.pump(0);
        }
        assert_eq!(ui.tree.state_attr(panel, "data-state"), Some("open"));
        assert_eq!(ui.tree.focused(), Some(ui.node("third_trigger")));
        assert!(
            ui.tree
                .layers()
                .active_descendant_lock(ui.node("first_panel"))
        );
        drop(ui.store.publish_frame(&mut ui.tree, []).unwrap());
        ui.hover(target);
        ui.pump(200);
        assert!(ui.open("first_panel"));
        assert!(!ui.open("second_panel"), "{target}");
        assert_eq!(ui.tree.state_attr(panel, "data-state"), Some("closed"));
        assert_eq!(ui.tree.focused(), Some(ui.node(target)), "{target}");
        assert_eq!(ui.value("check"), &UiValue::Bool(false));
        assert_eq!(ui.value("radio_sibling"), &UiValue::Bool(false));
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        if target == "check" {
            ui.key(KeyCode::Space);
            assert_eq!(ui.value("check"), &UiValue::Bool(true));
            assert!(ui.open("first_panel"));
        }
        ui.activate("second_trigger", SeatId::PRIMARY).unwrap();
        ui.pump(0);
        assert_eq!(ui.tree.state_attr(panel, "data-state"), Some("open"));
    }
}

#[test]
fn diagonal_travel_to_export_keeps_the_submenu_open() {
    let source = SOURCE.replace(
        "a11y_label: \"Recent\",\n                                w: 132px",
        "a11y_label: \"Export\",\n                                w: 80px",
    );
    let mut ui = Ui::new(&source);
    for trigger in ["first_trigger", "second_trigger"] {
        ui.activate(trigger, SeatId::PRIMARY).unwrap();
        ui.pump(0);
    }
    let anchor = ui.node("second_trigger");
    let panel = ui.node("second_panel");
    let start = ui.tree.visual_bounds(anchor).unwrap();
    let child = ui.tree.visual_bounds(panel).unwrap();
    let from = [start.x + start.width - 8.0, start.y + start.height - 2.0];
    let across = [child.x - 0.5, start.y + start.height + 2.0];
    assert_eq!(ui.tree.hit_test(ui.root(), across), Some(ui.node("check")));
    for point in [from, across] {
        ui.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point,
            delta: [0.0; 2],
        });
    }
    assert!(ui.tree.pointer_hovers(PointerId::Mouse, anchor));
    ui.pump(200);
    assert!(ui.open("second_panel"));
    ui.hover("third_trigger");
    assert!(ui.open("second_panel"));
    assert_eq!(ui.value("check"), &UiValue::Bool(false));
}

#[test]
fn hover_close_respects_the_controlled_receipt_and_current_pointer() {
    let source = SOURCE.replace(
        "menu &second(key: \"second\") as export part entry {",
        "RequestedMenu &second(key: \"second\", open: second_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)",
    );
    for (veto, leave) in [(true, false), (false, false), (false, true)] {
        let mut ui = Ui::new(&source);
        ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
        ui.pump(0);
        ui.activate("second_trigger", SeatId::PRIMARY).unwrap();
        let open = ui.receipt("second", true);
        assert!(ui.acknowledge(open, true, 1));
        ui.set("second_open", true);
        ui.pump(0);
        ui.hover("check");
        ui.pump(200);
        let close = ui.receipt("second", false);
        assert!(ui.open("second_panel"));
        assert_eq!(ui.tree.focused(), Some(ui.node("third_trigger")));
        if leave {
            ui.dispatch(InputEvent::PointerLeave {
                id: PointerId::Mouse,
            });
        }
        assert!(ui.acknowledge(close, veto, 2));
        assert!(ui.open("first_panel"));
        assert_eq!(ui.open("second_panel"), veto);
        let focused = if veto {
            "third_trigger"
        } else if leave {
            "second_trigger"
        } else {
            "check"
        };
        assert_eq!(ui.tree.focused(), Some(ui.node(focused)));
        assert_eq!(ui.value("check"), &UiValue::Bool(false));
    }
}

#[test]
fn controlled_close_waits_for_all_three_receipts_and_rejects_a_stale_one() {
    let source = ["first", "second", "third"]
        .iter()
        .fold(SOURCE.to_owned(), |source, name| {
            source.replace(
                &format!("menu &{name}(key: \"{name}\") as export part entry {{"),
                &format!(
                    "RequestedMenu &{name}(key: \"{name}\", open: {name}_open) as export part entry = entry {{\n                    on open_change(open) => emit open_changed(open)"
                ),
            )
        });
    let mut ui = Ui::new(&source);
    for name in ["first", "second", "third"] {
        ui.activate(&format!("{name}_trigger"), SeatId::PRIMARY)
            .unwrap();
        let key = ui.receipt(name, true);
        assert!(ui.acknowledge(key, true, 1));
        ui.set(&format!("{name}_open"), true);
        ui.pump(0);
    }
    ui.activate("leaf", SeatId::PRIMARY).unwrap();
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert_eq!(actions.iter().filter(|action| matches!(action, UiAction::Trigger { source, .. } if *source == ui.node("leaf"))).count(), 1);
    let closing = actions
        .iter()
        .find_map(|action| ui.base.edit_key_for_action(action))
        .unwrap();
    assert!(ui.acknowledge(closing, false, 2));
    ui.set("third_open", false);
    ui.pump(0);
    let rejected = ui.receipt("second", false);
    assert!(ui.acknowledge(rejected, true, 2));
    assert!(!ui.acknowledge(rejected, false, 3));
    for (name, open) in [("first", true), ("second", true), ("third", false)] {
        assert_eq!(ui.open(&format!("{name}_panel")), open);
        let path = ui.store.path(&format!("{name}_open"));
        assert_eq!(ui.store.get(path), Some(ui.value(name)));
    }
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    for (name, revision) in [("second", 3), ("first", 2)] {
        let key = ui.receipt(name, false);
        assert!(ui.acknowledge(key, false, revision));
    }
    for name in ["first", "second", "third"] {
        assert!(!ui.open(&format!("{name}_panel")));
        assert_eq!(ui.value(name), &UiValue::Bool(false));
    }
}

#[test]
fn programmatic_parent_close_retires_children_and_invalidates_old_open_requests() {
    for pending in [false, true] {
        let mut source = SOURCE.replace(
            "menu &second(key: \"second\") as export part entry {",
            "menu &second(key: \"second\", open: second_open) as export part entry {",
        );
        if pending {
            source = source.replace(
                "menu &third(key: \"third\") as export part entry {",
                "RequestedMenu &third(key: \"third\", open: third_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)",
            );
        }
        let mut ui = Ui::new(&source);
        ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
        ui.set("second_open", true);
        ui.pump(0);
        ui.activate("third_trigger", SeatId::PRIMARY).unwrap();
        let old_request = if pending {
            Some(ui.receipt("third", true))
        } else {
            None
        };
        ui.pump(0);
        assert_eq!(ui.open("third_panel"), !pending);
        ui.set("second_open", false);
        ui.pump(0);
        assert!(!ui.open("third_panel"));
        assert_eq!(ui.value("third"), &UiValue::Bool(false));
        ui.set("second_open", true);
        ui.pump(0);
        assert!(ui.open("second_panel"));
        if let Some(old_request) = old_request {
            assert!(!ui.acknowledge(old_request, true, 10));
        }
        assert!(!ui.open("third_panel"));
        assert_eq!(ui.value("third"), &UiValue::Bool(false));
    }
}

#[test]
fn sibling_hover_switches_a_locked_third_level() {
    let mut ui = Ui::new(&SOURCE.replace(
        "row &other(key: \"other\", a11y_label: \"Old\", h: 32px) as export part item",
        r#"
menu &sibling(key: "sibling") as export part entry {
    row &sibling_trigger(key: "sibling_trigger", a11y_label: "Archive", w: 132px, h: 32px) as export part trigger
    row &sibling_panel(key: "sibling_panel", w: 132px, h: 32px) as export part content {
        menu_item(a11y_label: "Browse", w: 132px, h: 32px) as export part entry
    }
}
"#,
    ));
    for name in ["first", "second", "third"] {
        ui.activate(&format!("{name}_trigger"), SeatId::PRIMARY)
            .unwrap();
        ui.pump(0);
    }
    ui.hover("leaf");
    assert!(
        ui.tree
            .layers()
            .active_descendant_lock(ui.node("second_panel"))
    );
    assert_eq!(
        ui.tree.hit_test(ui.root(), ui.center("sibling_trigger")),
        Some(ui.node("sibling_trigger"))
    );
    ui.hover("sibling_trigger");
    ui.pump(200);
    assert!(!ui.open("third_panel"));
    assert!(ui.open("sibling_panel"));
}

#[test]
fn rejected_new_menubar_branch_does_not_restore_the_accepted_old_branch() {
    let source = SOURCE
        .replace(
            "menu &first(key: \"first\") as export part entry {",
            "RequestedMenu &first(key: \"first\", open: first_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)",
        )
        .replace(
            "menu &edit(key: \"edit\") as export part entry {",
            "RequestedMenu &edit(key: \"edit\", open: edit_open ?? false) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)",
        );
    let mut ui = Ui::new(&source);
    ui.set("edit_open", false);
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    let open = ui.receipt("first", true);
    assert!(ui.acknowledge(open, true, 1));
    ui.set("first_open", true);
    ui.pump(0);
    ui.key(KeyCode::Arrow(NavDirection::Left));
    let close = ui.receipt("first", false);
    assert!(ui.acknowledge(close, false, 2));
    ui.set("first_open", false);
    let rejected = ui.receipt("edit", true);
    assert!(ui.acknowledge(rejected, false, 1));
    for (name, path) in [("first", "first_open"), ("edit", "edit_open")] {
        let path = ui.store.path(path);
        assert_eq!(ui.store.get(path), Some(ui.value(name)));
        assert!(!ui.open(&format!("{name}_panel")));
    }
}

#[test]
fn menubar_typeahead_and_tab_repair_follow_nested_trigger_replacement() {
    let source = SOURCE
        .replace(
            r#"text &first_trigger(
                        "File",
                        hit: .opaque,
                        key: "first_trigger",
                        a11y_label: "File",
                        w: 88px,
                        h: 32px,
                    ) as export part trigger"#,
            r#"
if replace_trigger ?? false {
    button &replacement(value: "New File", key: "replacement", w: 88px, h: 32px) as export part trigger
}
else {
    text &first_trigger("File", hit: .opaque, key: "first_trigger", a11y_label: "File", w: 88px, h: 32px) as export part trigger
}
"#,
        )
        .replace(
            "menu &edit(key: \"edit\") as export part entry {",
            r#"
            row(aria_hidden: true) {
                row &hidden_item(key: "hidden_item", a11y_label: "Hidden", w: 80px, h: 32px) as export part entry
            }
            row &bare(key: "bare", a11y_label: "Search", w: 80px, h: 32px) as export part item
            row &bare_disabled(key: "bare_disabled", a11y_label: "View", disabled: true, w: 80px, h: 32px) as export part entry
            menu &edit(key: "edit") as export part entry {
    "#,
        );
    let mut ui = Ui::new(&source);
    ui.key(KeyCode::Tab);
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("first_trigger")));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(ui.node("bare")));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(ui.node("bare_disabled")));
    ui.key(KeyCode::Character("s".into()));
    assert_eq!(ui.tree.focused(), Some(ui.node("bare")));
    ui.pump(900);
    ui.key(KeyCode::Character("f".into()));
    assert_eq!(ui.tree.focused(), Some(ui.node("first_trigger")));
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, ui.node("before")));
    ui.set("replace_trigger", true);
    ui.pump(0);
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("replacement")));
    ui.key(KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(ui.node("after")));
}

#[test]
fn controlled_hover_receipt_after_pointer_exit_cannot_open_or_take_focus() {
    let mut ui = Ui::new(&SOURCE.replace(
        "menu &third(key: \"third\") as export part entry {",
        "RequestedMenu &third(key: \"third\", open: third_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)",
    ));
    for name in ["first", "second"] {
        ui.activate(&format!("{name}_trigger"), SeatId::PRIMARY)
            .unwrap();
        ui.pump(0);
    }
    ui.hover("third_trigger");
    ui.pump(200);
    let key = ui.receipt("third", true);
    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    let focus = ui.tree.focused();
    assert!(!ui.acknowledge(key, true, 1));
    assert_eq!(ui.tree.focused(), focus);
    assert!(!ui.open("third_panel"));
    assert_eq!(ui.value("third"), &UiValue::Bool(false));
}

#[test]
fn delayed_menubar_open_cannot_capture_a_finished_press() {
    let source = SOURCE.replace(
        "menu &first(key: \"first\") as export part entry {",
        "RequestedMenu &first(key: \"first\", open: first_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)",
    );
    for finish in [0, 1, 2] {
        let mut ui = Ui::new(&source);
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        let point = ui.center("first_trigger");
        ui.dispatch(InputEvent::PointerDown { id, button, point });
        let receipt = ui.receipt("first", true);
        assert!(ui.tree.pointer_capture(id).is_some());
        ui.dispatch(match finish {
            0 => InputEvent::PointerUp { id, button, point },
            1 => InputEvent::PointerLeave { id },
            _ => InputEvent::PointerCancel { id },
        });
        assert!(ui.tree.pointer_capture(id).is_none());
        assert!(ui.acknowledge(receipt, true, 1));
        assert!(ui.open("first_panel"));
        assert!(ui.tree.pointer_capture(id).is_none());
        assert_eq!(ui.value("check"), &UiValue::Bool(false));
    }
}

#[test]
fn radial_aim_holds_the_current_sector_near_the_boundary() {
    let mut ui = Ui::new(SOURCE);
    let surface = ui.root();
    let dial = ui.base.control(ui.node("dial")).unwrap();
    for (degrees, expected) in [
        (40.0_f32, "east"),
        (47.0, "east"),
        (50.0, "south"),
        (43.0, "south"),
        (40.0, "east"),
    ] {
        let (y, x) = degrees.to_radians().sin_cos();
        assert_eq!(
            ui.base
                .aim_radial_menu(&mut ui.tree, surface, SeatId::PRIMARY, dial, [x, y], 0.0),
            Some(ui.node(expected)),
            "direction {degrees} degrees"
        );
    }
}

#[test]
fn pointer_only_capture_loss_on_up_clears_radial_without_committing() {
    let mut ui = Ui::new(SOURCE);
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let root = ui.root();
    let dial = ui.node("dial");
    let east = ui.node("east");
    let scope = ui.node("before");
    let [x, y] = ui.center("dial");
    let point = [x + 60.0, y];
    ui.dispatch(InputEvent::PointerDown { id, button, point });
    assert_eq!(
        ui.tree.pointer_capture(id).map(|capture| capture.target),
        Some(dial)
    );
    assert!(ui.tree.pseudo_state(east).contains(PseudoState::SELECTED));
    let up = InputEvent::PointerUp { id, button, point };
    let snapshot = ui.base.capture_input(&ui.tree, &up);
    ui.tree.set_focus_scope(
        scope,
        Some(FocusScope {
            trap_pointer: true,
            ..Default::default()
        }),
    );
    assert!(ui.tree.set_focus_in(root, scope));
    assert!(!ui.tree.can_interact_in(root, dial, Interaction::Pointer));
    assert!(ui.tree.can_interact_in(root, east, Interaction::Activate));
    let mut response = ui.tree.dispatch(root, up.clone(), Default::default());
    ui.base.route_input(
        &mut ui.tree,
        &mut ui.store,
        root,
        &up,
        snapshot,
        &mut response,
    );
    assert!(ui.tree.pointer_capture(id).is_none());
    assert!(!ui.tree.pseudo_state(east).contains(PseudoState::SELECTED));
    assert_ne!(ui.value("dial").as_str(), Some("east"));
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn radial_cancel_uses_explicit_seat_and_window_blur_clears_the_surface() {
    let mut ui = Ui::new(SOURCE);
    let root = ui.root();
    let dial = ui.base.control(ui.node("dial")).unwrap();
    let east = ui.node("east");
    let west = ui.node("west");
    let alternate = SeatId(7);
    assert_eq!(ui.tree.focused_for_seat(alternate), None);
    for (seat, direction, sector) in [(SeatId::PRIMARY, 1.0, east), (alternate, -1.0, west)] {
        assert_eq!(
            ui.base
                .aim_radial_menu(&mut ui.tree, root, seat, dial, [direction, 0.0], 0.1),
            Some(sector)
        );
    }
    ui.dispatch(InputEvent::Cancel {
        seat: alternate,
        device: fret_core::input::ActiveInputDevice::Gamepad,
    });
    assert!(ui.tree.pseudo_state(east).contains(PseudoState::SELECTED));
    assert!(!ui.tree.pseudo_state(west).contains(PseudoState::SELECTED));
    assert_eq!(
        ui.base
            .aim_radial_menu(&mut ui.tree, root, alternate, dial, [-1.0, 0.0], 0.1),
        Some(west)
    );
    ui.dispatch(InputEvent::WindowFocus(false));
    for sector in [east, west] {
        assert!(!ui.tree.pseudo_state(sector).contains(PseudoState::SELECTED));
    }
}

#[test]
fn radio_publishes_loser_first_and_delayed_receipt_echo_cannot_reclaim_group() {
    let source = SOURCE
        .replace("value: one", "value <=> one")
        .replace("value: two", "value <=> two");
    for remove_winner in [false, true] {
        let mut ui = Ui::new(&source);
        ui.set("one", false);
        ui.set("two", false);
        ui.pump(0);
        ui.activate("edit_trigger", SeatId::PRIMARY).unwrap();
        ui.pump(0);
        ui.activate("one", SeatId::PRIMARY).unwrap();
        assert_eq!(ui.value("one"), &UiValue::Bool(false));
        let batch = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap();
        let first = batch
            .actions
            .iter()
            .find(|action| action.edit_phase() == Some(EditPhase::Commit))
            .and_then(|action| ui.base.edit_key_for_action(&action.action))
            .unwrap();
        let earlier_revision = u64::MAX - 2;
        assert!(ui.acknowledge(first, true, earlier_revision));
        ui.base.take_delta();
        let winner = ui.activate("two", SeatId::PRIMARY).unwrap();
        let old_node = ui.node("one");
        let batch = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap();
        let loser = batch
            .actions
            .iter()
            .find_map(|item| match &item.action {
                UiAction::SetPath {
                    source,
                    phase: EditPhase::Commit,
                    mode: EditMode::Absolute(UiValue::Bool(false)),
                    ..
                } if *source == old_node => ui.base.edit_key_for_action(&item.action),
                _ => None,
            })
            .unwrap();
        assert_eq!(loser.tx, winner.tx);
        assert!(ui.acknowledge(winner, true, earlier_revision + 1));
        assert!(ui.acknowledge(loser, false, earlier_revision + 1));
        let one = ui.base.control(ui.node("one")).unwrap();
        let two = ui.base.control(ui.node("two")).unwrap();
        let changes: Vec<_> = ui
            .base
            .take_delta()
            .ports
            .into_iter()
            .filter_map(|delta| match delta {
                PortDelta::ValueChanged {
                    control,
                    current: UiValue::Bool(value),
                    ..
                } => Some((control, value)),
                _ => None,
            })
            .collect();
        assert_eq!(changes, [(one, false), (two, true)]);
        if remove_winner {
            ui.set("show_two", false);
            ui.pump(0);
        }
        ui.set("one", true);
        ui.pump(0);
        assert_eq!(ui.value("one"), &UiValue::Bool(false));
        if !remove_winner {
            assert_eq!(ui.value("two"), &UiValue::Bool(true));
        }
        assert!(!ui.base.take_delta().ports.iter().any(|delta| matches!(delta,
            PortDelta::ValueChanged { control, current: UiValue::Bool(true), .. } if *control == one)));
    }
}

#[test]
fn radio_group_with_independent_authored_handlers_is_rejected_before_publication() {
    let source = [("one", "One"), ("two", "Two")].into_iter().fold(SOURCE.to_owned(), |source, (key, label)| {
        let head = format!("menu_item_radio &{key}(");
        let start = source.find(&head).unwrap();
        let end = start + source[start..].find(") as export part entry").unwrap() + ") as export part entry".len();
        source.replace(&source[start..end], &format!(r#"RequestedRadio &{key}(key: "{key}", checked: {key}, label: "{label}") as export part entry = entry {{
            on change(checked) => emit radio_changed(checked)
        }}"#))
    });
    let mut ui = Ui::new(&source);
    ui.set("one", true);
    ui.set("two", false);
    ui.pump(0);
    ui.activate("edit_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    assert!(ui.activate("two", SeatId::PRIMARY).is_none());
    let batch = ui
        .store
        .publish_frame(&mut ui.tree, [&mut ui.mount])
        .unwrap();
    assert!(batch.actions.is_empty() && batch.settlements.is_empty());
    assert_eq!(ui.value("one"), &UiValue::Bool(true));
    assert_eq!(ui.value("two"), &UiValue::Bool(false));
}

#[test]
fn keyboard_uses_current_rtl_panel_and_tab_leaves_the_bar() {
    let mut ui = Ui::new(&SOURCE.replace(
        "col &surface(key: \"surface\"",
        "col &surface(key: \"surface\", direction: .rtl",
    ));
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    let second = ui.node("second_trigger");
    let check = ui.node("check");
    let second_semantics = ui.tree.semantic_node(second).unwrap();
    assert_eq!(second_semantics.role, SemanticsRole::MenuItem);
    assert_eq!(second_semantics.has_popup, Some(HasPopup::Menu));
    ui.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(ui.tree.focused(), Some(check));
    assert!(!ui.open("second_panel"));
    ui.key(KeyCode::Character("r".into()));
    assert_eq!(ui.tree.focused(), Some(second));
    ui.key(KeyCode::Space);
    assert!(!ui.open("second_panel"));
    ui.dispatch(InputEvent::TextCommit("e".into()));
    ui.key(KeyCode::Arrow(NavDirection::Left));
    ui.pump(0);
    assert!(ui.open("second_panel"));
    ui.key(KeyCode::Arrow(NavDirection::Left));
    ui.pump(0);
    assert!(ui.open("third_panel"));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert!(!ui.open("third_panel") && ui.open("second_panel"));
    ui.key(KeyCode::Tab);
    assert!(!ui.open("second_panel") && !ui.open("first_panel"));
    assert_eq!(ui.tree.focused(), Some(ui.node("after")));
}

#[test]
fn menubar_arrows_follow_the_bar_when_the_focused_trigger_is_ltr() {
    let source = SOURCE
        .replace("key: \"bar\"", "key: \"bar\", direction: .rtl")
        .replace(
            "key: \"first_trigger\"",
            "key: \"first_trigger\", direction: .ltr",
        )
        .replace(
            "        }\n        button &after",
            r#"
            menu_item(key: "last_entry", w: 88px, h: 32px) as export part entry
        }
        button &after"#,
        );
    let mut ui = Ui::new(&source);
    let first = ui.node("first_trigger");
    assert!(ui.tree.set_focus_in(ui.root(), first));
    ui.key(KeyCode::Arrow(NavDirection::Left));
    assert_eq!(ui.tree.focused(), Some(ui.node("edit_trigger")));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(first));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(ui.node("last_entry")));
}

#[test]
fn submenu_arrows_follow_the_owning_panel_when_a_focused_item_overrides_direction() {
    for (overridden, closing_arrow) in [
        ("second_trigger", NavDirection::Left),
        ("other", NavDirection::Right),
    ] {
        let source = SOURCE
            .replace("key: \"bar\"", "key: \"bar\", direction: .rtl")
            .replace(
                &format!("key: \"{overridden}\""),
                &format!("key: \"{overridden}\", direction: .ltr"),
            );
        let mut ui = Ui::new(&source);
        ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
        ui.pump(0);
        assert_eq!(ui.tree.focused(), Some(ui.node("second_trigger")));
        ui.key(KeyCode::Arrow(NavDirection::Left));
        assert!(ui.open("second_panel"));
        assert!(ui.tree.set_focus_in(ui.root(), ui.node("other")));
        ui.key(KeyCode::Arrow(closing_arrow));
        assert!(!ui.open("second_panel"));
        assert!(ui.open("first_panel"));
    }
}

#[test]
fn an_open_top_level_menu_resyncs_its_direction_and_placement_in_place() {
    use fret_core::layout::LayoutDirection;

    let source = SOURCE
        .replace("@fret(1)", "@fret(1)\nextern rtl: Bool?")
        .replace("key: \"surface\"", "key: \"surface\", pad_start: 200px")
        .replace(
            "key: \"first_trigger\",",
            "key: \"first_trigger\", direction: (rtl ?? false) ? .rtl : .ltr,",
        );
    let mut ui = Ui::new(&source);
    let opener = ui.node("first_trigger");
    let panel = ui.node("first_panel");
    ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
    ui.pump(0);
    let opening = ui.tree.layer_open_generation(panel).unwrap();
    let focus = ui.tree.focused().unwrap();
    assert_eq!(
        ui.tree.style(panel).unwrap().direction,
        LayoutDirection::Ltr
    );
    ui.set("rtl", true);
    ui.pump(0);
    ui.pump(0);
    assert_eq!(ui.tree.layer_open_generation(panel), Some(opening));
    assert_eq!(ui.tree.focused(), Some(focus));
    assert_eq!(
        ui.tree.style(panel).unwrap().direction,
        LayoutDirection::Rtl
    );
    let [anchor, popup] = [opener, panel].map(|node| ui.tree.visual_bounds(node).unwrap());
    assert_eq!(popup.x + popup.width, anchor.x + anchor.width);
}

#[test]
fn tab_waits_for_menu_close_receipt_and_does_not_override_new_focus() {
    let source = SOURCE.replace(
        "menu &first(key: \"first\") as export part entry {",
        "RequestedMenu &first(key: \"first\", open: first_open) as export part entry = entry {\n                    on open_change(open) => emit open_changed(open)",
    ).replace(
        r#"row &disabled(
                            key: "disabled",
                            a11y_label: "Recent duplicates",
                            disabled: true,
                            w: 132px,
                            h: 32px,
                        ) as export part item"#,
        "button &inside_a(value: \"Internal A\", key: \"inside_a\", h: 18px)\n                        button &inside_b(value: \"Internal B\", key: \"inside_b\", h: 18px)",
    );
    for (backwards, override_focus, expected) in [
        (false, false, "after"),
        (true, false, "before"),
        (false, true, "before"),
    ] {
        let mut ui = Ui::new(&source);
        let root = ui.root();
        let before = ui.node("before");
        assert!(ui.tree.set_focus_in(root, before));
        ui.activate("first_trigger", SeatId::PRIMARY).unwrap();
        let open = ui.receipt("first", true);
        assert!(ui.acknowledge(open, true, 1));
        let inside = ui.node(if backwards { "inside_b" } else { "inside_a" });
        assert!(ui.tree.set_focus_in(root, inside));
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Tab,
                Modifiers {
                    shift: backwards,
                    ..Default::default()
                },
            ),
            repeat: false,
        });
        let close = ui.receipt("first", false);
        assert!(ui.open("first_panel"));
        assert_eq!(ui.tree.focused(), Some(inside));
        if override_focus {
            assert!(ui.tree.set_focus_in(root, ui.node("inside_b")));
        }
        assert!(ui.acknowledge(close, false, 2));
        assert!(!ui.open("first_panel"));
        assert_eq!(ui.tree.focused(), Some(ui.node(expected)));
    }
}

#[test]
fn radial_release_does_not_reelect_a_filtered_sector_by_angle() {
    for explicit in [true, false] {
        let mut ui = Ui::new(SOURCE);
        let root = ui.root();
        let east = ui.node("east");
        let [x, y] = ui.center("dial");
        let point = if explicit {
            ui.center("east")
        } else {
            [x + 60.0, y]
        };
        if explicit {
            assert_eq!(ui.tree.hit_test(root, point), Some(east));
        }
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        ui.dispatch(InputEvent::PointerDown { id, button, point });
        assert!(ui.tree.pointer_capture(id).is_some());
        let filter = |node, _| node != east;
        ui.base.dispatch(
            &mut ui.tree,
            &mut ui.store,
            root,
            InputEvent::PointerUp { id, button, point },
            fret_core::input::DispatchOptions {
                hit_filter: Some(&filter),
                ..Default::default()
            },
        );
        assert_eq!(ui.value("dial"), &UiValue::Null);
        assert!(ui.tree.pointer_capture(id).is_none());
    }
}

#[test]
fn a_menu_dismisses_when_its_anchor_leaves_the_viewport() {
    let mut ui = Ui::new(
        r#"
@fret(1)
export component Main() {
    col(w: 100%, h: 100%) {
        row(h: 130px)
        menu(key: "menu", default_open: true, h: 30px) {
            row(w: 100px, h: 30px) as export part trigger
            row(key: "panel", w: 100px, h: 30px) as export part content {
                row(h: 30px, a11y_label: "Item") as export part item
            }
        }
    }
}
"#,
    );
    assert!(ui.open("panel"));
    for height in [100.0, 510.0] {
        ui.tree.layout(
            LayoutPass::new(ViewportMetrics::new([760.0, height])).with_text(&mut ui.text, 1.0),
        );
        ui.base.sync_layout(&mut ui.tree);
        assert!(!ui.open("panel"));
        assert_eq!(ui.value("menu"), &UiValue::Bool(false));
    }
}

#[test]
fn point_positioned_context_menu_dismisses_when_its_anchor_is_clipped() {
    let mut ui = Ui::new(
        r#"
@fret(1)
export component Main() {
    col(w: 100%, h: 100%) {
        row(h: 130px)
        context_menu(key: "context", h: 30px) {
            row(key: "trigger", w: 100px, h: 30px) as export part trigger
            row(key: "panel", w: 100px, h: 30px) as export part content {
                row(h: 30px, a11y_label: "Item") as export part item
            }
        }
    }
}
"#,
    );
    let root = ui.root();
    let trigger = ui.node("trigger");
    let request =
        SemanticActionRequest::new(&ui.tree, trigger, SemanticsActions::SHOW_CONTEXT_MENU, None);
    assert!(
        ui.base
            .show_context_menu(&mut ui.tree, &mut ui.store, root, SeatId::PRIMARY, request)
    );
    ui.pump(0);
    assert!(ui.open("panel"));
    assert!(matches!(
        ui.tree
            .surface_layers(root)
            .next()
            .unwrap()
            .placement_target,
        Some(PlacementTarget::Point(_))
    ));

    for height in [100.0, 510.0] {
        ui.tree
            .layout(LayoutPass::new(ViewportMetrics::new([760.0, height])));
        ui.base.sync_layout(&mut ui.tree);
        assert!(!ui.open("panel"));
        assert_eq!(ui.value("context"), &UiValue::Bool(false));
    }
}

#[test]
fn standalone_menu_drag_selects_but_an_immediate_release_keeps_it_open() {
    let source = r#"
@fret(1)
export component Main() {
    row(w: 760px, h: 510px) {
        menu(key: "menu") {
            row(key: "trigger", w: 100px, h: 30px) as export part trigger
            row(key: "panel", w: 100px, h: 30px) as export part content {
                menu_item_checkbox(
                    key: "item",
                    w: 100px,
                    h: 30px,
                    a11y_label: "Checked",
                ) as export part entry
            }
        }
    }
}
"#;
    for (drag, return_to_origin, elapsed, selected) in [
        (false, false, 50, false),
        (false, false, 200, false),
        (true, false, 50, true),
        (false, true, 50, true),
    ] {
        let mut ui = Ui::new(source);
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        let point = ui.center("trigger");
        ui.dispatch(InputEvent::PointerDown { id, button, point });
        ui.pump(0);
        assert!(ui.open("panel"));
        let point = if drag {
            ui.hover("item");
            ui.center("item")
        } else {
            // Reposition the opening under the pointer, as can happen on a placement flip.
            let surface = ui.root();
            let mut layer = ui.tree.surface_layers(surface).next().unwrap();
            layer.placement_target = Some(PlacementTarget::Point([point[0] - 8.0, point[1] - 8.0]));
            layer.placement.as_mut().unwrap().gap = 0.0;
            assert!(ui.tree.update_open_layer(surface, layer).is_ok());
            point
        };
        if return_to_origin {
            for at in [[point[0] + 120.0, point[1]], point] {
                ui.dispatch(InputEvent::PointerMove {
                    id,
                    point: at,
                    delta: [0.0; 2],
                });
            }
        }
        ui.pump(elapsed);
        assert_eq!(ui.tree.hit_test(ui.root(), point), Some(ui.node("item")));
        ui.dispatch(InputEvent::PointerUp { id, button, point });
        assert_eq!(ui.value("item"), &UiValue::Bool(selected));
        assert!(ui.open("panel"));
    }
}

#[test]
fn menubar_drag_release_does_not_pick_up_a_filtered_item() {
    let source = SOURCE.replace(
        CHECK_ITEM,
        &format!("{CHECK_ITEM} {{\n                            row &check_child(key: \"check_child\", w: 40px, h: 24px)\n                        }}"),
    );
    let mut ui = Ui::new(&source);
    let root = ui.root();
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    ui.dispatch(InputEvent::PointerDown {
        id,
        button,
        point: ui.center("first_trigger"),
    });
    ui.pump(0);
    assert_eq!(
        ui.tree.pointer_capture(id).map(|capture| capture.target),
        Some(ui.node("first_panel"))
    );
    let check = ui.node("check");
    let point = ui.center("check_child");
    ui.hover("check");
    let filter = |node, _| node != check;
    assert_eq!(
        ui.tree.hit_test_with(root, point, Some(&filter)),
        Some(ui.node("check_child"))
    );
    ui.base.dispatch(
        &mut ui.tree,
        &mut ui.store,
        root,
        InputEvent::PointerUp { id, button, point },
        fret_core::input::DispatchOptions {
            hit_filter: Some(&filter),
            ..Default::default()
        },
    );
    assert_eq!(ui.value("check"), &UiValue::Bool(false));
    assert!(ui.open("first_panel"));
    assert!(ui.tree.pointer_capture(id).is_none());
}

#[test]
fn right_click_switches_context_menus_across_zones() {
    let source = SOURCE.replace(
        "if dial_visible {",
        r#"context_menu(w: 240px, h: 50px) {
            row(key: "other_trigger", w: 240px, h: 50px) as export part trigger
            row(key: "other_panel", w: 110px, h: 32px) as export part content {
                row(a11y_label: "Inspect", w: 110px, h: 32px) as export part entry
            }
        }
        if dial_visible {"#,
    );
    let mut ui = Ui::new(&source);
    for zone in ["context_trigger", "other_trigger", "context_trigger"] {
        let [x, y] = ui.center(zone);
        let point = [x + 95.0, y];
        let id = PointerId::Mouse;
        let button = PointerButton::Secondary;
        ui.dispatch(InputEvent::PointerDown { id, button, point });
        ui.dispatch(InputEvent::PointerUp { id, button, point });
        ui.pump(0);
        assert_eq!(ui.open("context_panel"), zone == "context_trigger");
        assert_eq!(ui.open("other_panel"), zone == "other_trigger");
    }
}

#[test]
fn bar_press_drag_and_context_relocation_never_activate_the_wrong_item() {
    let mut ui = Ui::new(SOURCE);
    let button = PointerButton::Primary;
    let id = PointerId::Mouse;
    ui.dispatch(InputEvent::PointerDown {
        id,
        button,
        point: ui.center("first_trigger"),
    });
    ui.pump(0);
    assert!(ui.open("first_panel"));
    assert_eq!(
        ui.tree.pointer_capture(id).map(|capture| capture.target),
        Some(ui.node("first_panel"))
    );
    ui.hover("check");
    ui.dispatch(InputEvent::PointerUp {
        id,
        button,
        point: ui.center("check"),
    });
    assert_eq!(ui.value("check"), &UiValue::Bool(true));
    ui.key(KeyCode::Escape);
    let root = ui.root();
    let target = ui.node("context_trigger");
    let request =
        SemanticActionRequest::new(&ui.tree, target, SemanticsActions::SHOW_CONTEXT_MENU, None);
    assert!(
        ui.base
            .show_context_menu(&mut ui.tree, &mut ui.store, root, SeatId::PRIMARY, request)
    );
    ui.pump(0);
    for (offset, expected) in [(-30.0, -30.0), (32.0, -30.0), (-52.0, -52.0)] {
        let [x, y] = ui.center("context_trigger");
        let point = [x + offset, y];
        ui.dispatch(InputEvent::PointerDown {
            id,
            button: PointerButton::Secondary,
            point,
        });
        ui.dispatch(InputEvent::PointerUp {
            id,
            button: PointerButton::Secondary,
            point,
        });
        ui.pump(0);
        let layer = ui
            .tree
            .surface_layers(root)
            .find(|layer| layer.kind == LayerKind::Menu)
            .unwrap();
        assert_eq!(
            layer.placement_target,
            Some(PlacementTarget::Point([x + expected, y]))
        );
    }
}

#[test]
fn touch_context_hold_cancels_on_motion_or_multitouch_and_never_selects_on_release() {
    let mut ui = Ui::new(SOURCE);
    let point = ui.center("context_trigger");
    let first = PointerId::Touch(1);
    let second = PointerId::Touch(2);
    let button = PointerButton::Primary;
    for interruption in [
        InputEvent::PointerMove {
            id: first,
            point: [point[0] + 40.0, point[1]],
            delta: [40.0, 0.0],
        },
        InputEvent::PointerDown {
            id: second,
            point,
            button,
        },
        InputEvent::PointerCancel { id: first },
    ] {
        ui.dispatch(InputEvent::PointerDown {
            id: first,
            point,
            button,
        });
        ui.pump(280);
        ui.dispatch(interruption);
        ui.pump(250);
        assert!(!ui.open("context_panel"));
        for id in [first, second] {
            ui.dispatch(InputEvent::PointerCancel { id });
        }
    }
    ui.dispatch(InputEvent::PointerDown {
        id: first,
        point,
        button,
    });
    ui.pump(499);
    assert!(!ui.open("context_panel"));
    ui.pump(1);
    assert!(ui.open("context_panel"));
    ui.dispatch(InputEvent::PointerUp {
        id: first,
        point,
        button,
    });
    assert!(ui.open("context_panel"));
}

#[test]
fn outside_mouse_gesture_requires_both_endpoints_to_be_outside_the_chain() {
    let mut ui = Ui::new(SOURCE);
    for trigger in ["first_trigger", "second_trigger", "third_trigger"] {
        ui.activate(trigger, SeatId::PRIMARY).unwrap();
        ui.pump(0);
    }
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let outside = [720.0, 480.0];
    ui.dispatch(InputEvent::PointerDown {
        id,
        point: outside,
        button,
    });
    assert!(ui.open("third_panel"));
    ui.dispatch(InputEvent::PointerUp {
        id,
        point: ui.center("leaf"),
        button,
    });
    assert!(ui.open("third_panel"));
    ui.dispatch(InputEvent::PointerDown {
        id,
        point: outside,
        button,
    });
    ui.dispatch(InputEvent::PointerUp {
        id,
        point: outside,
        button,
    });
    for panel in ["first_panel", "second_panel", "third_panel"] {
        assert!(!ui.open(panel), "{panel}");
    }
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    Aim(SeatId, bool),
    Confirm(SeatId),
    Explicit,
    Cancel(SeatId),
    ReloadRadialCapture,
    RadioWrites,
    RemoveWinner,
}

fn replay(ops: &[UiOp]) -> Result<(), &'static str> {
    let mut ui = Ui::new(SOURCE);
    let root = ui.root();
    let mut expected = [None, None];
    for &op in ops {
        let dial = ui.base.control(ui.node("dial")).unwrap();
        match op {
            UiOp::Aim(seat, west) => {
                let target = ui.base.aim_radial_menu(
                    &mut ui.tree,
                    root,
                    seat,
                    dial,
                    [if west { -1.0 } else { 1.0 }, 0.0],
                    0.25,
                );
                let key = if west { "west" } else { "east" };
                if target != Some(ui.node(key)) {
                    return Err("wrong aim target");
                }
                expected[seat.0 as usize] = Some(key);
            }
            UiOp::Confirm(seat) => {
                let key = expected[seat.0 as usize].take();
                if ui.activate("dial", seat).is_some() != key.is_some()
                    || key.is_some_and(|key| ui.value("dial").as_str() != Some(key))
                {
                    return Err("radial confirmation crossed seats");
                }
            }
            UiOp::Explicit => {
                let target = ui.node("south");
                let request =
                    SemanticActionRequest::new(&ui.tree, target, SemanticsActions::ACTIVATE, None);
                ui.base.dispatch_semantic(
                    &mut ui.tree,
                    &mut ui.store,
                    root,
                    SeatId::PRIMARY,
                    request,
                );
                if ui.value("dial").as_str() != Some("south") {
                    return Err("explicit sector ignored");
                }
                expected[0] = None;
            }
            UiOp::Cancel(seat) => {
                ui.base.clear_radial_aim(&mut ui.tree, dial, root, seat);
                expected[seat.0 as usize] = None;
            }
            UiOp::ReloadRadialCapture => {
                let before = ui.value("dial").clone();
                let point = ui.center("dial");
                let id = PointerId::Mouse;
                let button = PointerButton::Primary;
                ui.dispatch(InputEvent::PointerDown { id, point, button });
                if ui.tree.pointer_capture(id).is_none() {
                    return Err("radial did not capture");
                }
                ui.set("dial_visible", false);
                ui.pump(0);
                if ui.base.state(dial).is_some() || ui.tree.pointer_capture(id).is_some() {
                    return Err("radial did not retire with its capture");
                }
                for event in [
                    InputEvent::PointerMove {
                        id,
                        point,
                        delta: [0.0; 2],
                    },
                    InputEvent::PointerUp { id, point, button },
                    InputEvent::PointerLeave { id },
                    InputEvent::PointerCancel { id },
                ] {
                    ui.dispatch(event);
                }
                ui.set("dial_visible", true);
                ui.pump(0);
                if ui.value("dial") != &UiValue::Null && ui.value("dial") != &before {
                    return Err("retired capture committed to a remounted radial");
                }
                expected = [None, None];
            }
            UiOp::RadioWrites => {
                ui.activate("edit_trigger", SeatId::PRIMARY);
                ui.pump(0);
                ui.set("show_two", true);
                ui.set("one", false);
                ui.set("two", false);
                ui.pump(0);
                ui.set("one", true);
                ui.set("two", true);
                ui.pump(0);
                let sum = ["one", "two"]
                    .iter()
                    .filter(|key| {
                        ui.tree
                            .pseudo_state(ui.node(key))
                            .contains(PseudoState::CHECKED)
                    })
                    .count();
                if sum != 1 {
                    return Err("radio projected more than one same-frame selection");
                }
                for key in ["one", "two"] {
                    let node = ui.node(key);
                    if ui.value(key).as_bool() != Some(true)
                        || ui.tree.pseudo_state(node).contains(PseudoState::CHECKED)
                            != ui
                                .tree
                                .semantic_flags(node)
                                .contains(SemanticsFlags::CHECKED)
                    {
                        return Err("radio projections diverged");
                    }
                }
                ui.key(KeyCode::Escape);
            }
            UiOp::RemoveWinner => {
                ui.activate("edit_trigger", SeatId::PRIMARY);
                ui.pump(0);
                ui.set("two", false);
                ui.set("show_two", true);
                ui.pump(0);
                ui.set("two", true);
                ui.pump(0);
                if !ui
                    .tree
                    .pseudo_state(ui.node("two"))
                    .contains(PseudoState::CHECKED)
                {
                    return Err("external write did not choose the new radio winner");
                }
                ui.set("show_two", false);
                ui.pump(0);
                if ui
                    .tree
                    .pseudo_state(ui.node("one"))
                    .contains(PseudoState::CHECKED)
                    != (ui.value("one").as_bool() == Some(true))
                {
                    return Err("retired winner did not reconcile the remaining canonical value");
                }
                ui.key(KeyCode::Escape);
            }
        }
    }
    Ok(())
}

#[test]
fn generated_radial_and_radio_sequences_shrink_on_invariant_failure() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let alternate = SeatId(1);
    let alphabet = [
        UiOp::Aim(SeatId::PRIMARY, false),
        UiOp::Aim(alternate, true),
        UiOp::Confirm(alternate),
        UiOp::Confirm(SeatId::PRIMARY),
        UiOp::Explicit,
        UiOp::Cancel(alternate),
        UiOp::ReloadRadialCapture,
        UiOp::RadioWrites,
        UiOp::RemoveWinner,
    ];
    let next = AtomicU64::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(24);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let alphabet = &alphabet;
            let next = &next;
            scope.spawn(move || {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= 24 {
                        break;
                    }
                    let mut random = seed;
                    let mut ops = alphabet.to_vec();
                    ops.extend((0..24).map(|_| {
                        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                        alphabet[(random >> 32) as usize % alphabet.len()]
                    }));
                    if let Err(issue) = replay(&ops) {
                        let minimal = shrink_ops(ops, |candidate| replay(candidate) == Err(issue));
                        panic!("{issue}: {minimal:?}");
                    }
                }
            });
        }
    });
}

#[derive(Clone, Copy, Debug)]
enum PanelOp {
    Open,
    Search,
    Hover,
    Wheel,
    RtlOpen,
    Tab,
    AcceptClose,
}

fn replay_panels(ops: &[PanelOp]) -> Result<(), &'static str> {
    let names = ["first", "second", "third"];
    let triggers = ["first_trigger", "second_trigger", "third_trigger"];
    let panels = ["first_panel", "second_panel", "third_panel"];
    let source = names.iter().fold(
        SOURCE.replace("col &surface(key: \"surface\"", "col &surface(key: \"surface\", direction: .rtl"),
        |source, name| {
            source.replace(
                &format!("menu &{name}(key: \"{name}\") as export part entry {{"),
                &format!(
                    "RequestedMenu &{name}(key: \"{name}\", open: {name}_open) as part entry = entry {{\n                    on open_change(open) => emit open_changed(open)"
                ),
            )
        },
    );
    let mut ui = Ui::new(&source);
    let mut depth = 0;
    let mut closing = None;
    let mut revision = 0;
    for &op in ops {
        if let Some(next) = closing {
            if matches!(op, PanelOp::AcceptClose) {
                let key = ui
                    .take_receipt(names[next], false)
                    .ok_or("close lost its receipt")?;
                revision += 1;
                if !ui.acknowledge(key, false, revision) {
                    return Err("close receipt was rejected");
                }
                if next == 0 {
                    closing = None;
                    depth = 0;
                    if ui.tree.focused() != Some(ui.node("after")) {
                        return Err("Tab did not leave the menu bar after close");
                    }
                } else {
                    closing = Some(next - 1);
                }
            }
        } else {
            let opening = match op {
                PanelOp::Open if depth == 0 => {
                    ui.activate(triggers[depth], SeatId::PRIMARY);
                    true
                }
                PanelOp::Hover if (1..3).contains(&depth) => {
                    ui.dispatch(InputEvent::PointerMove {
                        id: PointerId::Mouse,
                        point: ui.center(triggers[depth]),
                        delta: [18.0, 12.0],
                    });
                    ui.pump(180);
                    true
                }
                PanelOp::RtlOpen if (1..3).contains(&depth) => {
                    let _ = ui
                        .tree
                        .set_focus_in(ui.mount.root(), ui.node(triggers[depth]));
                    ui.key(KeyCode::Arrow(NavDirection::Left));
                    true
                }
                PanelOp::Search if depth == 1 => {
                    ui.pump(1000);
                    let _ = ui.tree.set_focus_in(ui.mount.root(), ui.node("check"));
                    ui.dispatch(InputEvent::TextCommit("recent".into()));
                    ui.key(KeyCode::Space);
                    if ui.tree.focused() != Some(ui.node("second_trigger"))
                        || ui.take_receipt("second", true).is_some()
                    {
                        return Err("typeahead ignored the submenu trigger or Space guard");
                    }
                    false
                }
                PanelOp::Wheel if depth == 3 => {
                    ui.dispatch(InputEvent::Wheel {
                        id: PointerId::Mouse,
                        point: ui.center("scroll"),
                        delta: [0.0, 24.0],
                        modifiers: Modifiers::default(),
                    });
                    ui.pump(250);
                    if ui.tree.scroll_offset(ui.node("scroll"))[1] <= 0.0 {
                        return Err("wheel did not reach the deep scroll panel");
                    }
                    false
                }
                PanelOp::Tab if depth != 0 => {
                    ui.key(KeyCode::Tab);
                    closing = Some(depth - 1);
                    false
                }
                _ => false,
            };
            if opening {
                let key = ui
                    .take_receipt(names[depth], true)
                    .ok_or("menu did not request open")?;
                revision += 1;
                if !ui.acknowledge(key, true, revision) {
                    return Err("open receipt was rejected");
                }
                depth += 1;
            }
        }
        if panels
            .iter()
            .enumerate()
            .any(|(index, panel)| ui.open(panel) != (index < depth))
        {
            return Err("live menu chain diverged before transaction completion");
        }
    }
    Ok(())
}

#[test]
fn generated_nested_menu_sequences_shrink_on_invariant_failure() {
    use PanelOp::{AcceptClose, Hover, Open, RtlOpen, Search, Tab, Wheel};
    let alphabet = [Open, Hover, Search, RtlOpen, Wheel, Tab, AcceptClose];
    for seed in 0..12_u64 {
        let mut random = seed;
        let mut ops = vec![
            Open,
            Search,
            Hover,
            RtlOpen,
            Wheel,
            Tab,
            AcceptClose,
            AcceptClose,
            AcceptClose,
        ];
        ops.extend((0..24).map(|_| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            alphabet[(random >> 32) as usize % alphabet.len()]
        }));
        if let Err(issue) = replay_panels(&ops) {
            let minimal = shrink_ops(ops, |candidate| replay_panels(candidate) == Err(issue));
            panic!("{issue}: {minimal:?}");
        }
    }
}

fn shrink_ops<T: Copy>(mut ops: Vec<T>, fails: impl Fn(&[T]) -> bool) -> Vec<T> {
    let mut partitions = 2;
    while !ops.is_empty() {
        let chunk = ops.len().div_ceil(partitions);
        if let Some(candidate) = (0..ops.len()).step_by(chunk).find_map(|start| {
            let mut candidate = ops.clone();
            candidate.drain(start..(start + chunk).min(ops.len()));
            fails(&candidate).then_some(candidate)
        }) {
            ops = candidate;
            partitions = partitions.saturating_sub(1).max(2);
        } else if partitions >= ops.len() {
            break;
        } else {
            partitions = (partitions * 2).min(ops.len());
        }
    }
    ops
}
