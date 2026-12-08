use std::time::Duration;

use fret_base::{
    BaseRuntime, ControlAttachErrorKind, ControlEvent, ControlId, ControlInput, EditKey,
    WriteOutcome,
};

#[test]
fn accordion_rejects_unmatched_and_duplicate_static_keys() {
    let source = r#"
        @fret(1)

        template Main {
            accordion &fold { key: "fold";
                box @part(trigger) {
                    item-key: "one"
                }
                box @part(content) {
                    item-key: "one"
                }
            }
        }
    "#;
    let mut tree = fret_core::UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut runtime = fret_base::BaseRuntime::default();
    let mut mount = runtime
        .mount(
            &mut tree,
            &mut store,
            fret_data::parse_blueprint(source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    for (candidate, expected) in [
        (
            source.replace("@part(content) {\n                    item-key: \"one\"", "@part(content) {\n                    item-key: \"two\""),
            "unmatched key",
        ),
        (
            source.replace(
                "box @part(trigger) {\n                    item-key: \"one\"\n                }",
                "box @part(trigger) { item-key: \"one\" }\n                box @part(trigger) { item-key: \"one\" }",
            ),
            "duplicate key",
        ),
    ] {
        let error = runtime
            .reload(
                &mut tree,
                &mut store,
                &mut mount,
                fret_data::parse_blueprint(&candidate).unwrap(),
            )
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(mount.root(), root);
    }
    let dynamic = source.replace(
        "@part(content) {\n                    item-key: \"one\"",
        "@part(content) {\n                    item-key: dynamic_key",
    );
    runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            fret_data::parse_blueprint(&dynamic).unwrap(),
        )
        .unwrap();
    let conditional = source.replace(
        "box @part(content) {\n                    item-key: \"one\"\n                }",
        r#"box @part(trigger) { item-key: "two" }
                if (true) { box @part(content) { item-key: "one" } }
                if (false) { box @part(content) { item-key: "two" } }"#,
    );
    runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            fret_data::parse_blueprint(&conditional).unwrap(),
        )
        .unwrap();
}
use fret_core::{
    ActiveInputDevice, ChangeSource, InputEvent, InputRoutePolicy, InputRoutingVerdict, KeyCode,
    KeyStroke, Modifiers, NavDirection, NodeId, NodeKind, PointerButton, PointerId, PseudoState,
    SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const SOURCE: &str = r#"
@fret(1)

action file_sample() = "file_sample"
style (.paper) {
    opacity: 0.9
}
template Solarium {
    box {
        width: 480px
        height: 640px
        flex-direction: "column"
        collapsible &ledger { key: "ledger";
            default-open: true
            reveal-duration: 100
            box {
                text &ledger_handle @part(trigger) { key: "ledger_handle";
                    value: "Inventory"
                    class: "paper"
                    width: 140px
                    height: 24px
                }
            }
            box &ledger_content @part(content) { key: "ledger_content";
                height: 36px
                button &ledger_action { key: "ledger_action";
                    value: "Inventory action"
                    width: 140px
                    height: 26px
                }
            }
        }
        accordion &books { key: "books";
            multiple: true
            reveal-duration: 0
            box {
                flex-direction: "column"
                text &seed_button @part(trigger) { key: "seed_button";
                    value: "Seed"
                    item-key: "seed"
                    height: 22px
                }
                box &seed_details @part(content) { key: "seed_details";
                    item-key: "seed"
                    height: 20px
                }
                text &soil_button @part(trigger) { key: "soil_button";
                    value: "Soil"
                    item-key: "soil"
                    height: 22px
                }
                box &soil_details @part(content) { key: "soil_details";
                    item-key: "soil"
                    height: 20px
                }
            }
        }
        tabs &seasons { key: "seasons";
            default-value: "spring"
            keep-lifecycle: "destroy"
            indicator-duration: 100
            box @part(strip) {
                flex-direction: "row"
                width: 320px
                height: 36px
                text &spring_tab @part(tab) { key: "spring_tab";
                    value: "Spring"
                    item-key: "spring"
                    width: 70px
                }
                text &summer_tab @part(tab) { key: "summer_tab";
                    value: "Summer"
                    item-key: "summer"
                    width: 90px
                    disabled: hide_summer
                }
                text &autumn_tab @part(tab) { key: "autumn_tab";
                    value: "Autumn"
                    item-key: "autumn"
                    width: 80px
                }
                box &marker @part(indicator) { key: "marker";
                    height: 2px
                }
            }
            box {
                flex-direction: "column"
                box @part(panel) {
                    item-key: "spring"
                    height: 24px
                    text &buds { key: "buds";
                        value: "Buds"
                    }
                }
                box @part(panel) {
                    item-key: "summer"
                    height: 24px
                    text &fruit { key: "fruit";
                        value: "Fruit"
                    }
                }
                box @part(panel) {
                    item-key: "autumn"
                    height: 24px
                    text &leaves { key: "leaves";
                        value: "Leaves"
                    }
                }
            }
        }
        menu_bar &bench { key: "bench";
            flex-direction: "row"
            menu &tools @part(entry) { key: "tools";
                width: 90px
                text &tools_tab @part(trigger) { key: "tools_tab";
                    value: "Tools"
                    width: 90px
                    height: 26px
                }
                box &tools_items @part(content) { key: "tools_items";
                    width: 102px
                    height: 75px
                    flex-direction: "column"
                    menu_item &restricted @part(entry) { key: "restricted";
                        disabled: true
                        aria-label: "Restricted"
                        height: 25px
                    }
                    menu_item_checkbox &wash @part(entry) { key: "wash";
                        aria-label: "Wash"
                        height: 25px
                    }
                    menu_item &file @part(entry) { key: "file";
                        on select => emit file_sample()
                        aria-label: "File sample"
                        height: 25px
                    }
                }
            }
            menu &plants @part(entry) { key: "plants";
                width: 100px
                text &plants_tab @part(trigger) { key: "plants_tab";
                    value: "Plants"
                    width: 100px
                    height: 26px
                }
                box &plants_items @part(content) { key: "plants_items";
                    width: 108px
                    height: 55px
                    flex-direction: "column"
                    menu_item_radio &tree_choice @part(entry) { key: "tree_choice";
                        group: "species"
                        default-value: true
                        height: 25px
                    }
                    menu_item_radio &fern_choice @part(entry) { key: "fern_choice";
                        group: "species"
                        height: 25px
                    }
                }
            }
        }
        context_menu &context { key: "context";
            box &worktop @part(trigger) { key: "worktop";
                width: 140px
                height: 28px
            }
            box &context_items @part(content) { key: "context_items";
                width: 102px
                height: 44px
                text @part(item) {
                    value: "Sample"
                    item-key: "sample"
                    height: 26px
                }
            }
        }
        radial_menu &dial { key: "dial";
            width: 160px
            height: 160px
            deadzone: 20
            box &east @part(item) { key: "east";
                item-key: "east"
                width: 32px
                height: 26px
            }
            box &south @part(item) { key: "south";
                item-key: "south"
                width: 32px
                height: 26px
            }
            box &west @part(item) { key: "west";
                item-key: "west"
                width: 32px
                height: 26px
            }
            box &north @part(item) { key: "north";
                item-key: "north"
                width: 32px
                height: 26px
            }
        }
    }
}
"#;

struct Harness {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Harness {
    fn new() -> Self {
        Self::from_source(SOURCE)
    }

    fn from_source(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (path, value) in [
            ("hide_summer", UiValue::Bool(false)),
            ("tools_open", UiValue::Bool(false)),
            ("plants_open", UiValue::Bool(false)),
            ("tree_checked", UiValue::Bool(true)),
            ("fern_checked", UiValue::Bool(true)),
            ("caption", UiValue::from("Buds")),
        ] {
            let path = store.path(path);
            assert!(store.set(path, value));
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Solarium",
                Default::default(),
            )
            .unwrap();
        let mut ui = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
        };
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        let viewport = ViewportMetrics::new([480.0, 640.0]);
        for _ in 0..2 {
            self.tree
                .layout(LayoutPass::new(viewport).with_text(&mut self.text, 1.0));
            self.runtime.sync_layout(&mut self.tree);
        }
    }

    fn find(&self, key: &str) -> Option<NodeId> {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
    }

    fn node(&self, key: &str) -> NodeId {
        self.find(key)
            .unwrap_or_else(|| panic!("missing node {key}"))
    }

    fn control(&self, key: &str) -> ControlId {
        self.runtime.control(self.node(key)).unwrap()
    }

    fn value(&self, key: &str) -> &UiValue {
        self.runtime
            .state(self.control(key))
            .unwrap()
            .accepted_value()
    }

    fn activate(&mut self, key: &str) -> bool {
        let target = self.node(key);
        self.runtime
            .handle(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                ControlInput {
                    target,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Keyboard,
                    event: ControlEvent::Activate,
                },
            )
            .is_some()
    }

    fn dispatch(&mut self, event: InputEvent) -> fret_core::InputResponse {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn key(&mut self, key: KeyCode, modifiers: Modifiers) -> bool {
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        })
        .consumed
    }

    fn flush(&mut self) {
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn open_request(&mut self, menu: &str, open: bool) -> EditKey {
        let actions = self
            .store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            action @ UiAction::Trigger {
                source,
                payload: Some(UiValue::Bool(requested)),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one open change request, got {actions:?}");
        };
        assert_eq!(*source, self.node(menu));
        assert_eq!(*requested, open);
        self.runtime.edit_key_for_action(action).unwrap()
    }

    fn acknowledge(&mut self, key: EditKey, open: bool, revision: u64) {
        assert!(self.runtime.acknowledge_write(
            &mut self.tree,
            &mut self.store,
            key,
            WriteOutcome::Accepted {
                canonical: UiValue::Bool(open),
                revision
            },
        ));
        self.layout();
    }

    fn advance(&mut self, frame: u64, millis: u64) {
        self.runtime.advance(
            &mut self.tree,
            &mut self.store,
            frame,
            Duration::from_millis(millis),
        );
    }
}

fn controlled_menus() -> Harness {
    let source = SOURCE
        .replacen(
            r#"action file_sample() = "file_sample""#,
            r#"action file_sample() = "file_sample"; action menu_open(Bool) = "menu_open""#,
            1,
        )
        .replace(
            "menu &tools @part(entry) { key: \"tools\";",
            "menu &tools @part(entry) { key: \"tools\";\n                open: tools_open\n                on open_change(open) => emit menu_open(open)",
        )
        .replace(
            "menu &plants @part(entry) { key: \"plants\";",
            "menu &plants @part(entry) { key: \"plants\";\n                open: plants_open\n                on open_change(open) => emit menu_open(open)",
        );
    Harness::from_source(&source)
}

#[test]
fn menu_store_close_freezes_payload_before_exit_motion() {
    let source = SOURCE
        .replace(
            "menu &tools @part(entry) { key: \"tools\";",
            "menu &tools @part(entry) { key: \"tools\";\n                open: tools_open",
        )
        .replace(
            "box &tools_items @part(content) { key: \"tools_items\";",
            "box &tools_items @part(content) { key: \"tools_items\";\n                    text &title(caption) { key: \"title\" }",
        );
    let mut ui = Harness::from_source(&source);
    for (path, value) in [("tools_open", true.into()), ("caption", "Tools".into())] {
        let key = ui.store.path(path);
        assert!(ui.store.set(key, value));
    }
    ui.flush();
    ui.layout();
    let popup = ui.node("tools_items");
    let title = ui.node("title");
    assert!(ui.tree.layers().contains(popup));
    ui.tree.set_exit_transition(popup, true);
    for (path, value) in [("caption", "".into()), ("tools_open", false.into())] {
        let key = ui.store.path(path);
        assert!(ui.store.set(key, value));
    }
    ui.flush();
    assert!(ui.tree.pseudo_state(popup).contains(PseudoState::EXITING));
    assert_eq!(
        ui.tree.kind(title),
        Some(&fret_core::NodeKind::Text("Tools".into()))
    );
    assert!(!ui.tree.eligibility(popup).is_focus_eligible());
}

#[test]
fn bound_menu_radios_project_one_selection_per_group() {
    let source = SOURCE
        .replace(
            "group: \"species\"\n                        default-value: true",
            "group: \"species\"\n                        value <=> tree_checked",
        )
        .replace(
            "menu_item_radio &fern_choice @part(entry) { key: \"fern_choice\";",
            "menu_item_radio &fern_choice @part(entry) { key: \"fern_choice\";\n                        value <=> fern_checked",
        );
    let mut ui = Harness::from_source(&source);
    assert!(ui.activate("plants_tab"));
    let checked = |ui: &Harness, id| {
        ui.tree
            .pseudo_state(ui.node(id))
            .contains(PseudoState::CHECKED)
    };
    assert_ne!(checked(&ui, "tree_choice"), checked(&ui, "fern_choice"));

    let initially_checked = if checked(&ui, "tree_choice") {
        "tree_choice"
    } else {
        "fern_choice"
    };
    let next = if initially_checked == "tree_choice" {
        "fern_choice"
    } else {
        "tree_choice"
    };
    assert!(ui.activate(next));
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let receipt = |name| {
        let node = ui.node(name);
        actions
            .iter()
            .find_map(|action| match action {
                UiAction::SetPath {
                    source,
                    phase: fret_core::EditPhase::Commit,
                    ..
                } if *source == node => ui.runtime.edit_key_for_action(action),
                _ => None,
            })
            .unwrap()
    };
    let winner = receipt(next);
    let loser = receipt(initially_checked);
    assert_eq!(winner.tx, loser.tx);
    ui.acknowledge(winner, true, 2);
    assert!(checked(&ui, initially_checked));
    ui.acknowledge(loser, false, 2);
    assert!(checked(&ui, next));
    assert!(!checked(&ui, initially_checked));
    assert_eq!(
        ui.tree.state_attr(ui.node(next), "data-state"),
        Some("checked")
    );
    assert_eq!(
        ui.tree.state_attr(ui.node(initially_checked), "data-state"),
        Some("unchecked")
    );
}

#[test]
fn a_canonical_open_receipt_releases_the_menu_dismissal_attempt() {
    for outside_click in [false, true] {
        let mut ui = controlled_menus();
        let content = ui.node("tools_items");
        assert!(ui.activate("tools_tab"));
        let opening = ui.open_request("tools", true);
        ui.acknowledge(opening, true, 1);
        assert!(ui.key(KeyCode::Escape, Modifiers::default()));
        let first = ui.open_request("tools", false);
        ui.acknowledge(first, true, 2);
        assert_eq!(ui.tree.layer_surface(content), Some(ui.mount.root()));

        if outside_click {
            let point = [470.0, 630.0];
            let id = PointerId::Mouse;
            let button = PointerButton::Primary;
            ui.dispatch(InputEvent::PointerDown { id, point, button });
            ui.dispatch(InputEvent::PointerUp { id, point, button });
        } else {
            assert!(ui.key(KeyCode::Escape, Modifiers::default()));
        }
        let second = ui.open_request("tools", false);
        assert_ne!(second, first);
        ui.acknowledge(second, false, 3);
        assert!(ui.tree.layer_surface(content).is_none());
    }
}

#[test]
fn controlled_menu_bar_completes_arrow_switches_after_the_close_receipt() {
    let mut ui = controlled_menus();
    let root = ui.mount.root();
    assert!(ui.activate("tools_tab"));
    let opening = ui.open_request("tools", true);
    ui.acknowledge(opening, true, 1);

    for (direction, previous, next, trigger, revision) in [
        (NavDirection::Right, "tools", "plants", "plants_tab", 2),
        (NavDirection::Left, "plants", "tools", "tools_tab", 4),
    ] {
        let previous_content = ui.node(&format!("{previous}_items"));
        let next_content = ui.node(&format!("{next}_items"));
        let previous_focus = ui.tree.focused().unwrap();
        assert!(ui.key(KeyCode::Arrow(direction), Modifiers::default()));
        let closing = ui.open_request(previous, false);
        assert_eq!(ui.tree.focused(), Some(previous_focus));
        assert_eq!(ui.tree.layer_surface(previous_content), Some(root));
        assert!(ui.tree.layer_surface(next_content).is_none());

        ui.acknowledge(closing, false, revision);
        assert!(ui.tree.layer_surface(previous_content).is_none());
        assert_eq!(ui.tree.focused(), Some(ui.node(trigger)));
        let opening = ui.open_request(next, true);
        ui.acknowledge(opening, true, revision + 1);
        assert_eq!(ui.tree.layer_surface(next_content), Some(root));
        let focused = ui.tree.focused().unwrap();
        assert_eq!(
            ui.tree.parent(focused),
            Some(next_content),
            "{next} focused {:?}",
            ui.tree.key(focused)
        );
    }
}

#[test]
fn menu_bar_arrows_retire_the_previous_panel_without_exit_overlap() {
    let mut ui = controlled_menus();
    let root = ui.mount.root();
    let tools = ui.node("tools_items");
    let plants = ui.node("plants_items");
    ui.tree.set_exit_transition(tools, true);
    assert!(ui.activate("tools_tab"));
    let opening = ui.open_request("tools", true);
    ui.acknowledge(opening, true, 1);

    let right = KeyCode::Arrow(NavDirection::Right);
    assert!(ui.key(right.clone(), Modifiers::default()));
    let closing = ui.open_request("tools", false);
    ui.acknowledge(closing, false, 2);
    assert_eq!(ui.tree.layer_surface(tools), None);
    assert!(!ui.tree.pseudo_state(tools).contains(PseudoState::EXITING));
    let opening = ui.open_request("plants", true);
    ui.acknowledge(opening, true, 3);
    assert_eq!(ui.tree.layer_surface(plants), Some(root));
    assert_eq!(ui.tree.state_attr(plants, "data-instant"), Some("group"));

    assert!(ui.key(right, Modifiers::default()));
    let closing = ui.open_request("plants", false);
    ui.acknowledge(closing, false, 4);
    ui.open_request("tools", true);
}

#[test]
fn nested_drag_number_opens_its_context_menu_only_when_idle() {
    let source = SOURCE.replace(
        "box &worktop @part(trigger) { key: \"worktop\";",
        r#"box &worktop @part(trigger) { key: "worktop";
                drag_number &quantity { key: "quantity";
                    default-value: 4
                    flex-direction: "row"
                    box &scrub @part(handle) { key: "scrub"; width: 56px; height: 26px }
                    text_input &number @part(input) { key: "number"; width: 70px; height: 26px }
                }"#,
    );
    let mut ui = Harness::from_source(&source);
    let root = ui.mount.root();
    let content = ui.node("context_items");
    let scrub = ui.node("scrub");
    let bounds = ui.tree.visual_bounds(scrub).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let id = PointerId::Mouse;
    let secondary = PointerButton::Secondary;
    assert!(
        ui.tree
            .set_active_stack_scope(scrub, Some(InputRoutePolicy::EngineOnly))
            .is_some()
    );
    for event in [
        InputEvent::PointerDown {
            id,
            point,
            button: secondary,
        },
        InputEvent::PointerUp {
            id,
            point,
            button: secondary,
        },
    ] {
        let response = ui.dispatch(event);
        assert_eq!(response.verdict, InputRoutingVerdict::PassToEngine);
        assert!(!response.consumed);
    }
    assert!(ui.tree.layer_surface(content).is_none());
    ui.tree.set_active_stack_scope(scrub, None);

    assert!(
        ui.dispatch(InputEvent::PointerDown {
            id,
            point,
            button: secondary
        })
        .consumed
    );
    ui.dispatch(InputEvent::PointerUp {
        id,
        point,
        button: secondary,
    });
    assert_eq!(ui.tree.layer_surface(content), Some(root));
    assert!(ui.key(KeyCode::Escape, Modifiers::default()));
    assert!(
        ui.tree.layer_surface(content).is_none(),
        "pointer-opened menu did not close"
    );
    ui.layout();

    assert!(ui.tree.set_focus_in(root, ui.node("number")));
    assert!(ui.key(
        KeyCode::Function(10),
        Modifiers {
            shift: true,
            ..Default::default()
        }
    ));
    assert_eq!(ui.tree.layer_surface(content), Some(root));
    assert!(ui.key(KeyCode::Escape, Modifiers::default()));
    assert!(
        ui.tree.layer_surface(content).is_none(),
        "keyboard-opened menu did not close"
    );
    ui.layout();

    let quantity = ui.control("quantity");
    let initial = ui.value("quantity").clone();
    for cross_slop in [false, true] {
        assert!(
            ui.dispatch(InputEvent::PointerDown {
                id,
                point,
                button: PointerButton::Primary,
            })
            .consumed
        );
        assert_eq!(ui.tree.pointer_capture(id).unwrap().target, scrub);
        assert!(ui.tree.layer_surface(content).is_none());
        assert!(ui.runtime.state(quantity).unwrap().draft_phase().is_none());
        let mut current = point;
        if cross_slop {
            let distance = ui.tree.gesture_slop(id) + 1.0;
            current[0] += distance;
            ui.dispatch(InputEvent::PointerMove {
                id,
                point: current,
                delta: [distance, 0.0],
            });
            assert!(ui.runtime.state(quantity).unwrap().draft_phase().is_some());
        }
        assert!(
            ui.dispatch(InputEvent::PointerDown {
                id,
                point: current,
                button: secondary
            })
            .consumed
        );
        assert!(ui.tree.pointer_capture(id).is_none());
        assert!(ui.runtime.state(quantity).unwrap().draft_phase().is_none());
        assert!(ui.tree.layer_surface(content).is_none());
        assert_eq!(ui.value("quantity"), &initial);
        for button in [PointerButton::Primary, secondary] {
            ui.dispatch(InputEvent::PointerUp {
                id,
                point: current,
                button,
            });
        }
    }
}

#[test]
fn tabs_keep_bindings_active_release_retained_state_and_destroy_inactive_children() {
    for lifecycle in ["keep", "release", "destroy"] {
        let source = SOURCE
            .replace(
                "keep-lifecycle: \"destroy\"",
                &format!("keep-lifecycle: \"{lifecycle}\""),
            )
            .replace(
                "text &buds { key: \"buds\";\n                        value: \"Buds\"\n                    }",
                r#"
                text &buds(caption) { key: "buds" }
                toggle &tagged { key: "tagged"; box &tag_switch @part(trigger) { key: "tag_switch"; height: 20px } }
            "#,
            );
        let mut ui = Harness::from_source(&source);
        let label = ui.node("buds");
        let toggle = ui.control("tagged");
        assert!(ui.activate("tag_switch"));
        assert_eq!(ui.value("tagged"), &UiValue::Bool(true));
        assert!(ui.activate("summer_tab"));
        ui.flush();
        let path = ui.store.path("caption");
        assert!(ui.store.set(path, UiValue::from("Seedlings")));
        ui.flush();
        ui.layout();
        match lifecycle {
            "keep" => assert!(
                matches!(ui.tree.kind(label), Some(NodeKind::Text(text)) if text == "Seedlings")
            ),
            "release" => {
                assert_eq!(ui.control("tagged"), toggle);
                assert!(
                    matches!(ui.tree.kind(label), Some(NodeKind::Text(text)) if text == "Buds")
                );
                assert!(!ui.activate("tag_switch"));
            }
            "destroy" => {
                assert!(ui.tree.kind(label).is_none());
                assert!(ui.runtime.state(toggle).is_none());
            }
            _ => unreachable!(),
        }
        assert!(ui.activate("spring_tab"));
        ui.flush();
        assert!(
            matches!(ui.tree.kind(ui.node("buds")), Some(NodeKind::Text(text)) if text == "Seedlings")
        );
        if lifecycle == "destroy" {
            assert_ne!(ui.control("tagged"), toggle);
            assert_eq!(ui.value("tagged"), &UiValue::Bool(false));
        } else {
            assert_eq!(ui.node("buds"), label);
            assert_eq!(ui.control("tagged"), toggle);
            assert_eq!(ui.value("tagged"), &UiValue::Bool(true));
        }
    }
}

#[test]
fn collapse_restores_focus_before_reveal_ends_and_accordion_links_parts() {
    let mut ui = Harness::new();
    let root = ui.mount.root();
    let action = ui.node("ledger_action");
    let trigger = ui.node("ledger_handle");
    let content = ui.node("ledger_content");
    assert!(ui.tree.set_focus_in(root, action));
    assert!(ui.activate("ledger_handle"));
    let ledger = ui.runtime.control(ui.node("ledger")).unwrap();
    assert_eq!(
        ui.runtime.state(ledger).unwrap().reason(),
        fret_core::ChangeReason::TriggerToggle
    );
    assert_eq!(ui.tree.focused(), Some(trigger));
    let semantics = ui.tree.semantic_node(trigger).unwrap();
    assert!(semantics.flags.contains(SemanticsFlags::COLLAPSED));
    assert_eq!(semantics.controls, [content]);
    assert!(!ui.tree.set_focus_in(root, action));
    ui.advance(1, 50);
    ui.layout();
    let revealed = ui.tree.bounds(content).unwrap().height;
    assert!(revealed > 0.0 && revealed < 36.0, "{revealed}");
    ui.advance(2, 50);
    ui.layout();
    assert!(
        ui.tree
            .semantic_node(content)
            .unwrap()
            .flags
            .contains(SemanticsFlags::HIDDEN)
    );

    assert!(ui.activate("seed_button"));
    assert!(ui.activate("soil_button"));
    for (button, panel) in [
        ("seed_button", "seed_details"),
        ("soil_button", "soil_details"),
    ] {
        let node = ui.tree.semantic_node(ui.node(button)).unwrap();
        assert_eq!(node.controls, [ui.node(panel)]);
        assert!(node.flags.contains(SemanticsFlags::EXPANDED));
        let panel = ui.tree.semantic_node(ui.node(panel)).unwrap();
        assert_eq!(panel.labelled_by, Some(ui.node(button)));
    }
}

#[test]
fn tabs_remount_inactive_children_fall_back_by_recency_and_reverse_the_indicator() {
    let mut ui = Harness::new();
    let old_buds = ui.node("buds");
    let marker = ui.node("marker");
    let offset = |ui: &Harness| ui.tree.paint_bounds(marker).unwrap().x;
    let at_spring = offset(&ui);
    assert!(ui.find("fruit").is_none());
    assert!(ui.activate("summer_tab"));
    ui.flush();
    ui.layout();
    assert!(ui.find("buds").is_none());
    assert!(ui.find("fruit").is_some());
    ui.advance(1, 50);
    let between = offset(&ui);
    assert_ne!(between, at_spring);
    assert!(ui.activate("spring_tab"));
    ui.flush();
    ui.layout();
    assert!((offset(&ui) - between).abs() < 0.0001);
    ui.advance(2, 100);
    assert_eq!(offset(&ui), at_spring);
    assert_ne!(ui.node("buds"), old_buds);

    assert!(ui.activate("autumn_tab"));
    assert!(ui.activate("summer_tab"));
    let path = ui.store.path("hide_summer");
    assert!(ui.store.set(path, UiValue::Bool(true)));
    ui.flush();
    assert_eq!(ui.value("seasons").as_str(), Some("autumn"));
    assert!(ui.find("leaves").is_some());
}

#[test]
fn menus_discover_disabled_entries_switch_and_share_context_targets() {
    let mut ui = Harness::new();
    let root = ui.mount.root();
    assert!(ui.activate("tools_tab"));
    ui.layout();
    assert_eq!(ui.tree.layer_surface(ui.node("tools_items")), Some(root));
    let disabled = ui.node("restricted");
    assert!(ui.tree.set_focus_in(root, disabled));
    let node = ui.tree.semantic_node(disabled).unwrap();
    assert_eq!(node.role, SemanticsRole::MenuItem);
    assert!(
        node.flags
            .contains(SemanticsFlags::DISABLED | SemanticsFlags::FOCUSABLE)
    );
    assert!(!node.actions.contains(SemanticsActions::ACTIVATE));
    assert!(!ui.activate("restricted"));
    assert!(ui.key(KeyCode::Arrow(NavDirection::Down), Modifiers::default()));
    assert_eq!(ui.tree.focused(), Some(ui.node("wash")));
    assert!(ui.activate("wash"));
    assert_eq!(ui.value("wash"), &UiValue::Bool(true));
    assert!(ui.key(KeyCode::Arrow(NavDirection::Right), Modifiers::default()));
    assert!(ui.tree.layer_surface(ui.node("tools_items")).is_none());
    assert_eq!(ui.tree.layer_surface(ui.node("plants_items")), Some(root));
    ui.layout();
    assert!(ui.activate("fern_choice"));
    assert_eq!(ui.value("fern_choice"), &UiValue::Bool(true));
    assert_eq!(ui.value("tree_choice"), &UiValue::Bool(false));
    assert!(ui.key(KeyCode::Escape, Modifiers::default()));

    let target = ui.node("worktop");
    let layer = ui.node("context_items");
    assert!(ui.tree.set_focus_in(root, target));
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert!(ui.key(KeyCode::Function(10), shift));
    let keyboard_context = ui
        .tree
        .layer_command_context(layer, SeatId::PRIMARY)
        .unwrap()
        .clone();
    assert!(ui.key(KeyCode::Escape, Modifiers::default()));
    ui.layout();
    let bounds = ui.tree.visual_bounds(target).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    assert!(
        ui.dispatch(InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Secondary,
            point
        })
        .consumed
    );
    let pointer_context = ui
        .tree
        .layer_command_context(layer, SeatId::PRIMARY)
        .unwrap();
    assert_eq!(keyboard_context.target(), target);
    assert_eq!(pointer_context.target(), keyboard_context.target());
}

#[test]
fn radial_menu_respects_deadzone_and_commits_the_released_sector() {
    let mut ui = Harness::new();
    let target = ui.node("dial");
    let bounds = ui.tree.visual_bounds(target).unwrap();
    let center = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let west = [center[0] - 55.0, center[1]];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    assert!(
        ui.dispatch(InputEvent::PointerDown {
            id,
            button,
            point: center
        })
        .consumed
    );
    assert!(
        ui.dispatch(InputEvent::PointerUp {
            id,
            button,
            point: center
        })
        .consumed
    );
    assert_eq!(ui.value("dial"), &UiValue::Null);
    assert!(
        ui.dispatch(InputEvent::PointerDown {
            id,
            button,
            point: center
        })
        .consumed
    );
    assert!(
        ui.dispatch(InputEvent::PointerMove {
            id,
            point: west,
            delta: [-55.0, 0.0]
        })
        .consumed
    );
    assert!(
        ui.tree
            .pseudo_state(ui.node("west"))
            .contains(PseudoState::SELECTED)
    );
    assert!(
        ui.dispatch(InputEvent::PointerUp {
            id,
            button,
            point: west
        })
        .consumed
    );
    assert_eq!(ui.value("dial").as_str(), Some("west"));
}

#[test]
fn radial_capture_cannot_outlive_a_reloaded_control() {
    let mut ui = Harness::new();
    let bounds = ui.tree.visual_bounds(ui.node("dial")).unwrap();
    let center = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let east = [center[0] + 55.0, center[1]];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    for next in [
        InputEvent::PointerMove {
            id,
            point: east,
            delta: [55.0, 0.0],
        },
        InputEvent::PointerUp {
            id,
            button,
            point: east,
        },
        InputEvent::PointerLeave { id },
        InputEvent::PointerCancel { id },
    ] {
        ui.dispatch(InputEvent::PointerDown {
            id,
            button,
            point: center,
        });
        assert_eq!(ui.tree.pointer_capture(id).unwrap().target, ui.node("dial"));
        let removed = SOURCE.replace("radial_menu &dial", "box &dial");
        for source in [&removed, SOURCE] {
            ui.runtime
                .reload(
                    &mut ui.tree,
                    &mut ui.store,
                    &mut ui.mount,
                    parse_blueprint(source).unwrap(),
                )
                .unwrap();
            ui.flush();
            ui.layout();
            assert!(ui.tree.pointer_capture(id).is_none());
            ui.dispatch(next.clone());
        }
        assert_eq!(ui.value("dial"), &UiValue::Null);
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn invalid_disclosure_skin_keeps_existing_parts_without_fallback() {
    let mut ui = Harness::new();
    let root = ui.mount.root();
    let content = ui.node("ledger_content");
    let count = ui.tree.len();
    for (candidate, expected) in [
        (
            SOURCE.replace("&ledger_content @part(content)", "&ledger_content"),
            ControlAttachErrorKind::Missing {
                minimum: 1,
                actual: 0,
            },
        ),
        (
            SOURCE.replace(
                "box &ledger_content",
                "box @part(content)\n            box &ledger_content",
            ),
            ControlAttachErrorKind::Duplicate {
                maximum: 1,
                actual: 2,
            },
        ),
    ] {
        let error = ui
            .runtime
            .reload(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.mount,
                parse_blueprint(&candidate).unwrap(),
            )
            .unwrap_err();
        let details = error.control_attachment().unwrap();
        assert_eq!(details.part, "content");
        assert_eq!(details.kind, expected);
        assert_eq!(ui.mount.root(), root);
        assert_eq!(ui.node("ledger_content"), content);
        assert_eq!(ui.tree.len(), count);
    }
}

#[test]
fn dock_tabs_request_close_from_middle_click_and_close_button() {
    let source = SOURCE
        .replace(r#"action file_sample() = "file_sample""#, r#"action file_sample() = "file_sample"; action close_page(RowKey) = "close_page""#)
        .replace("tabs &seasons { key: \"seasons\";", "tabs &seasons { key: \"seasons\";\n            on close(request) => emit close_page(request.key)")
        .replace(
            "text &spring_tab @part(tab) { key: \"spring_tab\";\n                    value: \"Spring\"",
            r#"box &spring_tab @part(tab) { key: "spring_tab";
                    closable: true
                    text("Spring") { width: 44px; pointer-filter: "ignore-tree" }
                    button &close_spring @part(close) { key: "close_spring"; width: 24px; height: 24px }"#,
        )
        .replace("text &autumn_tab @part(tab) { key: \"autumn_tab\";", "text &autumn_tab @part(tab) { key: \"autumn_tab\"; closable: false;");
    let mut ui = Harness::from_source(&source);
    let mouse = PointerId::Mouse;
    for (node, button) in [
        ("spring_tab", PointerButton::Middle),
        ("close_spring", PointerButton::Primary),
        ("autumn_tab", PointerButton::Middle),
    ] {
        let rect = ui.tree.bounds(ui.node(node)).unwrap();
        let point = [rect.x + rect.width * 0.25, rect.y + rect.height * 0.5];
        ui.dispatch(InputEvent::PointerDown {
            id: mouse,
            button,
            point,
        });
        ui.dispatch(InputEvent::PointerUp {
            id: mouse,
            button,
            point,
        });
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        if node == "autumn_tab" {
            assert!(actions.is_empty());
        } else {
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(value), .. }]
                if ui.store.action_interner().resolve(*action) == Some("close_page") && value.as_str() == Some("spring")),
                "{node}: {actions:?}"
            );
        }
    }
    assert_eq!(ui.value("seasons").as_str(), Some("spring"));
}

#[test]
fn middle_button_closes_only_the_tab_where_that_pointer_pressed() {
    let source = SOURCE
        .replace(
            r#"action file_sample() = "file_sample""#,
            r#"action file_sample() = "file_sample"; action close_page(RowKey) = "close_page""#,
        )
        .replace(
            "tabs &seasons { key: \"seasons\";",
            "tabs &seasons { key: \"seasons\";\n            on close(request) => emit close_page(request.key)",
        )
        .replace("@part(tab) {", "@part(tab) { closable: true;");
    let mut ui = Harness::from_source(&source);
    let point = |key| {
        let rect = ui.tree.bounds(ui.node(key)).unwrap();
        [rect.x + 5.0, rect.y + rect.height / 2.0]
    };
    let spring = point("spring_tab");
    let summer = point("summer_tab");
    let outside = point("ledger_handle");
    let id = PointerId::Mouse;
    let button = PointerButton::Middle;
    for (start, end) in [(outside, summer), (spring, summer)] {
        ui.dispatch(InputEvent::PointerDown {
            id,
            button,
            point: start,
        });
        ui.dispatch(InputEvent::PointerMove {
            id,
            point: end,
            delta: [end[0] - start[0], end[1] - start[1]],
        });
        ui.dispatch(InputEvent::PointerUp {
            id,
            button,
            point: end,
        });
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
    ui.dispatch(InputEvent::PointerDown {
        id,
        button,
        point: summer,
    });
    ui.dispatch(InputEvent::PointerCancel { id });
    ui.dispatch(InputEvent::PointerUp {
        id,
        button,
        point: summer,
    });
    assert!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

    ui.dispatch(InputEvent::PointerDown {
        id,
        button,
        point: summer,
    });
    ui.dispatch(InputEvent::PointerUp {
        id,
        button,
        point: summer,
    });
    assert!(
        matches!(ui.store.publish_frame(&mut ui.tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { action, payload: Some(value), .. }]
        if ui.store.action_interner().resolve(*action) == Some("close_page") && value.as_str() == Some("summer"))
    );
}

#[test]
fn sibling_menu_groups_switch_through_the_popup_shield() {
    let source = SOURCE
        .replace("menu_bar &bench", "box &bench")
        .replace(
            "menu &tools @part(entry) { key: \"tools\";",
            "menu &tools { key: \"tools\";\n                menu-group: \"workbench\"",
        )
        .replace(
            "menu &plants @part(entry) { key: \"plants\";",
            "menu &plants { key: \"plants\";\n                menu-group: \"workbench\"",
        );
    let mut ui = Harness::from_source(&source);
    assert!(ui.activate("tools_tab"));
    ui.layout();
    let rect = ui.tree.bounds(ui.node("plants_tab")).unwrap();
    ui.dispatch(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: [rect.x + 1.0, rect.y + rect.height / 2.0],
        delta: [100.0, 0.0],
    });
    assert_eq!(ui.value("tools"), &UiValue::Bool(false));
    assert_eq!(ui.value("plants"), &UiValue::Bool(true));
}

#[test]
fn menu_hover_switch_ignores_touch_slides_and_keyboard_jitter() {
    let mut ui = Harness::new();
    assert!(ui.activate("tools_tab"));
    ui.layout();
    let bounds = ui.tree.bounds(ui.node("plants_tab")).unwrap();
    let point = [bounds.x + 10.0, bounds.y + bounds.height / 2.0];

    ui.dispatch(InputEvent::PointerMove {
        id: PointerId::Touch(1),
        point,
        delta: [80.0, 0.0],
    });
    assert_eq!(ui.value("tools"), &UiValue::Bool(true));
    assert_eq!(ui.value("plants"), &UiValue::Bool(false));

    ui.key(KeyCode::Arrow(NavDirection::Down), Modifiers::default());
    assert_eq!(ui.tree.active_input_device(), ActiveInputDevice::Keyboard);
    ui.dispatch(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point,
        delta: [1.0, 0.0],
    });
    assert_eq!(ui.value("tools"), &UiValue::Bool(true));
    assert_eq!(ui.value("plants"), &UiValue::Bool(false));

    ui.dispatch(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: [point[0] + 20.0, point[1]],
        delta: [20.0, 0.0],
    });
    assert_eq!(ui.value("tools"), &UiValue::Bool(false));
    assert_eq!(ui.value("plants"), &UiValue::Bool(true));
}

#[test]
fn controlled_menu_group_uses_the_latest_hover_at_the_close_receipt() {
    let source = SOURCE
        .replace(r#"action file_sample() = "file_sample""#, r#"action file_sample() = "file_sample"; action menu_open(Bool) = "menu_open""#)
        .replace("menu_bar &bench", "box &bench")
        .replace("menu &tools @part(entry) { key: \"tools\";", "menu &tools { key: \"tools\";\n                menu-group: \"workbench\"\n                open: tools_open\n                on open_change(open) => emit menu_open(open)")
        .replace("menu &plants @part(entry) { key: \"plants\";", "menu &plants { key: \"plants\";\n                menu-group: \"workbench\"")
        .replace("        }\n        context_menu &context", r#"
            menu &seeds { key: "seeds";
                menu-group: "workbench"
                width: 90px
                text &seeds_tab("Seeds") @part(trigger) { key: "seeds_tab"; width: 90px; height: 26px }
                box &seeds_items @part(content) { key: "seeds_items";
                    width: 90px
                    height: 26px
                    text("Sow") @part(item) { height: 26px }
                }
            }
        }
        context_menu &context"#);
    for next in [Some("seeds_tab"), Some("ledger_handle"), None] {
        let mut ui = Harness::from_source(&source);
        assert!(ui.activate("tools_tab"));
        let opening = ui.open_request("tools", true);
        ui.acknowledge(opening, true, 1);
        let hover = |ui: &mut Harness, key| {
            let rect = ui.tree.bounds(ui.node(key)).unwrap();
            ui.dispatch(InputEvent::PointerMove {
                id: PointerId::Mouse,
                point: [rect.x + 5.0, rect.y + rect.height / 2.0],
                delta: [10.0, 0.0],
            });
        };
        hover(&mut ui, "plants_tab");
        let closing = ui.open_request("tools", false);
        if let Some(key) = next {
            hover(&mut ui, key);
        } else {
            ui.dispatch(InputEvent::PointerLeave {
                id: PointerId::Mouse,
            });
        }
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        ui.acknowledge(closing, false, 2);
        assert_eq!(ui.value("tools"), &UiValue::Bool(false));
        assert_eq!(ui.value("plants"), &UiValue::Bool(false));
        assert_ne!(ui.tree.focused(), Some(ui.node("plants_tab")));
        assert_eq!(ui.value("seeds"), &UiValue::Bool(next == Some("seeds_tab")));
    }
}
