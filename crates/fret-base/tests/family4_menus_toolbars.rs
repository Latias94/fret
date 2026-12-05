use std::time::Duration;

use fret_base::{BaseRuntime, ControlEvent, ControlInput, EditKey, PortDelta, WriteOutcome};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerButton,
    PointerId, PseudoState, SeatId, UiAction, UiTree,
    behaviors::{FocusScope, Interaction, LayerKind, PlacementTarget},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{HasPopup, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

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
template Main {
    box &surface {
        key: "surface"
        width: 760px
        height: 510px
        flex-direction: "column"
        button &before {
            key: "before"
            value: "Before"
            width: 80px
            height: 32px
        }
        menu_bar &bar {
            key: "bar"
            height: 32px
            menu &first @part(entry) {
                key: "first"
                text &first_trigger @part(trigger) {
                    key: "first_trigger"
                    value: "File"
                    aria-label: "File"
                    width: 88px
                    height: 32px
                }
                box &first_panel @part(content) {
                    key: "first_panel"
                    width: 132px
                    height: 100px
                    flex-direction: "column"
                    menu &second @part(entry) {
                        key: "second"
                        box &second_trigger @part(trigger) {
                            key: "second_trigger"
                            aria-label: "Recent"
                            width: 132px
                            height: 32px
                        }
                        box &second_panel @part(content) {
                            key: "second_panel"
                            width: 132px
                            height: 96px
                            flex-direction: "column"
                            menu &third @part(entry) {
                                key: "third"
                                box &third_trigger @part(trigger) {
                                    key: "third_trigger"
                                    aria-label: "Projects"
                                    width: 132px
                                    height: 32px
                                }
                                box &third_panel @part(content) {
                                    key: "third_panel"
                                    width: 138px
                                    height: 76px
                                    flex-direction: "column"
                                    scroll_view &scroll {
                                        key: "scroll"
                                        width: 138px
                                        height: 76px
                                        scroll-axis: "vertical"
                                        focusable: false
                                        box {
                                            width: 138px
                                            flex-direction: "column"
                                            flex-shrink: 0
                                            menu_item &leaf @part(entry) {
                                                key: "leaf"
                                                aria-label: "Open project"
                                                on select => emit select_leaf()
                                                height: 28px
                                                flex-shrink: 0
                                            }
                                            box &plain @part(entry) {
                                                key: "plain"
                                                aria-label: "Open archive"
                                                height: 28px
                                                flex-shrink: 0
                                            }
                                            box {
                                                height: 240px
                                                flex-shrink: 0
                                            }
                                        }
                                    }
                                }
                            }
                            box &other @part(item) {
                                key: "other"
                                aria-label: "Old"
                                height: 32px
                            }
                        }
                    }
                    menu_item_checkbox &check @part(entry) {
                        key: "check"
                        aria-label: "Remember files"
                        height: 32px
                    }
                    box &disabled @part(item) {
                        key: "disabled"
                        aria-label: "Recent duplicates"
                        disabled: true
                        height: 32px
                    }
                }
            }
            menu &edit @part(entry) {
                key: "edit"
                text &edit_trigger @part(trigger) {
                    key: "edit_trigger"
                    value: "Edit"
                    aria-label: "Edit"
                    width: 88px
                    height: 32px
                }
                box &edit_panel @part(content) {
                    key: "edit_panel"
                    width: 120px
                    height: 60px
                    flex-direction: "column"
                    menu_item_radio &one @part(entry) {
                        key: "one"
                        group: "mode"
                        aria-label: "One"
                        value: one
                        height: 28px
                    }
                    if (show_two) {
                        menu_item_radio &two @part(entry) {
                            key: "two"
                            group: "mode"
                            aria-label: "Two"
                            value: two
                            height: 28px
                        }
                    }
                }
            }
        }
        button &after {
            key: "after"
            value: "After"
            width: 80px
            height: 32px
        }
        context_menu &context {
            key: "context"
            width: 240px
            height: 50px
            box &context_trigger @part(trigger) {
                key: "context_trigger"
                width: 240px
                height: 50px
                aria-label: "Scene"
            }
            box &context_panel @part(content) {
                key: "context_panel"
                width: 110px
                height: 32px
                box @part(entry) {
                    aria-label: "Rename"
                    width: 110px
                    height: 32px
                }
            }
        }
        if (dial_visible) {
            radial_menu &dial {
                key: "dial"
                width: 200px
                height: 150px
                box &east @part(item) {
                    key: "east"
                    item-key: "east"
                    aria-label: "East"
                    width: 36px
                    height: 26px
                }
                box &south @part(item) {
                    key: "south"
                    item-key: "south"
                    aria-label: "South"
                    width: 36px
                    height: 26px
                }
                box &west @part(item) {
                    key: "west"
                    item-key: "west"
                    aria-label: "West"
                    width: 36px
                    height: 26px
                }
                box &north @part(item) {
                    key: "north"
                    item-key: "north"
                    aria-label: "North"
                    width: 36px
                    height: 26px
                }
            }
        }
        toolbar &toolbar {
            key: "toolbar"
            orientation: "vertical"
            width: 130px
            height: 80px
            flex-direction: "column"
            button &create @part(item) {
                key: "create"
                value: "Create"
                height: 28px
            }
            button &delete @part(item) {
                key: "delete"
                value: "Delete"
                height: 28px
            }
        }
    }
}
"#;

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
        let mut tree = UiTree::new();
        let mut base = BaseRuntime::default();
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
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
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
        let _ = self.tree.tick_caret(elapsed.as_secs_f32());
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
            .find(|&node| self.tree.key(node) == Some(key))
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
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Modifiers::default()),
            repeat: false,
        });
    }

    fn center(&self, key: &str) -> [f32; 2] {
        let rect = self.tree.visual_bounds(self.node(key)).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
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
            .drain_actions(&mut self.tree)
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
            "height: 100px\n                    flex-direction",
            "height: 160px\n                    flex-direction",
        )
        .replace(
            "menu_item_checkbox &check @part(entry) {",
            r#"
                    menu_item &plain_sibling @part(entry) {
                        key: "plain_sibling"; aria-label: "Preview"; width: 132px; height: 32px
                        on select => emit select_leaf()
                    }
                    menu_item_radio &radio_sibling @part(entry) {
                        key: "radio_sibling"; aria-label: "Vector"; width: 132px; height: 32px
                    }
                    menu_item_checkbox &check @part(entry) {"#,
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
        ui.store.drain_actions(&mut ui.tree);
        ui.hover(target);
        ui.pump(200);
        assert!(ui.open("first_panel"));
        assert!(!ui.open("second_panel"), "{target}");
        assert_eq!(ui.tree.state_attr(panel, "data-state"), Some("closed"));
        assert_eq!(ui.tree.focused(), Some(ui.node(target)), "{target}");
        assert_eq!(ui.value("check"), &UiValue::Bool(false));
        assert_eq!(ui.value("radio_sibling"), &UiValue::Bool(false));
        assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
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
        "aria-label: \"Recent\"\n                            width: 132px",
        "aria-label: \"Export\"\n                            width: 80px",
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
        "menu &second @part(entry) {",
        "menu &second @part(entry) {\n                open: second_open\n                on open-change(open) => emit open_changed(open)",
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
                &format!("menu &{name} @part(entry) {{"),
                &format!(
                    "menu &{name} @part(entry) {{\n                open: {name}_open\n                on open-change(open) => emit open_changed(open)"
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
    let actions = ui.store.drain_actions(&mut ui.tree);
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
            "menu &second @part(entry) {",
            "menu &second @part(entry) {\n                open: second_open",
        );
        if pending {
            source = source.replace(
                "menu &third @part(entry) {",
                "menu &third @part(entry) {\n                open: third_open\n                on open-change(open) => emit open_changed(open)",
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
        "box &other @part(item) {\n                                key: \"other\"\n                                aria-label: \"Old\"\n                                height: 32px\n                            }",
        r#"
        menu &sibling @part(entry) {
            key: "sibling"
            box &sibling_trigger @part(trigger) { key: "sibling_trigger"; aria-label: "Archive"; width: 132px; height: 32px }
            box &sibling_panel @part(content) {
                key: "sibling_panel"
                width: 132px
                height: 32px
                menu_item @part(entry) { aria-label: "Browse"; width: 132px; height: 32px }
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
            "menu &first @part(entry) {",
            "menu &first @part(entry) {\n                open: first_open\n                on open-change(open) => emit open_changed(open)",
        )
        .replace(
            "menu &edit @part(entry) {",
            "menu &edit @part(entry) {\n                open: edit_open ?? false\n                on open-change(open) => emit open_changed(open)",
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
            "text &first_trigger @part(trigger) {\n                    key: \"first_trigger\"\n                    value: \"File\"\n                    aria-label: \"File\"\n                    width: 88px\n                    height: 32px\n                }",
            r#"
        if (replace_trigger ?? false) {
            button &replacement("New File") @part(trigger) { key: "replacement"; width: 88px; height: 32px }
        } else {
            text &first_trigger("File") @part(trigger) { key: "first_trigger"; aria-label: "File"; width: 88px; height: 32px }
        }
    "#,
        )
        .replace(
            "menu &edit @part(entry) {",
            r#"
            box {
                aria-hidden: true
                box &hidden_item @part(entry) { key: "hidden_item"; aria-label: "Hidden"; width: 80px; height: 32px }
            }
            box &bare @part(item) { key: "bare"; aria-label: "Search"; width: 80px; height: 32px }
            box &bare_disabled @part(entry) { key: "bare_disabled"; aria-label: "View"; disabled: true; width: 80px; height: 32px }
            menu &edit @part(entry) {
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
        "menu &third @part(entry) {",
        "menu &third @part(entry) {\n                open: third_open\n                on open-change(open) => emit open_changed(open)",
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
        "menu &first @part(entry) {",
        "menu &first @part(entry) {\n                open: first_open\n                on open-change(open) => emit open_changed(open)",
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
    assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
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
    let source = SOURCE.replace(
        "group: \"mode\"",
        "group: \"mode\"; on change(checked) => emit radio_changed(checked)",
    );
    for remove_winner in [false, true] {
        let mut ui = Ui::new(&source);
        ui.set("one", false);
        ui.set("two", false);
        ui.pump(0);
        ui.activate("edit_trigger", SeatId::PRIMARY).unwrap();
        ui.pump(0);
        for (name, revision) in [("one", 10), ("two", 11)] {
            ui.activate(name, SeatId::PRIMARY).unwrap();
            let receipt = ui.receipt(name, true);
            ui.base.take_delta();
            assert!(ui.acknowledge(receipt, true, revision));
        }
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
fn keyboard_uses_current_rtl_panel_and_tab_leaves_the_bar() {
    let mut ui = Ui::new(&SOURCE.replace(
        "box &surface {",
        "box &surface {\n        direction: \"rtl\"",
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
fn tab_waits_for_menu_close_receipt_and_does_not_override_new_focus() {
    let source = SOURCE.replace(
        "menu &first @part(entry) {",
        "menu &first @part(entry) {\n                open: first_open\n                on open-change(open) => emit open_changed(open)",
    ).replace(
        "box &disabled @part(item) {\n                        key: \"disabled\"\n                        aria-label: \"Recent duplicates\"\n                        disabled: true\n                        height: 32px\n                    }",
        "button &inside_a(\"Internal A\") { key: \"inside_a\"; height: 18px }\n                    button &inside_b(\"Internal B\") { key: \"inside_b\"; height: 18px }",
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
        template Main {
            box {
                width: 100%
                height: 100%
                flex-direction: "column"
                box { height: 130px; flex-shrink: 0 }
                menu {
                    key: "menu"
                    default-open: true
                    height: 30px
                    flex-shrink: 0
                    box @part(trigger) { width: 100px; height: 30px }
                    box @part(content) {
                        key: "panel"
                        width: 100px
                        height: 30px
                        box @part(item) { height: 30px; aria-label: "Item" }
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
        template Main {
            box {
                width: 100%
                height: 100%
                flex-direction: "column"
                box { height: 130px; flex-shrink: 0 }
                context_menu {
                    key: "context"
                    height: 30px
                    flex-shrink: 0
                    box @part(trigger) { key: "trigger"; width: 100px; height: 30px }
                    box @part(content) {
                        key: "panel"
                        width: 100px
                        height: 30px
                        box @part(item) { height: 30px; aria-label: "Item" }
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
        template Main {
            box {
                width: 760px
                height: 510px
                menu {
                    key: "menu"
                    box @part(trigger) { key: "trigger"; width: 100px; height: 30px }
                    box @part(content) {
                        key: "panel"
                        width: 100px
                        height: 30px
                        menu_item_checkbox @part(entry) {
                            key: "item"
                            width: 100px
                            height: 30px
                            aria-label: "Checked"
                        }
                    }
                }
            }
        }
    "#;
    for (drag, elapsed, selected) in [(false, 50, false), (false, 200, true), (true, 50, true)] {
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
        "menu_item_checkbox &check @part(entry) {",
        "menu_item_checkbox &check @part(entry) {\n                        box &check_child { key: \"check_child\"; width: 40px; height: 24px }",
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
        "if (dial_visible) {",
        r#"context_menu {
            width: 240px
            height: 50px
            box @part(trigger) { key: "other_trigger"; width: 240px; height: 50px }
            box @part(content) {
                key: "other_panel"
                width: 110px
                height: 32px
                box @part(entry) { aria-label: "Inspect"; width: 110px; height: 32px }
            }
        }
        if (dial_visible) {"#,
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
    for offset in [-30.0, 32.0] {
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
        assert_eq!(layer.placement_target, Some(PlacementTarget::Point(point)));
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
                    .filter(|key| ui.value(key).as_bool() == Some(true))
                    .count();
                if sum != 1 {
                    return Err("radio did not normalize same-frame writes");
                }
                for key in ["one", "two"] {
                    let node = ui.node(key);
                    let checked = ui.value(key).as_bool() == Some(true);
                    if checked
                        != ui
                            .tree
                            .semantic_flags(node)
                            .contains(SemanticsFlags::CHECKED)
                        || checked != ui.tree.pseudo_state(node).contains(PseudoState::CHECKED)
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
                ui.pump(0);
                ui.set("show_two", true);
                ui.set("two", true);
                ui.pump(0);
                if ui.value("two").as_bool() != Some(true) {
                    return Err("external write did not choose the new radio winner");
                }
                ui.set("show_two", false);
                ui.pump(0);
                if ui.value("one").as_bool() != Some(false) {
                    return Err("retired winner resurrected a stale member");
                }
                ui.key(KeyCode::Escape);
            }
        }
    }
    Ok(())
}

#[test]
fn generated_radial_and_radio_sequences_shrink_on_invariant_failure() {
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
    for seed in 0..24_u64 {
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
        SOURCE.replace("box &surface {", "box &surface {\n        direction: \"rtl\""),
        |source, name| {
            source.replace(
                &format!("menu &{name} @part(entry) {{"),
                &format!(
                    "menu &{name} @part(entry) {{\n                open: {name}_open\n                on open-change(open) => emit open_changed(open)"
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
