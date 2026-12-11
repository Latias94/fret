use crate::fixture::find_by_key;

use fret_base::{
    AnchorSource, BaseRuntime, Collection, CollectionItem, ControlId, RowKey, WriteOutcome,
    WriteRejection, fuzzy_match,
};
use fret_core::{
    ActionId, ChangeSource, CommandAvailability, CommandDescriptor, InputEvent, KeyCode, KeyStroke,
    Modifiers, NavDirection, NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction,
    UiTree,
    behaviors::{DismissReason, Interaction, PlacementTarget},
    input::ActiveInputDevice,
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue, VirtualRowPool, frame::SettlementOutcome, parse_blueprint,
    patch::MountedBlueprint,
};
use fret_render::Rect;

struct Fixture {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
}

impl Fixture {
    fn new(body: &str) -> Self {
        let source = format!(
            "@fret(1)\naction select(String) = \"select\"\nstruct OptionRow {{ label: String }}\nextern items: List<OptionRow>\nextern selection: List<String>\nextern shown: Bool\nextern query: String\nexport component Main() {{\n    col {{ {body} }}\n}}"
        );
        Self::from_source(&source)
    }

    fn from_source(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for name in ["shown", "query", "items", "selection"] {
            store.path(name);
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut fixture = Self {
            tree,
            store,
            runtime,
            mount,
        };
        fixture.layout();
        fixture
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([400.0, 300.0]))
                .with_text(&mut TextLayoutCache::new(), 1.0),
        );
    }

    fn flush(&mut self) {
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn node(&self, name: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                crate::fixture::matches_key(&self.tree, &self.store, &self.mount, node, name)
                    || self
                        .tree
                        .semantic_node(node)
                        .is_some_and(|semantics| semantics.test_id.as_deref() == Some(name))
            })
            .unwrap()
    }

    fn id(&self) -> ControlId {
        self.runtime.control(self.node("collection")).unwrap()
    }

    fn collection(&self) -> &Collection {
        self.runtime.collection(self.id()).unwrap()
    }

    fn event(&mut self, event: InputEvent) {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn key(&mut self, key: KeyCode) {
        self.event(crate::common::key_down(key));
    }

    fn focus(&mut self, name: &str) {
        let node = self.node(name);
        assert!(self.tree.set_focus_in(self.mount.root(), node));
    }

    fn bind(&mut self, pool: &mut VirtualRowPool<smol_str::SmolStr>, index: usize) {
        let id = self.id();
        assert!(
            self.runtime
                .reconcile_collection_window(
                    &mut self.tree,
                    &mut self.store,
                    id,
                    pool,
                    [(index, &[][..])],
                )
                .unwrap()
        );
    }
}

const CONTROLLED_SELECT: &str = r#"
select(key: "collection", open <=> shown) {
    row(key: "trigger", w: 100px, h: 24px) as export part trigger
    row as export part content {
        text("Aster", item_key: "a") as export part option
        text("Birch", item_key: "b") as export part option
        text("Cedar", item_key: "c") as export part option
    }
}
"#;

#[test]
fn locally_bound_select_applies_first_key_during_publication() {
    for (stroke, cycle_focus, expected) in [
        (KeyCode::Arrow(NavDirection::Up), false, "c"),
        (KeyCode::Character("b".into()), false, "b"),
        (KeyCode::Arrow(NavDirection::Up), true, "a"),
    ] {
        let mut fixture = Fixture::from_source(&format!(
            "@fret(1)\nexport component Main() {{\n    state shown: Bool = false\n    row {{ {CONTROLLED_SELECT} button(key: \"other\") }}\n}}"
        ));
        fixture.focus("trigger");
        fixture.key(stroke);
        fixture.key(KeyCode::Character("a".into()));
        if cycle_focus {
            fixture.focus("other");
            fixture.focus("trigger");
        }
        assert!(!fixture.collection().open_state(&fixture.tree).presented);
        fixture.flush();
        assert!(fixture.collection().open_state(&fixture.tree).presented);
        assert_eq!(fixture.collection().highlighted_key(), Some(expected));
        fixture.flush();
        assert_eq!(fixture.collection().highlighted_key(), Some(expected));
    }
}

#[test]
fn controlled_select_applies_only_the_open_requests_first_key() {
    let applied = SettlementOutcome::Applied { revision: 1 };
    for (key, seat, outcome, retire, expected) in [
        (
            KeyCode::Arrow(NavDirection::Up),
            SeatId(7),
            applied,
            false,
            "c",
        ),
        (
            KeyCode::Character("b".into()),
            SeatId::PRIMARY,
            applied,
            false,
            "b",
        ),
        (
            KeyCode::Arrow(NavDirection::Up),
            SeatId::PRIMARY,
            SettlementOutcome::Rejected,
            false,
            "a",
        ),
        (
            KeyCode::Arrow(NavDirection::Up),
            SeatId::PRIMARY,
            SettlementOutcome::Superseded,
            false,
            "a",
        ),
        (
            KeyCode::Arrow(NavDirection::Up),
            SeatId::PRIMARY,
            applied,
            true,
            "a",
        ),
    ] {
        let mut fixture = Fixture::new(CONTROLLED_SELECT);
        let shown = fixture.store.path("shown");
        assert!(fixture.store.set(shown, false.into()));
        fixture.flush();
        let surface = fixture.mount.root();
        let trigger = fixture.node("trigger");
        fixture.layout();
        assert!(fixture.tree.set_focus_for_seat(surface, seat, trigger));
        if seat == SeatId::PRIMARY {
            fixture.key(key);
        } else {
            fixture.event(InputEvent::Navigate {
                direction: NavDirection::Up,
                device: ActiveInputDevice::Gamepad,
                seat,
            });
        }
        assert!(!fixture.collection().open_state(&fixture.tree).presented);
        let actions = fixture
            .store
            .publish_frame(&mut fixture.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::SetPath {
                source,
                tx,
                seat: writer_seat,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one open proposal, got {actions:?}");
        };
        assert_eq!(*writer_seat, seat);
        let writer = fixture.tree.occupant_id(*source).unwrap();
        if retire {
            assert!(fixture.tree.retire_occupant(trigger).is_some());
        }
        assert!(fixture.runtime.settle_collection_open_request(
            &fixture.tree,
            writer,
            *tx,
            outcome
        ));
        assert!(fixture.store.set(shown, true.into()));
        fixture.flush();
        assert!(fixture.collection().open_state(&fixture.tree).presented);
        assert_eq!(fixture.collection().highlighted_key(), Some(expected));
        fixture.flush();
        assert_eq!(fixture.collection().highlighted_key(), Some(expected));
    }
}

#[test]
fn replacing_a_select_open_request_discards_its_first_key() {
    let mut fixture = Fixture::new(CONTROLLED_SELECT);
    let shown = fixture.store.path("shown");
    assert!(fixture.store.set(shown, false.into()));
    fixture.flush();
    fixture.focus("trigger");

    let request = |fixture: &mut Fixture, key| {
        fixture.key(key);
        let actions = fixture
            .store
            .publish_frame(&mut fixture.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [UiAction::SetPath { source, tx, .. }] = actions.as_slice() else {
            panic!("expected one open proposal, got {actions:?}");
        };
        (fixture.tree.occupant_id(*source).unwrap(), *tx)
    };
    let (occupant, first) = request(&mut fixture, KeyCode::Arrow(NavDirection::Up));
    fixture.runtime.advance(
        &mut fixture.tree,
        &mut fixture.store,
        1,
        std::time::Duration::ZERO,
    );
    let (_, second) = request(&mut fixture, KeyCode::Character("b".into()));
    assert_ne!(first, second);

    let applied = SettlementOutcome::Applied { revision: 1 };
    assert!(!fixture.runtime.settle_collection_open_request(
        &fixture.tree,
        occupant,
        first,
        applied,
    ));
    assert!(fixture.runtime.settle_collection_open_request(
        &fixture.tree,
        occupant,
        second,
        applied,
    ));
    assert!(fixture.store.set(shown, true.into()));
    fixture.flush();
    assert!(fixture.collection().open_state(&fixture.tree).presented);
    assert_eq!(fixture.collection().highlighted_key(), Some("b"));
}

#[test]
fn replacing_an_authored_option_key_retires_its_occupant() {
    let source = r#"@fret(1)
export component Main() {
    listbox(key: "collection") {
        text &option("Row", key: "option", item_key: 7) as export part option
    }
}
"#;
    let mut fixture = Fixture::from_source(source);
    let option = fixture.node("option");
    let before = fixture.tree.occupant_id(option).unwrap();
    let semantic = fixture.tree.semantics_id(option);
    fixture
        .runtime
        .reload(
            &mut fixture.tree,
            &mut fixture.store,
            &mut fixture.mount,
            parse_blueprint(&source.replace("item_key: 7", r#"item_key: "7""#)).unwrap(),
        )
        .unwrap();
    assert_eq!(fixture.node("option"), option);
    assert!(!before.is_live_in(&fixture.tree));
    assert_ne!(fixture.tree.semantics_id(option), semantic);
    fixture.focus("collection");
    fixture.key(KeyCode::Home);
    assert_eq!(
        fixture.collection().highlighted_row_key(),
        Some(&RowKey::from("7"))
    );
}

#[test]
fn typed_virtual_listbox_keeps_independent_single_selection_cursors_and_refreshes_fields() {
    let mut fixture = Fixture::new("listbox(key: \"collection\") { col as export part content }");
    let id = fixture.id();
    let surface = fixture.mount.root();
    let string = RowKey::from("7");
    let number = RowKey::Int(7);
    assert!(fixture.runtime.set_collection_items_by_key(
        &mut fixture.tree,
        id,
        vec![
            CollectionItem::new_typed(string.clone(), "Text"),
            CollectionItem::new_typed(number.clone(), "Number"),
        ]
    ));
    let module = parse_blueprint(
        r#"@fret(1)
export component Row() {
    state label: String = ""
    state note: String = ""
    text &title(label, key: "title")
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(module, "Row", 2, ["label"]);
    let realize = |fixture: &mut Fixture, pool: &mut VirtualRowPool<RowKey>, label: &str| {
        assert!(
            fixture
                .runtime
                .reconcile_collection_window_by_key(
                    &mut fixture.tree,
                    &mut fixture.store,
                    id,
                    pool,
                    [
                        (0, &[UiValue::from("Text")][..]),
                        (1, &[UiValue::from(label)][..])
                    ],
                )
                .unwrap()
        );
    };
    realize(&mut fixture, &mut pool, "Number");
    let token = pool.slot_token(&number).unwrap();
    let mount = pool.row_mount(&number).unwrap();
    let instance = mount.root_instance();
    assert!(mount.set_local(&mut fixture.store, instance, "note", UiValue::from("Draft")));
    realize(&mut fixture, &mut pool, "Updated number");
    let mount = pool.row_mount(&number).unwrap();
    let title = find_by_key(&fixture.tree, &fixture.store, mount, mount.root(), "title").unwrap();
    assert!(
        matches!(fixture.tree.text_content(title), Some(fret_core::text::TextContent::Plain(value)) if value == "Updated number")
    );
    assert_eq!(
        mount
            .get_local(&fixture.store, instance, "note")
            .and_then(UiValue::as_str),
        Some("Draft")
    );
    assert_eq!(pool.slot_token(&number), Some(token));

    let other = SeatId(7);
    for (seat, key) in [(SeatId::PRIMARY, &number), (other, &string)] {
        assert!(fixture.runtime.focus_collection_item_by_key(
            &mut fixture.tree,
            surface,
            id,
            key,
            seat
        ));
    }
    for (seat, expected) in [
        (other, &string),
        (SeatId::PRIMARY, &number),
        (other, &string),
    ] {
        fixture.event(InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat,
        });
        assert_eq!(
            fixture.runtime.state(id).unwrap().accepted_value(),
            &expected.to_value()
        );
    }
}

#[test]
fn successive_shift_reveals_keep_the_original_unselected_range_anchor() {
    let mut fixture =
        Fixture::new("listbox(key: \"collection\", multiple: true) { col as export part content }");
    let id = fixture.id();
    let module = parse_blueprint("@fret(1)\nexport component Row() {\n    text(\"Row\")\n}")
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut pool = VirtualRowPool::new(module, "Row", 1, std::iter::empty::<&str>());
    assert!(
        fixture.runtime.set_collection_items(
            &mut fixture.tree,
            id,
            ["a", "b", "c"]
                .map(|key| CollectionItem::new(key, key))
                .into(),
        )
    );
    fixture.bind(&mut pool, 0);
    fixture.focus("collection");
    fixture.key(KeyCode::Home);
    for key in ["b", "c"] {
        fixture.event(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Arrow(NavDirection::Down),
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
            ),
            repeat: false,
        });
        assert_eq!(
            fixture.collection().pending_reveal_key(&fixture.tree),
            Some(key)
        );
    }
    fixture.bind(&mut pool, 2);
    let accepted = fixture.runtime.state(id).unwrap().accepted_value();
    assert_eq!(
        accepted.as_list(),
        Some(["a".into(), "b".into(), "c".into()].as_slice())
    );
}

#[test]
fn authored_palette_keeps_its_opening_context_live_for_the_host_callback() {
    let mut fixture = Fixture::new(
        r#"
button &editor(key: "editor", value: "Editor", h: 24px)
command_palette &collection(key: "collection", authored_results: true) {
    row &popup(key: "popup") as export part content {
        text_input &search(h: 24px, w: 160px) as export part input
        row as export part results {
            button(value: "Run", item_key: "run", h: 24px) as export part option {
                on click => emit select("run")
            }
        }
    }
}
"#,
    );
    let content = fixture.node("popup");
    let editor = fixture.node("editor");
    let id = fixture.id();
    let run = ActionId(73);
    fixture.tree.commands_mut().register(
        CommandDescriptor::new(run, "Run")
            .with_enablement(|_, context, _| context.entity() == Some(&UiValue::I64(73))),
    );
    fixture.focus("editor");
    fixture
        .tree
        .set_command_entity(editor, Some(UiValue::I64(73)));
    fixture.tree.set_exit_transition(content, true);
    assert!(fixture.runtime.open_collection(
        &mut fixture.tree,
        fixture.mount.root(),
        id,
        SeatId::PRIMARY
    ));
    fixture.layout();
    fixture.key(KeyCode::Enter);
    let actions = fixture
        .store
        .publish_frame(&mut fixture.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [UiAction::Trigger { payload, .. }] = actions.as_slice() else {
        panic!("expected one selection callback");
    };
    assert_eq!(payload.as_ref().and_then(UiValue::as_str), Some("run"));
    assert!(fixture.collection().open_state(&fixture.tree).presented);
    assert!(
        !fixture
            .tree
            .pseudo_state(content)
            .contains(PseudoState::EXITING)
    );
    let context = fixture
        .tree
        .layer_command_context(content, SeatId::PRIMARY)
        .unwrap()
        .clone();
    assert!(fixture.tree.execute_overlay_command(
        content,
        run,
        &context,
        None,
        ChangeSource::Keyboard
    ));
    assert!(
        matches!(fixture.tree.drain_actions().next(), Some(UiAction::Trigger { action, source, .. }) if action == run && source == editor)
    );
}

#[test]
fn modal_palette_requires_a_deliverable_exit_after_template_forwarding() {
    for (handler, presented) in [("", false), ("on close => emit dismissed()", true)] {
        let source = format!(
            r#"@fret(1)
action dismissed()
export component Palette() {{
    event close()
    command_palette(key: "collection", open: true) {{
        row(key: "popup") as export part content {{
            on dismiss => emit self::close()
            text_input(h: 24px, w: 160px) as export part input
        }}
    }}
}}
export component Main() {{
    row {{ Palette {{ {handler} }} }}
}}
"#
        );
        let mut fixture = Fixture::from_source(&source);
        let popup = fixture.node("popup");
        assert_eq!(
            fixture.collection().open_state(&fixture.tree).presented,
            presented
        );
        assert_eq!(
            fixture.store.has_deliverable_event(
                &fixture.tree,
                popup,
                &fret_core::EventKind::Dismiss
            ),
            presented
        );
        if presented {
            fixture.key(KeyCode::Escape);
            let actions = fixture
                .store
                .publish_frame(&mut fixture.tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>();
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { action, .. }]
                if fixture.store.action_interner().resolve(*action) == Some("dismissed"))
            );
        }
    }
}

#[test]
fn palette_clamps_its_slots_when_only_a_disabled_result_remains() {
    let mut fixture = Fixture::new(
        r#"
command_palette(key: "collection") {
    row as export part content {
        text_input(h: 24px, w: 160px) as export part input
        row(w: 160px) as export part results {
            text(key: "first", h: 24px) as export part option
            text(key: "second", h: 24px) as export part option
        }
    }
}
"#,
    );
    let locked = ActionId(10);
    fixture.tree.commands_mut().register(
        CommandDescriptor::new(locked, "Locked")
            .with_availability(|_, _, _| CommandAvailability::Disabled { reason: None }),
    );
    for id in 11..17 {
        fixture.tree.commands_mut().register(CommandDescriptor::new(
            ActionId(id),
            format!("Command {id}"),
        ));
    }
    let id = fixture.id();
    assert!(fixture.runtime.open_collection(
        &mut fixture.tree,
        fixture.mount.root(),
        id,
        SeatId::PRIMARY
    ));
    fixture.layout();
    let first = fixture.node("first");
    let second = fixture.node("second");
    assert_eq!(fixture.tree.state_attr(first, "data-label"), Some("Locked"));
    for _ in 0..5 {
        fixture.key(KeyCode::Arrow(NavDirection::Down));
    }
    assert_ne!(fixture.tree.state_attr(first, "data-label"), Some("Locked"));
    for id in 11..17 {
        fixture.tree.commands_mut().remove(ActionId(id));
    }
    assert!(
        fixture
            .runtime
            .refresh_command_palette(&mut fixture.tree, id)
    );
    assert_eq!(fixture.collection().command_results()[0].action, locked);
    assert_eq!(fixture.collection().active_index(), None);
    assert_eq!(fixture.tree.state_attr(first, "data-label"), Some("Locked"));
    assert!(!fixture.tree.eligibility(second).is_painted());
}

#[test]
fn select_handles_press_drag_and_guards_against_an_early_placement_flip() {
    const SELECT: &str = r#"
select(key: "collection") {
    row(key: "trigger", w: 100px, h: 30px) as export part trigger
    row(key: "popup") as export part content {
        row(key: "option", item_key: "first", w: 100px, h: 30px, a11y_label: "First") as export part option {
            on click => emit select("first")
        }
    }
}
"#;
    for (offset, elapsed_ms, flip, selected) in [
        (4.0, 179, true, false),
        (4.0, 180, true, false),
        (4.0, 500, true, false),
        (5.0, 179, true, true),
        (0.0, 20, false, true),
    ] {
        let mut fixture = Fixture::new(SELECT);
        let surface = fixture.mount.root();
        let trigger = fixture.tree.visual_bounds(fixture.node("trigger")).unwrap();
        let origin = [
            trigger.x + trigger.width / 2.0,
            trigger.y + trigger.height / 2.0,
        ];
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        fixture.event(InputEvent::PointerDown {
            id,
            button,
            point: origin,
        });
        assert!(fixture.collection().open_state(&fixture.tree).presented);
        let popup = fixture.node("popup");
        assert_eq!(fixture.tree.pointer_capture(id).unwrap().target, popup);
        if flip {
            let mut layer = fixture
                .tree
                .surface_layers(surface)
                .find(|layer| layer.root == popup)
                .unwrap();
            layer.placement_target =
                Some(PlacementTarget::Point([origin[0] - 8.0, origin[1] - 8.0]));
            layer.placement.as_mut().unwrap().gap = 0.0;
            assert!(fixture.tree.update_open_layer(surface, layer).unwrap());
        }
        let elapsed = std::time::Duration::from_millis(elapsed_ms);
        let _ = fixture.tree.tick_caret(elapsed.as_secs_f32());
        fixture.layout();
        let option = fixture.node("option");
        let point = if flip {
            [origin[0] + offset, origin[1]]
        } else {
            let bounds = fixture.tree.visual_bounds(option).unwrap();
            let point = [
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            ];
            fixture.event(InputEvent::PointerMove {
                id,
                point,
                delta: [point[0] - origin[0], point[1] - origin[1]],
            });
            point
        };
        assert_eq!(fixture.tree.hit_test(surface, point), Some(option));
        fixture.event(InputEvent::PointerUp { id, button, point });
        assert!(fixture.tree.pointer_capture(id).is_none());
        assert_eq!(
            fixture.collection().open_state(&fixture.tree).presented,
            !selected,
            "travel {offset}px, elapsed {elapsed_ms}ms, placement flip {flip}"
        );
        assert_eq!(
            fixture
                .runtime
                .state(fixture.id())
                .unwrap()
                .accepted_value()
                .as_str(),
            selected.then_some("first")
        );
        let actions = fixture
            .store
            .publish_frame(&mut fixture.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        if selected {
            let select = fixture.store.action_interner_mut().intern("select");
            assert!(matches!(actions.as_slice(), [UiAction::Trigger {
                action, source, payload: Some(payload), ..
            }] if *action == select && *source == option && payload.as_str() == Some("first")));
        } else {
            assert!(actions.is_empty());
        }
    }
}

#[test]
fn clipped_select_dismisses_on_layout_and_cancels_the_opening_press() {
    let mut fixture = Fixture::new(
        r#"
row(h: 130px)
select(key: "collection", h: 30px) {
    row(key: "trigger", w: 100px, h: 30px) as export part trigger
    row(key: "popup") as export part content {
        row(key: "option", w: 100px, h: 30px) as export part option
    }
}
"#,
    );
    let surface = fixture.mount.root();
    let trigger = fixture.node("trigger");
    let popup = fixture.node("popup");
    let bounds = fixture.tree.visual_bounds(trigger).unwrap();
    let point = [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ];
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    fixture.event(InputEvent::PointerDown { id, point, button });
    assert!(fixture.collection().open_state(&fixture.tree).presented);
    assert_eq!(fixture.tree.pointer_capture(id).unwrap().target, popup);

    fixture
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([400.0, 100.0])));
    assert!(fixture.tree.layer_surface(popup).is_none());
    fixture.runtime.sync_layout(&mut fixture.tree);
    assert_eq!(
        fixture.collection().open_state(&fixture.tree),
        Default::default()
    );
    assert_eq!(fixture.tree.state_attr(trigger, "data-open"), Some("false"));
    assert!(fixture.tree.pointer_capture(id).is_none());

    fixture.layout();
    fixture
        .runtime
        .sync_overlay_layout(&mut fixture.tree, surface);
    fixture.event(InputEvent::PointerUp { id, point, button });
    assert_eq!(
        fixture.collection().open_state(&fixture.tree),
        Default::default()
    );
    assert_eq!(
        fixture
            .runtime
            .state(fixture.id())
            .unwrap()
            .accepted_value(),
        &UiValue::Null
    );
    fixture.event(InputEvent::PointerDown { id, point, button });
    assert!(fixture.collection().open_state(&fixture.tree).presented);
}

#[test]
fn virtual_select_reopen_remaps_the_retained_slot_by_key_after_deferred_reorder() {
    let mut fixture = Fixture::new(
        r#"
select &collection(key: "collection") {
    row &trigger(key: "trigger", w: 100px, h: 24px) as export part trigger
    row &popup(key: "popup") as export part content
}
"#,
    );
    let id = fixture.id();
    let content = fixture.node("popup");
    let model = parse_blueprint(
        r#"@fret(1)
export component Row() {
    text("A", h: 24px)
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(model, "Row", 1, std::iter::empty::<&str>());
    let a = CollectionItem::new("a", "A");
    let b = CollectionItem::new("b", "B");
    assert!(fixture.runtime.set_collection_items(
        &mut fixture.tree,
        id,
        vec![a.clone(), b.clone()]
    ));
    fixture.bind(&mut pool, 0);
    fixture.tree.set_exit_transition(content, true);
    fixture.focus("trigger");
    fixture.key(KeyCode::Enter);
    fixture.key(KeyCode::Enter);
    assert!(
        fixture
            .tree
            .pseudo_state(content)
            .contains(PseudoState::EXITING)
    );
    assert!(
        fixture
            .runtime
            .set_collection_items(&mut fixture.tree, id, vec![b, a])
    );
    fixture.key(KeyCode::Enter);
    let old_row = pool.row_mount(&"a".into()).unwrap().root();
    assert_eq!(fixture.tree.state_attr(old_row, "data-label"), Some("A"));
    assert_eq!(
        fixture
            .tree
            .semantic_node(fixture.node("trigger"))
            .unwrap()
            .active_descendant,
        Some(old_row)
    );
    fixture.key(KeyCode::Home);
    assert_eq!(
        fixture.collection().pending_reveal_key(&fixture.tree),
        Some("b")
    );
    fixture.key(KeyCode::Enter);
    assert!(fixture.collection().open_state(&fixture.tree).presented);
    assert_eq!(
        fixture.runtime.state(id).unwrap().accepted_value().as_str(),
        Some("a")
    );
}

#[test]
fn virtual_select_extends_from_the_accepted_anchor_across_windows() {
    let mut fixture = Fixture::new(
        r#"
select &collection(key: "collection", multiple: true) {
    row &trigger(key: "trigger", w: 100px, h: 24px) as export part trigger
    row as export part content
}
"#,
    );
    let id = fixture.id();
    let model = parse_blueprint(
        r#"@fret(1)
export component Row() {
    text("Row", h: 24px)
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(model, "Row", 1, std::iter::empty::<&str>());
    let aster = CollectionItem::new("aster", "Aster");
    let mut birch = CollectionItem::new("birch", "Birch");
    birch.disabled = true;
    let cedar = CollectionItem::new("cedar", "Cedar");
    let dogwood = CollectionItem::new("dogwood", "Dogwood");
    assert!(fixture.runtime.set_collection_items(
        &mut fixture.tree,
        id,
        vec![aster.clone(), birch.clone(), cedar.clone(), dogwood.clone()]
    ));
    fixture.bind(&mut pool, 0);
    fixture.focus("trigger");
    fixture.key(KeyCode::Enter);
    fixture.key(KeyCode::Enter);
    assert_eq!(
        fixture.runtime.state(id).unwrap().accepted_value(),
        &UiValue::List(["aster".into()].into())
    );
    fixture.event(InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::End,
            fret_core::Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    });
    assert_eq!(
        fixture.collection().pending_reveal_key(&fixture.tree),
        Some("dogwood")
    );
    assert_eq!(
        fixture.runtime.state(id).unwrap().accepted_value(),
        &UiValue::List(["aster".into()].into())
    );
    assert!(fixture.runtime.set_collection_items(
        &mut fixture.tree,
        id,
        vec![birch, aster, cedar, dogwood]
    ));
    fixture.bind(&mut pool, 3);
    assert_eq!(fixture.collection().pending_reveal_key(&fixture.tree), None);
    assert_eq!(fixture.collection().highlighted_key(), Some("dogwood"));
    assert_eq!(
        fixture.runtime.state(id).unwrap().accepted_value(),
        &UiValue::List(["aster".into(), "cedar".into(), "dogwood".into()].into())
    );
    assert!(fixture.collection().open_state(&fixture.tree).presented);
}

#[test]
fn another_seat_cannot_clear_a_pending_virtual_reveal_or_unblock_confirm() {
    let mut fixture =
        Fixture::new("listbox &collection(key: \"collection\") { col as export part content }");
    let id = fixture.id();
    let surface = fixture.mount.root();
    let model = parse_blueprint(
        r#"@fret(1)
export component Row() {
    text("Row", h: 24px)
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(model, "Row", 1, std::iter::empty::<&str>());
    assert!(fixture.runtime.set_collection_items(
        &mut fixture.tree,
        id,
        vec![CollectionItem::new("a", "A"), CollectionItem::new("b", "B")]
    ));
    fixture.bind(&mut pool, 0);
    fixture.focus("collection");
    fixture.key(KeyCode::End);
    let other = SeatId(7);
    let owner = fixture.node("collection");
    assert!(fixture.tree.set_focus_for_seat(surface, other, owner));
    fixture.event(InputEvent::Navigate {
        direction: fret_core::NavDirection::Up,
        device: ActiveInputDevice::Gamepad,
        seat: other,
    });
    assert_eq!(fixture.collection().highlighted_key(), Some("a"));
    assert_eq!(
        fixture
            .collection()
            .pending_reveal_key_for_seat(&fixture.tree, SeatId::PRIMARY),
        Some("b")
    );
    assert_eq!(
        fixture
            .collection()
            .pending_reveal_key_for_seat(&fixture.tree, other),
        None
    );
    fixture.event(InputEvent::Confirm {
        seat: SeatId::PRIMARY,
        device: ActiveInputDevice::Gamepad,
    });
    assert_ne!(
        fixture.runtime.state(id).unwrap().accepted_value().as_str(),
        Some("a")
    );
    fixture.bind(&mut pool, 1);
    fixture.event(InputEvent::Confirm {
        seat: SeatId::PRIMARY,
        device: ActiveInputDevice::Gamepad,
    });
    assert_eq!(
        fixture.runtime.state(id).unwrap().accepted_value().as_str(),
        Some("b")
    );
}

#[test]
fn stable_highlight_has_constant_semantic_dirtiness() {
    for count in [4, 512] {
        let rows: String = (0..count)
            .map(|index| {
                format!(
                    "text(\"Entry {index}\", key: \"row-{index}\", h: 20px) as export part option\n"
                )
            })
            .collect();
        let mut fixture = Fixture::new(&format!(
            "listbox &collection(key: \"collection\") {{ {rows} }}"
        ));
        fixture.focus("collection");
        fixture.key(KeyCode::Home);
        let mut cursor = fixture.tree.subscribe_a11y();
        fixture.key(KeyCode::Arrow(fret_core::NavDirection::Down));
        let owner = fixture.node("collection");
        let first = fixture.node("row-0");
        let second = fixture.node("row-1");
        let dirty: Vec<_> = cursor
            .pull(&fixture.tree)
            .unwrap()
            .map(|(node, _)| node)
            .collect();
        assert!(
            dirty
                .iter()
                .all(|node| [owner, first, second].contains(node)),
            "{dirty:?}"
        );
        assert!(dirty.contains(&owner));
        assert_eq!(fixture.tree.state_attr(first, "data-active"), None);
        assert_eq!(fixture.tree.state_attr(second, "data-active"), Some("true"));
    }
}

#[test]
fn virtual_select_blocks_commit_until_the_logical_key_is_realized() {
    let mut fixture = Fixture::new(
        r#"
select &collection(key: "collection", default_value: "last") {
    row &trigger(key: "trigger", w: 100px, h: 24px) as export part trigger
    col as export part content
}
"#,
    );
    let id = fixture.id();
    let model = parse_blueprint(
        r#"@fret(1)
export component Row() {
    text("Row", h: 24px)
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(model, "Row", 1, std::iter::empty::<&str>());
    assert!(fixture.runtime.set_collection_items(
        &mut fixture.tree,
        id,
        vec![
            CollectionItem::new("first", "First"),
            CollectionItem::new("last", "Last")
        ]
    ));
    let bind = |fixture: &mut Fixture, pool: &mut VirtualRowPool<_>, index| {
        assert!(
            fixture
                .runtime
                .reconcile_collection_window(
                    &mut fixture.tree,
                    &mut fixture.store,
                    id,
                    pool,
                    [(index, &[][..])]
                )
                .unwrap()
        );
    };
    bind(&mut fixture, &mut pool, 0);
    fixture.focus("trigger");
    fixture.key(KeyCode::Enter);
    assert_eq!(
        fixture.collection().pending_reveal_key(&fixture.tree),
        Some("last")
    );
    fixture.key(KeyCode::Enter);
    assert!(fixture.collection().open_state(&fixture.tree).presented);
    bind(&mut fixture, &mut pool, 1);
    assert_eq!(fixture.collection().pending_reveal_key(&fixture.tree), None);
    fixture.key(KeyCode::Enter);
    assert!(!fixture.collection().open_state(&fixture.tree).presented);
    assert_eq!(
        fixture.runtime.state(id).unwrap().accepted_value(),
        &UiValue::from("last")
    );
}

#[test]
fn combobox_enter_submits_the_form_if_the_active_option_cannot_write() {
    let source = r#"
form &form {
    on submit => emit select("form")
    field &field {
        row as export part input {
            combobox &collection(key: "collection", @VALUE@) {
                text_input(key: "editor", w: 160px, h: 24px) as export part input
                row as export part content {
                    text("Cypress", item_key: "cypress", h: 24px) as export part option
                }
            }
        }
    }
}
"#;
    for (port, writable) in [("value: null", false), ("default_value: null", true)] {
        let mut fixture = Fixture::new(&source.replace("@VALUE@", port));
        fixture.focus("editor");
        fixture.event(InputEvent::TextCommit("Cyp".into()));
        assert!(fixture.collection().open_state(&fixture.tree).presented);
        assert_eq!(fixture.collection().highlighted_key(), Some("cypress"));
        fixture.key(KeyCode::Enter);
        let actions = fixture
            .store
            .publish_frame(&mut fixture.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let accepted = fixture
            .runtime
            .state(fixture.id())
            .unwrap()
            .accepted_value();
        if writable {
            assert_eq!(accepted.as_str(), Some("cypress"));
            assert!(actions.is_empty());
        } else {
            assert_eq!(accepted, &UiValue::Null);
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(payload), .. }]
                    if payload.as_str() == Some("form"))
            );
        }
    }
}

#[test]
fn autocomplete_opens_on_the_initial_numeric_selection() {
    let mut fixture = Fixture::new(
        r#"
autocomplete &collection(key: "collection", default_value: 42) {
    text_input(key: "editor", w: 160px, h: 24px) as export part input
    row as export part content {
        text("Alder", item_key: 1, h: 24px) as export part option
        text("Cypress", item_key: 42, h: 24px) as export part option
    }
}
"#,
    );
    assert_eq!(fixture.collection().inline_input_value(), "Cypress");
    fixture.focus("editor");
    fixture.key(KeyCode::Arrow(fret_core::NavDirection::Down));
    assert_eq!(
        fixture.collection().highlighted_value(),
        Some(&UiValue::I64(42))
    );
}

#[test]
fn autocomplete_replaces_the_query_with_the_selected_numeric_option_label() {
    let mut fixture = Fixture::new(
        r#"
autocomplete &collection(key: "collection") {
    text_input(key: "editor", w: 160px, h: 24px) as export part input
    row as export part content {
        text("Cypress", item_key: 42, h: 24px) as export part option
    }
}
"#,
    );
    fixture.focus("editor");
    fixture.event(InputEvent::TextCommit("Cyp".into()));
    assert_eq!(fixture.collection().inline_input_value(), "Cyp");
    fixture.key(KeyCode::Arrow(fret_core::NavDirection::Down));
    assert_eq!(
        fixture.collection().highlighted_value(),
        Some(&UiValue::I64(42))
    );
    fixture.key(KeyCode::Enter);
    assert_eq!(
        fixture
            .runtime
            .state(fixture.id())
            .unwrap()
            .accepted_value(),
        &UiValue::I64(42)
    );
    assert!(!fixture.collection().open_state(&fixture.tree).presented);
    assert_eq!(fixture.collection().inline_input_value(), "Cypress");
    let editor = fixture.node("editor");
    assert!(
        matches!(fixture.tree.text_content(editor), Some(fret_core::text::TextContent::Plain(text)) if text == "Cypress")
    );
}

#[test]
fn free_text_equal_to_an_option_key_is_preserved_by_both_confirm_devices() {
    for confirm in [
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: false,
        },
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    ] {
        let mut fixture = Fixture::new(
            r#"
autocomplete &collection(key: "collection") {
    text_input &editor(key: "editor", h: 24px, w: 160px) as export part input
    row as export part content {
        text &option("Different label", key: "option", item_key: "typed", h: 24px) as export part option
    }
}
"#,
        );
        fixture.focus("editor");
        fixture.event(InputEvent::TextCommit("typed".into()));
        fixture.event(confirm);
        assert_eq!(
            fixture
                .runtime
                .state(fixture.id())
                .unwrap()
                .accepted_value()
                .as_str(),
            Some("typed")
        );
        assert_eq!(fixture.collection().inline_input_value(), "typed");
        assert_eq!(
            fixture
                .tree
                .state_attr(fixture.node("option"), "data-selected"),
            Some("false")
        );
    }
}

#[test]
fn fuzzy_match_chooses_the_compact_late_graphemes() {
    let text = "A… …🧑‍🚀 A🧑‍🚀";
    let compact = fuzzy_match(text, "a🧑‍🚀").unwrap();
    let sparse = fuzzy_match("A… …🧑‍🚀", "a🧑‍🚀").unwrap();
    assert!(compact.score > sparse.score);
    let [bytes] = compact.byte_ranges.as_slice() else {
        panic!("expected a single span")
    };
    assert_eq!(&text[bytes.clone()], "A🧑‍🚀");
    assert_eq!(compact.grapheme_ranges.first(), Some(&(6..8)));
}

#[test]
fn long_fuzzy_match_returns_exact_grapheme_spans_with_bounded_work() {
    let count = 32_768;
    let query = "a".repeat(count) + "🧑‍🚀";
    let text = "Ax".repeat(count) + "🧑‍🚀";
    let matched = fuzzy_match(&text, &query).unwrap();
    assert_eq!(matched.byte_ranges.len(), count + 1);
    assert_eq!(matched.grapheme_ranges.len(), count + 1);
    for index in 0..count {
        assert_eq!(matched.grapheme_ranges[index], 2 * index..2 * index + 1);
        assert_eq!(&text[matched.byte_ranges[index].clone()], "A");
    }
    assert_eq!(matched.grapheme_ranges[count], 2 * count..2 * count + 1);
    assert_eq!(&text[matched.byte_ranges[count].clone()], "🧑‍🚀");
    assert!(fuzzy_match(&text, &(query + "z")).is_none());
}

#[test]
fn controlled_palette_readback_reranks_results_and_aliases_without_false_label_spans() {
    let mut fixture = Fixture::new(
        r#"
button &editor(key: "editor", value: "Editor", h: 24px)
command_palette &collection(key: "collection", query: query) {
    row as export part content {
        text_input &search(value <=> query, h: 24px, w: 160px) as export part input
        row as export part results {
            text(h: 24px) as export part option
            text(h: 24px) as export part option
            text(h: 24px) as export part option
        }
    }
}
"#,
    );
    let id = fixture.id();
    let query = fixture.store.path("query");
    let alias = ActionId(70);
    let sparse = ActionId(71);
    let exact = ActionId(72);
    for (action, label) in [
        (alias, "A long series before B"),
        (sparse, "A B"),
        (exact, "AB"),
    ] {
        fixture
            .tree
            .commands_mut()
            .register(CommandDescriptor::new(action, label));
    }
    assert!(fixture.store.set(query, UiValue::from("ab")));
    fixture
        .runtime
        .flush(&mut fixture.tree, &mut fixture.store, &mut fixture.mount)
        .unwrap();
    fixture.focus("editor");
    assert!(fixture.runtime.open_collection(
        &mut fixture.tree,
        fixture.mount.root(),
        id,
        SeatId::PRIMARY
    ));
    assert!(fixture.runtime.set_command_palette_aliases(
        &mut fixture.tree,
        id,
        alias,
        vec!["ab".into()]
    ));
    assert_eq!(fixture.collection().filter_query(), "ab");
    assert_eq!(fixture.collection().inline_input_value(), "ab");
    let results = fixture.collection().command_results();
    assert_eq!(
        results.iter().map(|item| item.action).collect::<Vec<_>>(),
        [exact, alias, sparse]
    );
    assert_eq!(results[0].matched.grapheme_ranges, vec![0..2]);
    assert!(results[1].matched.grapheme_ranges.is_empty());
    assert!(results[1].matched.byte_ranges.is_empty());
    assert_eq!(results[2].matched.grapheme_ranges, vec![0..1, 2..3]);
    assert!(fixture.store.set(query, UiValue::from("series")));
    fixture
        .runtime
        .flush(&mut fixture.tree, &mut fixture.store, &mut fixture.mount)
        .unwrap();
    assert_eq!(fixture.collection().filter_query(), "series");
    assert_eq!(fixture.collection().inline_input_value(), "series");
    assert_eq!(fixture.collection().command_results().len(), 1);
    assert_eq!(fixture.collection().command_results()[0].action, alias);
}

#[test]
fn autocomplete_keeps_the_first_character_typed_during_exit() {
    let mut fixture = Fixture::new(
        r#"
autocomplete &collection(key: "collection") {
    text_input &editor(key: "editor", h: 24px, w: 160px) as export part input
    row &popup(key: "popup") as export part content {
        text("Abacus", item_key: "abacus", h: 24px) as export part option
    }
}
"#,
    );
    let popup = fixture.node("popup");
    fixture.tree.set_exit_transition(popup, true);
    fixture.focus("editor");
    fixture.event(InputEvent::TextCommit("A".into()));
    fixture.key(KeyCode::Enter);
    assert!(
        fixture
            .tree
            .pseudo_state(popup)
            .contains(PseudoState::EXITING)
    );
    fixture.event(InputEvent::TextCommit("b".into()));
    assert!(fixture.collection().open_state(&fixture.tree).presented);
    assert!(
        !fixture
            .tree
            .pseudo_state(popup)
            .contains(PseudoState::EXITING)
    );
    assert_eq!(fixture.collection().inline_input_value(), "Ab");
    assert_eq!(fixture.collection().filter_query(), "Ab");
    assert_eq!(fixture.collection().highlighted_key(), Some("abacus"));
}

#[test]
fn programmatic_blur_retires_the_popup_before_options_are_cleared() {
    let mut fixture = Fixture::from_source(
        r#"@fret(1)
struct OptionRow { label: String }
extern items: List<OptionRow>
keyframes popup_exit { from { opacity: 1 } to { opacity: 0 } }
skin PopupExit {
    @animation(frames: popup_exit, track: "exit", duration: 100ms, phase: .exit)
}
export component Main() {
col {
autocomplete &collection(key: "collection") {
    text_input &editor(key: "editor", h: 24px, w: 160px) as export part input
    col &popup(key: "popup", skin: PopupExit) as export part content {
        for row in items key row.label {
            text &option(row.label, key: "option", item_key: row.label, h: 24px) as export part option
        }
    }
}
button &after(key: "after", value: "After", h: 24px)
}
}
"#,
    );
    let items = fixture.store.path("items");
    assert!(
        fixture.store.set(
            items,
            UiValue::List(
                ["Cedar", "Aster"]
                    .map(|label| UiValue::Object(std::sync::Arc::new(
                        [("label".into(), label.into())].into()
                    )))
                    .into()
            )
        )
    );
    fixture
        .runtime
        .flush(&mut fixture.tree, &mut fixture.store, &mut fixture.mount)
        .unwrap();
    fixture.focus("editor");
    fixture.event(InputEvent::TextCommit("Ced".into()));
    fixture.layout();
    let popup = fixture.node("popup");
    let option = fixture
        .mount
        .live_nodes()
        .find(|&node| {
            fixture.mount.part(node) == Some("option")
                && fixture
                    .tree
                    .text_content(node)
                    .is_some_and(|text| text.as_str() == "Cedar")
        })
        .unwrap();
    assert_eq!(fixture.tree.state_attr(popup, "data-count"), Some("1"));
    fixture.tree.set_exit_transition(popup, true);
    fixture.focus("after");
    assert_eq!(fixture.collection().filter_query(), "Ced");
    assert!(
        fixture
            .tree
            .pseudo_state(popup)
            .contains(PseudoState::EXITING)
    );
    assert!(fixture.store.set(items, UiValue::List([].into())));
    fixture
        .runtime
        .flush(&mut fixture.tree, &mut fixture.store, &mut fixture.mount)
        .unwrap();
    assert_eq!(fixture.collection().filter_query(), "Ced");
    assert_eq!(fixture.tree.state_attr(popup, "data-count"), Some("1"));
    assert_eq!(fixture.tree.state_attr(option, "data-active"), Some("true"));
    assert_eq!(
        fixture.tree.text_content(option).map(|text| text.as_str()),
        Some("Cedar")
    );
    assert!(!fixture.tree.can_interact_for_seat(
        fixture.mount.root(),
        SeatId::PRIMARY,
        option,
        Interaction::Activate,
    ));
    assert!(
        fixture
            .tree
            .pseudo_state(popup)
            .contains(fret_core::PseudoState::EXITING)
    );
    assert_eq!(fixture.tree.focused(), Some(fixture.node("after")));
    let id = fixture.id();
    assert!(fixture.runtime.open_collection(
        &mut fixture.tree,
        fixture.mount.root(),
        id,
        SeatId::PRIMARY
    ));
    fixture
        .runtime
        .flush(&mut fixture.tree, &mut fixture.store, &mut fixture.mount)
        .unwrap();
    assert_eq!(fixture.collection().filter_query(), "");
    assert_eq!(fixture.tree.state_attr(popup, "data-empty"), Some("true"));
    assert!(fixture.collection().open_state(&fixture.tree).presented);
}

#[test]
fn modal_select_and_tooltip_share_one_opening_branch() {
    let mut ui = Fixture::new(
        r#"
dialog {
    button(key: "open-dialog", w: 100px, h: 28px) as export part trigger
    col(key: "dialog", w: 220px, h: 160px) as export part content {
        select(key: "collection") {
            button(key: "trigger", w: 100px, h: 24px) as export part trigger
            col(key: "select", w: 100px, h: 44px) as export part content {
                row(item_key: "a", h: 24px) as export part option {
                    tooltip(open: true) {
                        row(w: 80px, h: 24px) as export part trigger
                        text("Option help", key: "tooltip", w: 100px, h: 20px) as export part content
                    }
                }
            }
        }
    }
}
"#,
    );
    let root = ui.mount.root();
    ui.focus("open-dialog");
    ui.key(KeyCode::Enter);
    ui.layout();
    let [modal, select, tooltip] = ["dialog", "select", "tooltip"].map(|key| ui.node(key));
    let id = ui.id();
    assert!(
        ui.runtime
            .open_collection(&mut ui.tree, root, id, SeatId::PRIMARY)
    );
    ui.layout();
    ui.runtime.sync_layout(&mut ui.tree);
    ui.layout();

    let [modal_opening, select_opening, tooltip_opening] =
        [modal, select, tooltip].map(|root| ui.runtime.floating_opening(&ui.tree, root).unwrap());
    assert_eq!(
        ui.tree
            .presentation_layer(select_opening)
            .unwrap()
            .parent_layer,
        Some(modal)
    );
    assert_eq!(
        ui.tree
            .presentation_layer(tooltip_opening)
            .unwrap()
            .parent_layer,
        Some(select)
    );
    assert!(ui.tree.opening_contains(modal_opening, tooltip));

    ui.focus("trigger");
    ui.key(KeyCode::Escape);
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    let [attempt] = attempts.as_slice() else {
        panic!("expected one Escape dismissal, got {attempts:?}");
    };
    assert_eq!(
        (attempt.root, attempt.reason),
        (select, DismissReason::Escape)
    );
    assert!(
        ui.runtime
            .dismiss_attempt(&mut ui.tree, &mut ui.store, *attempt)
    );
    assert_eq!(ui.tree.opening_id(modal), Some(modal_opening));
    assert_eq!(ui.tree.opening_id(select), None);
    assert_eq!(ui.tree.opening_id(tooltip), None);
}

#[test]
fn seat_two_gamepad_back_closes_combobox_with_focus_on_its_invoker() {
    let mut ui = Fixture::new(
        r#"
dialog {
    button(key: "open-dialog", w: 100px, h: 28px) as export part trigger
    col(key: "dialog", w: 240px, h: 150px) as export part content {
        combobox(key: "collection") {
            text_input(key: "editor", w: 120px, h: 28px) as export part input
            col(key: "popup", w: 140px, h: 60px) as export part content {
                text("Option", item_key: "opt", h: 24px) as export part option
            }
        }
    }
}
"#,
    );
    let seat = SeatId(2);
    let root = ui.mount.root();
    ui.focus("open-dialog");
    ui.key(KeyCode::Enter);
    ui.layout();
    let [modal, editor, popup] = ["dialog", "editor", "popup"].map(|key| ui.node(key));
    let modal_opening = ui.tree.opening_id(modal).unwrap();
    assert!(ui.tree.set_focus_for_seat(root, seat, editor));
    let id = ui.id();
    assert!(ui.runtime.open_collection(&mut ui.tree, root, id, seat));
    ui.layout();
    let popup_opening = ui.runtime.floating_opening(&ui.tree, popup).unwrap();
    assert_eq!(ui.tree.presentation_seat(popup).unwrap().seat, seat);
    assert_eq!(ui.tree.focused_for_seat(seat), Some(editor));
    assert!(!ui.tree.opening_contains(popup_opening, editor));

    let response = ui.runtime.dispatch(
        &mut ui.tree,
        &mut ui.store,
        root,
        InputEvent::Cancel {
            device: ActiveInputDevice::Gamepad,
            seat,
        },
        Default::default(),
    );
    assert!(response.consumed);
    assert_eq!(response.seat, seat);
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    let [attempt] = attempts.as_slice() else {
        panic!("expected one Gamepad Back dismissal, got {attempts:?}");
    };
    assert_eq!(
        (attempt.root, attempt.seat, attempt.reason),
        (popup, seat, DismissReason::Escape)
    );
    assert!(
        ui.runtime
            .dismiss_attempt(&mut ui.tree, &mut ui.store, *attempt)
    );
    assert_eq!(ui.tree.opening_id(popup), None);
    assert_eq!(ui.tree.opening_id(modal), Some(modal_opening));
    assert_eq!(ui.tree.focused_for_seat(seat), Some(editor));
}

#[test]
fn controlled_portal_updates_placement_replaces_host_and_recovers_an_endpoint() {
    let source = r#"@fret(1)
extern readonly host_visible: Bool
export component Main() {
    col {
        frame &first(key: "first", w: 360px, h: 120px, visible: host_visible)
            @portal_host(space: .local, clip: .surface, modal: .surface)
        frame &second(key: "second", w: 360px, h: 120px)
            @portal_host(space: .local, clip: .surface, modal: .surface)
        select(key: "collection") {
            button &trigger(key: "trigger", w: 100px, h: 24px) as export part trigger
            col(key: "popup", w: 100px, h: 36px) as export part content
                @portal(to: &first) @anchor_to(&trigger, placement: .top_start) {
                text("Aster", item_key: "a", h: 24px) as export part option
            }
        }
    }
}
"#;
    let mut ui = Fixture::from_source(source);
    let root = ui.mount.root();
    let popup = ui.node("popup");
    let visible = ui.store.path("host_visible");
    assert!(ui.store.set(visible, true.into()));
    ui.flush();
    ui.layout();
    let id = ui.id();
    assert!(
        ui.runtime
            .open_collection(&mut ui.tree, root, id, SeatId::PRIMARY)
    );
    ui.layout();
    let first = ui.runtime.floating_opening(&ui.tree, popup).unwrap();
    assert_eq!(
        ui.tree.portal_host(popup).unwrap().panel(),
        ui.node("first")
    );
    let before = ui.tree.layer_placement(popup).unwrap();

    let shifted = source.replace(".top_start", ".bottom_end");
    ui.runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&shifted).unwrap(),
        )
        .unwrap();
    ui.layout();
    assert_eq!(ui.runtime.floating_opening(&ui.tree, popup), Some(first));
    assert_ne!(ui.tree.layer_placement(popup).unwrap(), before);

    assert!(ui.store.set(visible, false.into()));
    ui.flush();
    ui.layout();
    ui.runtime.sync_layout(&mut ui.tree);
    assert_eq!(ui.tree.opening_id(popup), None);
    assert!(ui.collection().open_state(&ui.tree).requested_open);
    assert!(!ui.collection().open_state(&ui.tree).presented);
    assert!(ui.store.set(visible, true.into()));
    ui.flush();
    ui.layout();
    ui.runtime.sync_layout(&mut ui.tree);
    let restored = ui.runtime.floating_opening(&ui.tree, popup).unwrap();
    assert_ne!(restored, first);
    assert!(ui.collection().open_state(&ui.tree).presented);

    let other_host = shifted.replace("@portal(to: &first)", "@portal(to: &second)");
    ui.runtime
        .reload(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.mount,
            parse_blueprint(&other_host).unwrap(),
        )
        .unwrap();
    ui.layout();
    let moved = ui.runtime.floating_opening(&ui.tree, popup).unwrap();
    assert_ne!(moved, restored);
    assert_eq!(
        ui.tree.portal_host(popup).unwrap().panel(),
        ui.node("second")
    );
    for rect in [
        Rect::new(40.0, 50.0, 12.0, 14.0),
        Rect::new(95.0, 85.0, 18.0, 18.0),
    ] {
        let before = ui.tree.layer_placement(popup).unwrap();
        assert!(
            ui.runtime
                .set_floating_anchor(&mut ui.tree, moved, AnchorSource::Rect(rect))
        );
        ui.layout();
        assert_eq!(ui.tree.opening_id(popup), Some(moved));
        assert_ne!(ui.tree.layer_placement(popup).unwrap(), before);
    }

    ui.tree.retire_input_seat(SeatId::PRIMARY);
    ui.flush();
    ui.runtime.sync_layout(&mut ui.tree);
    assert_eq!(ui.tree.opening_id(popup), None);
}

#[test]
fn palette_close_readback_is_invalidated_by_a_child_modal_even_after_it_closes() {
    for close_child_before_readback in [false, true] {
        let mut ui = Fixture::from_source(
            r#"@fret(1)
extern shown: Bool
export component Main() {
    command_palette(key: "collection", open <=> shown, authored_results: true) {
        col(key: "palette", w: 260px, h: 170px) as export part content {
            text_input(w: 180px, h: 26px) as export part input
            row as export part results { text("Delete", item_key: "delete") as export part option }
            dialog {
                button(key: "open-confirmation", w: 120px, h: 26px) as export part trigger
                col(key: "confirmation", w: 100px, h: 60px) as export part content {
                    button(value: "Keep project", w: 90px, h: 20px) as export part close
                }
            }
        }
    }
}"#,
        );
        let shown = ui.store.path("shown");
        assert!(ui.store.set(shown, true.into()));
        ui.flush();
        ui.layout();
        let [palette, child] = ["palette", "confirmation"].map(|key| ui.node(key));
        let opening = ui.runtime.floating_opening(&ui.tree, palette).unwrap();

        ui.key(KeyCode::Escape);
        let actions: Vec<_> = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect();
        assert!(actions.iter().any(|action| matches!(action,
            UiAction::SetPath { path, phase: fret_core::EditPhase::Commit, .. } if *path == shown
        )));
        assert_eq!(ui.tree.opening_id(palette), Some(opening));

        ui.focus("open-confirmation");
        ui.key(KeyCode::Enter);
        ui.layout();
        let child_opening = ui.tree.opening_id(child).unwrap();
        assert!(ui.tree.opening_contains(opening, child));
        if close_child_before_readback {
            ui.key(KeyCode::Escape);
            assert_eq!(ui.tree.opening_id(child), None);
        }
        let focus = ui.tree.focused();
        assert!(ui.store.set(shown, false.into()));
        ui.flush();
        assert_eq!(ui.tree.opening_id(palette), Some(opening));
        assert_eq!(
            ui.tree.opening_id(child),
            (!close_child_before_readback).then_some(child_opening)
        );
        assert_eq!(ui.tree.focused(), focus);

        assert!(ui.store.set(shown, true.into()));
        ui.flush();
        assert!(ui.store.set(shown, false.into()));
        ui.flush();
        assert_eq!(ui.tree.opening_id(palette), None);
        assert_eq!(ui.tree.opening_id(child), None);
    }
}

#[test]
fn keyboard_highlight_survives_stationary_pointer_and_mouse_jitter() {
    let mut fixture = Fixture::new(
        r#"
listbox &collection(key: "collection", w: 100px) {
    col {
        text &aster("Aster", hit: .opaque, selectable: false, key: "aster", item_key: "aster", w: 100px, h: 24px) as export part option
        text("Cedar", hit: .opaque, selectable: false, item_key: "cedar", w: 100px, h: 24px) as export part option
    }
}
"#,
    );
    let bounds = fixture.tree.visual_bounds(fixture.node("aster")).unwrap();
    let [x, y] = [bounds.x + 12.0, bounds.y + 12.0];
    let motion = |x, delta| InputEvent::PointerMove {
        id: fret_core::PointerId::Mouse,
        point: [x, y],
        delta: [delta, 0.0],
    };
    fixture.focus("collection");
    fixture.event(motion(x, 2.0));
    assert_eq!(fixture.collection().active_index(), Some(0));
    fixture.key(KeyCode::Arrow(fret_core::NavDirection::Down));
    assert_eq!(fixture.collection().active_index(), Some(1));
    fixture.runtime.dispatch(
        &mut fixture.tree,
        &mut fixture.store,
        fixture.mount.root(),
        motion(x, 8.0).with_origin(fret_core::input::InputOrigin::Programmatic),
        Default::default(),
    );
    assert_eq!(fixture.collection().active_index(), Some(1));
    for (offset, delta) in [(0.0, 0.0), (0.5, 0.5), (1.0, 0.5)] {
        fixture.event(motion(x + offset, delta));
        assert_eq!(fixture.collection().active_index(), Some(1));
    }
    fixture.event(motion(x + 1.5, 0.5));
    assert_eq!(fixture.collection().active_index(), Some(0));
}

#[test]
fn rejected_multiselect_write_preserves_the_accepted_range_anchor() {
    let mut fixture = Fixture::new(
        r#"
listbox &collection(key: "collection", multiple: true, value <=> selection) {
    text("Aster", hit: .opaque, item_key: "aster", h: 24px) as export part option
    text("Birch", hit: .opaque, item_key: "birch", disabled: true, h: 24px) as export part option
    text("Cedar", hit: .opaque, item_key: "cedar", h: 24px) as export part option
    text("Dogwood", hit: .opaque, item_key: "dogwood", h: 24px) as export part option
}
"#,
    );
    let selection = fixture.store.path("selection");
    assert!(fixture.store.set(selection, UiValue::List([].into())));
    fixture
        .runtime
        .flush(&mut fixture.tree, &mut fixture.store, &mut fixture.mount)
        .unwrap();
    let id = fixture.id();
    fixture.focus("collection");
    fixture.key(KeyCode::Home);
    fixture.key(KeyCode::Space);
    let first = fixture.runtime.state(id).unwrap().edit_key().unwrap();
    assert!(fixture.runtime.acknowledge_write(
        &mut fixture.tree,
        &mut fixture.store,
        first,
        WriteOutcome::Accepted {
            canonical: UiValue::List(["aster".into()].into()),
            revision: 7,
        }
    ));
    fixture.key(KeyCode::Arrow(fret_core::NavDirection::Down));
    fixture.key(KeyCode::Space);
    let second = fixture.runtime.state(id).unwrap().edit_key().unwrap();
    assert!(fixture.runtime.acknowledge_write(
        &mut fixture.tree,
        &mut fixture.store,
        second,
        WriteOutcome::Rejected(WriteRejection {
            code: "rejected".into(),
            message: "Rejected selection".into()
        })
    ));
    fixture.event(InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Arrow(fret_core::NavDirection::Down),
            fret_core::Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    });
    assert_eq!(
        fixture.runtime.state(id).unwrap().draft_value(),
        Some(&UiValue::List(
            ["aster".into(), "cedar".into(), "dogwood".into()].into()
        ))
    );
}
