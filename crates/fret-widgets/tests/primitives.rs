use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, CommitPolicy, EditPhase, InputEvent, InputResponse,
    NavDirection, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, PseudoState, UiAction,
    UiTree, UiValue, WriteBinding,
    behaviors::{KeepLifecycle, SelectionMode},
    input::{CueId, CueSpec, CueTrigger, DragKindId, KeyCode, KeyStroke, Modifiers},
    layout::{Display, FlexDirection, Length, Size, ViewportMetrics, layout_tree},
    paint::extract_draw_list,
    text::TextLayoutCache,
};
use fret_data::{DataStore, PathOrigin};
use fret_render::{Color, DrawCmd, DrawList, NineSliceInsets, Rect, TextureId, UvRect};
use fret_widgets::primitives::{
    DragNumber, Dropdown, NumberRange, Primitive, Tab, Tabs, TreeItem, TreeView, WidgetKind,
    Widgets,
};

struct Ui {
    tree: UiTree,
    widgets: Widgets,
    root: NodeId,
}

impl Ui {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let mut widgets = Widgets::default();
        let root = widgets
            .spawn(
                &mut tree,
                None,
                Primitive::Box,
                NodeStyle {
                    flex_direction: FlexDirection::Column,
                    ..fixed(240.0, 320.0)
                },
            )
            .unwrap();
        Self {
            tree,
            widgets,
            root,
        }
    }

    fn spawn(&mut self, primitive: Primitive, style: NodeStyle) -> NodeId {
        self.widgets
            .spawn(&mut self.tree, Some(self.root), primitive, style)
            .unwrap()
    }

    fn layout(&mut self) {
        layout_tree(
            &mut self.tree,
            ViewportMetrics::new((240.0, 320.0)),
            |_, kind, _, _, _| {
                let units = match kind {
                    NodeKind::Text(text) => text.chars().count(),
                    _ => 0,
                };
                Size {
                    width: 8.0 * units as f32,
                    height: 20.0,
                }
            },
        );
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch_input(&mut self.tree, self.root, event)
    }

    fn press(&mut self, [x, y]: [f32; 2]) -> InputResponse {
        self.send(InputEvent::PointerDown {
            id: PointerId::Mouse,
            x,
            y,
            button: PointerButton::Primary,
        })
    }

    fn release(&mut self, [x, y]: [f32; 2]) -> InputResponse {
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            x,
            y,
            button: PointerButton::Primary,
        })
    }

    fn click(&mut self, node: NodeId) {
        let point = center(self.tree.visual_bounds(node).unwrap());
        assert!(self.press(point).consumed);
        assert!(self.release(point).consumed);
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key,
                modifiers: Modifiers::default(),
            },
            repeat: false,
        })
    }

    fn confirm(&mut self) {
        assert!(
            self.send(InputEvent::Confirm {
                device: ActiveInputDevice::Gamepad
            })
            .consumed
        );
    }

    fn navigate(&mut self, direction: NavDirection) {
        assert!(
            self.send(InputEvent::Navigate {
                direction,
                device: ActiveInputDevice::Gamepad
            })
            .consumed
        );
    }
}

fn fixed(width: f32, height: f32) -> NodeStyle {
    NodeStyle {
        width: Length::Px(width),
        height: Length::Px(height),
        flex_shrink: 0.0,
        ..Default::default()
    }
}

fn center(rect: Rect) -> [f32; 2] {
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

#[test]
fn box_text_sprite_button_input_scroll_and_viewport_use_the_shared_tree() {
    let mut ui = Ui::new();
    let mut store = DataStore::new();
    let text = ui.spawn(Primitive::Text("Label".into()), fixed(80.0, 20.0));
    let insets = NineSliceInsets::all(3.0);
    let sprite = ui.spawn(
        Primitive::Sprite {
            texture: TextureId(10),
            uv: UvRect::FULL,
            nine_slice: Some(insets),
        },
        fixed(80.0, 20.0),
    );
    let button = ui.spawn(
        Primitive::Button {
            label: "Open".into(),
            action: Some(ActionId(9)),
        },
        fixed(80.0, 20.0),
    );
    let cue = CueSpec {
        cue: CueId("fret.click".into()),
        haptic: Default::default(),
    };
    ui.tree.set_cue(button, CueTrigger::Click, Some(cue));
    let path = store.path("label");
    let input = ui.spawn(
        Primitive::TextInput {
            value: "a".into(),
            binding: Some(WriteBinding {
                path,
                commit: CommitPolicy::Change,
            }),
        },
        fixed(80.0, 20.0),
    );
    let scroll = ui.spawn(
        Primitive::ScrollView,
        NodeStyle {
            flex_direction: FlexDirection::Column,
            ..fixed(80.0, 30.0)
        },
    );
    let row = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(scroll),
            Primitive::Box,
            fixed(80.0, 90.0),
        )
        .unwrap();
    let uv = UvRect {
        u0: 0.25,
        v0: 0.0,
        u1: 0.75,
        v1: 1.0,
    };
    let viewport = ui.spawn(
        Primitive::Viewport {
            texture: TextureId(12),
            uv,
            interactive: true,
            content_size: Some([160.0, 80.0]),
        },
        fixed(120.0, 120.0),
    );
    for (id, kind) in [
        (ui.root, WidgetKind::Box),
        (text, WidgetKind::Text),
        (sprite, WidgetKind::Sprite),
        (button, WidgetKind::Button),
        (input, WidgetKind::TextInput),
        (scroll, WidgetKind::ScrollView),
        (viewport, WidgetKind::Viewport),
    ] {
        assert_eq!(ui.widgets.kind(id), Some(kind));
    }
    let token = store.path_with_origin("$surface.raised", PathOrigin::Token);
    store.set(token, UiValue::Color(Color::WHITE));
    ui.widgets.bind_theme(&ui.tree, &mut store, ui.root, None);
    store.flush(&mut ui.tree);
    assert_eq!(ui.tree.style(button).unwrap().background, Color::WHITE);
    store.set(token, UiValue::Color(Color::BLACK));
    store.flush(&mut ui.tree);
    assert_eq!(ui.tree.style(button).unwrap().background, Color::BLACK);
    ui.layout();

    ui.click(button);
    assert_eq!(
        ui.tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::Trigger {
            source: button,
            action: ActionId(9),
            source_kind: ChangeSource::Mouse
        }]
    );
    assert_eq!(ui.tree.drain_cues()[0].trigger, CueTrigger::Click);
    ui.click(input);
    assert!(ui.tree.is_text_editing(input));
    ui.send(InputEvent::TextCommit("猫".into()));
    assert_eq!(
        ui.tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: input,
            path,
            value: UiValue::Str("a猫".into()),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Keyboard,
        }]
    );

    let [x, y] = center(ui.tree.bounds(scroll).unwrap());
    assert!(
        ui.send(InputEvent::Wheel {
            id: PointerId::Mouse,
            x,
            y,
            delta: [0.0, 15.0]
        })
        .consumed
    );
    assert_eq!(ui.tree.scroll_offset(scroll), [0.0, 15.0]);
    assert_eq!(
        ui.tree.visual_bounds(row).unwrap().y,
        ui.tree.bounds(row).unwrap().y - 15.0
    );

    let bounds = ui.tree.bounds(viewport).unwrap();
    assert_eq!(
        ui.press([bounds.x + 20.0, bounds.y + 10.0]).viewport_hit,
        None
    );
    ui.release([bounds.x + 20.0, bounds.y + 10.0]);
    assert_eq!(
        ui.press([bounds.x + 20.0, bounds.y + 40.0]).viewport_hit,
        Some((viewport, [20.0, 10.0]))
    );
    assert_eq!(ui.tree.focused(), Some(viewport));
    let mut draw = DrawList::new();
    extract_draw_list(
        &ui.tree,
        ui.root,
        &mut TextLayoutCache::new(),
        1.0,
        &mut draw,
    );
    assert!(draw.commands().iter().any(
        |op| matches!(op, DrawCmd::Sprite { nine_slice: Some(actual), .. } if *actual == insets)
    ));
    assert!(draw.commands().iter().any(|op| matches!(op, DrawCmd::ExternalTexture { uv: actual, bounds: area, .. } if *actual == uv && *area == ui.tree.viewport_content_rect(viewport))));
}

#[test]
fn number_scrubs_with_pointer_lock_and_one_undo_step_then_types_or_cancels() {
    let mut ui = Ui::new();
    let mut store = DataStore::new();
    let path = store.path("gain");
    let number = ui.spawn(
        Primitive::DragNumber(DragNumber {
            value: UiValue::F64(2.0),
            range: NumberRange::Float {
                min: 0.0,
                max: 10.0,
            },
            speed: 0.5,
            path: Some(path),
        }),
        fixed(100.0, 20.0),
    );
    ui.layout();
    assert_eq!(ui.widgets.kind(number), Some(WidgetKind::DragNumber));
    let [x, y] = center(ui.tree.bounds(number).unwrap());
    let forward = |dx| InputEvent::PointerMove {
        id: PointerId::Mouse,
        x: x + dx,
        y,
        delta: [dx, 0.0],
    };
    ui.press([x, y]);
    assert_eq!(ui.send(forward(5.0)).pointer_lock, Some(true));
    let other = ui.send(InputEvent::PointerUp {
        id: PointerId::Mouse,
        x,
        y,
        button: PointerButton::Secondary,
    });
    assert_eq!(other.pointer_lock, None);
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        number
    );
    ui.send(forward(3.0));
    assert_eq!(ui.release([x + 8.0, y]).pointer_lock, Some(false));

    let mut before = None;
    let mut undo = Vec::new();
    let mut live = Vec::new();
    for action in store.drain_actions(&mut ui.tree) {
        let UiAction::SetPath {
            source,
            path: actual,
            value: UiValue::F64(value),
            phase,
            ..
        } = action
        else {
            panic!("unexpected action: {action:?}");
        };
        assert_eq!((source, actual), (number, path));
        match phase {
            EditPhase::Begin => before = Some(value),
            EditPhase::Live => live.push(value),
            EditPhase::Commit => undo.push((before.take().unwrap(), value)),
            EditPhase::Cancel => panic!("unexpected cancel"),
        }
    }
    assert_eq!(live, [4.5, 6.0]);
    assert_eq!(undo, [(2.0, 6.0)]);

    ui.press([x, y]);
    assert_eq!(ui.send(forward(5.0)).pointer_lock, Some(true));
    assert_eq!(ui.key(KeyCode::Escape).pointer_lock, Some(false));
    assert!(ui.release([x, y]).consumed);
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("6".into())));
    let phases: Vec<_> = store
        .drain_actions(&mut ui.tree)
        .iter()
        .map(|action| match action {
            UiAction::SetPath { phase, .. } => *phase,
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(
        phases,
        [EditPhase::Begin, EditPhase::Live, EditPhase::Cancel]
    );

    ui.click(number);
    assert_eq!(ui.tree.selected_range_utf16(number), Some(0..1));
    ui.send(InputEvent::TextCommit("9.25".into()));
    assert!(ui.key(KeyCode::Enter).consumed);
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("9.25".into())));
    let actions = store.drain_actions(&mut ui.tree);
    assert!(matches!(
        actions.first(),
        Some(UiAction::SetPath {
            phase: EditPhase::Begin,
            ..
        })
    ));
    assert!(matches!(
        actions.last(),
        Some(UiAction::SetPath {
            phase: EditPhase::Commit,
            value: UiValue::F64(9.25),
            ..
        })
    ));
}

#[test]
fn dropdown_roves_gamepad_focus_flips_and_returns_focus_to_its_trigger() {
    let mut ui = Ui::new();
    ui.spawn(Primitive::Box, fixed(110.0, 280.0));
    let path = DataStore::new().path("choice");
    let dropdown = ui.spawn(
        Primitive::Dropdown(Dropdown {
            options: vec!["A".into(), "B".into(), "C".into()],
            selected: Some(0),
            path: Some(path),
        }),
        NodeStyle {
            border_width: 2.0,
            ..fixed(110.0, 30.0)
        },
    );
    ui.layout();
    assert_eq!(ui.widgets.kind(dropdown), Some(WidgetKind::Dropdown));
    ui.tree.set_focus(Some(dropdown));
    ui.confirm();
    let menu = ui.widgets.dropdown_layer(dropdown).unwrap();
    ui.layout();
    assert!(ui.tree.layers().contains(menu));
    let popup_rect = ui.tree.visual_bounds(menu).unwrap();
    assert_eq!(
        popup_rect.y + popup_rect.height,
        ui.tree.visual_bounds(dropdown).unwrap().y
    );
    assert_eq!(popup_rect.height, 90.0);
    let options = ui.tree.children(menu).to_vec();
    assert_eq!(ui.tree.focused(), Some(options[0]));
    ui.navigate(NavDirection::Up);
    assert_eq!(ui.tree.focused(), Some(options[2]));
    ui.confirm();
    assert!(!ui.tree.layers().contains(menu));
    assert_eq!(ui.tree.style(menu).unwrap().display, Display::None);
    assert_eq!(ui.tree.focused(), Some(dropdown));
    assert!(
        matches!(ui.tree.pending_actions(), [UiAction::SetPath { source, value, source_kind: ChangeSource::Gamepad, .. }] if *source == dropdown && value.as_str() == Some("C"))
    );
    ui.tree.drain_actions().for_each(drop);
    ui.confirm();
    assert!(ui.press([180.0, 20.0]).consumed);
    assert!(ui.release([180.0, 20.0]).consumed);
    assert!(!ui.tree.layers().contains(menu));
    assert_eq!(ui.tree.style(menu).unwrap().display, Display::None);
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn toggle_tree_view_and_tabs_keep_typed_state_and_node_identity() {
    let mut ui = Ui::new();
    let path = DataStore::new().path("toggle");
    let toggle = ui.spawn(
        Primitive::Toggle {
            checked: false,
            path: Some(path),
        },
        fixed(40.0, 20.0),
    );
    ui.tree.set_focus(Some(toggle));
    ui.confirm();
    assert_eq!(ui.widgets.kind(toggle), Some(WidgetKind::Toggle));
    assert!(ui.tree.pseudo_state(toggle).contains(PseudoState::CHECKED));
    assert!(
        matches!(ui.tree.drain_actions().next(), Some(UiAction::SetPath { source, value: UiValue::Bool(true), .. }) if source == toggle)
    );

    let item = |key: &str, children| TreeItem {
        key: key.into(),
        label: key.into(),
        expanded: false,
        children,
    };
    let outline = ui.spawn(
        Primitive::TreeView(TreeView {
            items: vec![item("A", vec![item("B", vec![])]), item("C", vec![])],
            selection: SelectionMode::Multiple,
            drag_kind: Some(DragKindId(13)),
        }),
        NodeStyle::default(),
    );
    assert_eq!(ui.widgets.kind(outline), Some(WidgetKind::TreeView));
    let [a, b, c] = ["A", "B", "C"].map(|key| ui.widgets.tree_row(outline, key).unwrap());
    let group = ui.tree.parent(a).unwrap();
    let children = ui.tree.children(group)[1];
    ui.layout();
    ui.tree.set_focus(Some(a));
    ui.navigate(NavDirection::Right);
    assert_eq!(ui.tree.style(children).unwrap().display, Display::Flex);
    ui.confirm();
    assert!(ui.widgets.tree_selection(outline).unwrap().contains("A"));
    ui.layout();
    let from = center(ui.tree.bounds(a).unwrap());
    let to = center(ui.tree.bounds(b).unwrap());
    ui.press(from);
    ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        x: to[0],
        y: to[1],
        delta: [to[0] - from[0], to[1] - from[1]],
    });
    assert!(ui.tree.drag_session().is_some());
    assert!(!ui.tree.pseudo_state(b).contains(PseudoState::DRAG_OVER));
    ui.release(to);
    assert!(ui.tree.drain_actions().next().is_none());
    let from = center(ui.tree.bounds(b).unwrap());
    let to = center(ui.tree.bounds(c).unwrap());
    ui.press(from);
    ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        x: to[0],
        y: to[1],
        delta: [to[0] - from[0], to[1] - from[1]],
    });
    assert!(ui.tree.pseudo_state(c).contains(PseudoState::DRAG_OVER));
    ui.release(to);
    assert_eq!(ui.tree.parent(ui.tree.parent(b).unwrap()), Some(children));
    let drop = ui.tree.drain_actions().next().unwrap();
    assert!(
        matches!(drop, UiAction::DragDrop { source: Some(source), target, .. } if source == b && target == c)
    );
    assert!(ui.widgets.apply_tree_drop(&mut ui.tree, &drop));
    assert_eq!(ui.widgets.tree_row(outline, "B"), Some(b));
    assert_eq!(
        ui.tree.parent(ui.tree.parent(b).unwrap()),
        Some(ui.tree.children(ui.tree.parent(c).unwrap())[1])
    );

    let tabs = ui.spawn(
        Primitive::Tabs(Tabs {
            items: [
                KeepLifecycle::Keep,
                KeepLifecycle::Release,
                KeepLifecycle::Destroy,
            ]
            .into_iter()
            .map(|lifecycle| Tab {
                label: format!("{lifecycle:?}").into(),
                lifecycle,
            })
            .collect(),
            selected: 0,
            path: None,
        }),
        NodeStyle::default(),
    );
    assert_eq!(ui.widgets.kind(tabs), Some(WidgetKind::Tabs));
    assert!(ui.widgets.tab_panel(tabs, 2).is_none());
    let first = ui.widgets.tab_panel(tabs, 0).unwrap();
    assert!(
        ui.tree
            .apply_property(first, "display", &UiValue::Str("grid".into()))
    );
    let second = ui.widgets.tab_panel(tabs, 1).unwrap();
    let parked = ui.tree.parent(second).unwrap();
    let strip = ui.tree.children(tabs)[0];
    ui.layout();
    ui.tree.set_focus(Some(ui.tree.children(strip)[0]));
    ui.navigate(NavDirection::Right);
    assert_eq!(ui.widgets.selected_tab(tabs), Some(1));
    assert_eq!(ui.tree.parent(second), Some(tabs));
    assert_eq!(ui.tree.style(first).unwrap().display, Display::None);
    ui.navigate(NavDirection::Right);
    let third = ui.widgets.tab_panel(tabs, 2).unwrap();
    assert_eq!(ui.tree.parent(second), Some(parked));
    let mut store = DataStore::new();
    let label = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(third),
            Primitive::Text("Temporary".into()),
            Default::default(),
        )
        .unwrap();
    let color = store.path("$text.primary");
    store.set(color, UiValue::Color(Color::BLACK));
    ui.widgets.bind_theme(&ui.tree, &mut store, third, None);
    assert!(store.flush(&mut ui.tree).bindings_evaluated > 0);
    assert_eq!(ui.tree.style(label).unwrap().text_color, Color::BLACK);
    ui.navigate(NavDirection::Right);
    assert_eq!(ui.widgets.selected_tab(tabs), Some(0));
    assert_eq!(ui.widgets.tab_panel(tabs, 0), Some(first));
    assert_eq!(ui.tree.style(first).unwrap().display, Display::Grid);
    assert!(ui.tree.kind(third).is_none());
    store.set(color, UiValue::Color(Color::WHITE));
    assert_eq!(store.flush(&mut ui.tree).bindings_evaluated, 0);
    assert_eq!(WidgetKind::ALL.len(), 12);
}

#[test]
fn nested_control_owns_activation_and_scrubbing_until_its_tab_is_suspended() {
    let mut ui = Ui::new();
    let path = DataStore::new().path("count");
    let tabs = ui.spawn(
        Primitive::Tabs(Tabs {
            items: vec![
                Tab {
                    label: "One".into(),
                    lifecycle: KeepLifecycle::Keep,
                },
                Tab {
                    label: "Two".into(),
                    lifecycle: KeepLifecycle::Release,
                },
            ],
            selected: 0,
            path: None,
        }),
        NodeStyle::default(),
    );
    let panel = ui.widgets.tab_panel(tabs, 0).unwrap();
    let outline = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(panel),
            Primitive::TreeView(TreeView {
                items: vec![TreeItem {
                    key: "row".into(),
                    label: "Row".into(),
                    expanded: false,
                    children: vec![],
                }],
                selection: SelectionMode::Single,
                drag_kind: Some(DragKindId(9)),
            }),
            NodeStyle::default(),
        )
        .unwrap();
    let row = ui.widgets.tree_row(outline, "row").unwrap();
    ui.tree.set_click_action(row, ActionId(81));
    let toggle = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(row),
            Primitive::Toggle {
                checked: false,
                path: Some(path),
            },
            fixed(20.0, 20.0),
        )
        .unwrap();
    let original = (1_i64 << 53) + 1;
    let number = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(row),
            Primitive::DragNumber(DragNumber {
                value: UiValue::I64(original),
                range: NumberRange::Integer {
                    min: original,
                    max: original + 3,
                },
                speed: 1.0,
                path: Some(path),
            }),
            fixed(160.0, 20.0),
        )
        .unwrap();
    ui.layout();
    ui.click(toggle);
    assert!(
        matches!(ui.tree.pending_actions(), [UiAction::SetPath { source, value: UiValue::Bool(true), .. }] if *source == toggle)
    );
    ui.tree.drain_actions().for_each(drop);

    let [x, y] = center(ui.tree.bounds(number).unwrap());
    ui.press([x, y]);
    let moved = ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        x: x + 8.0,
        y,
        delta: [8.0, 0.0],
    });
    assert_eq!(moved.pointer_lock, Some(true));
    assert!(ui.tree.drag_session().is_none());
    assert!(ui.widgets.set_value(&mut ui.tree, tabs, UiValue::I64(1)));
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
    let actions: Vec<_> = ui.tree.drain_actions().collect();
    assert_eq!(actions.len(), 3);
    for (action, (expected, value)) in actions.into_iter().zip([
        (EditPhase::Begin, original),
        (EditPhase::Live, original + 3),
        (EditPhase::Cancel, original),
    ]) {
        assert!(
            matches!(action, UiAction::SetPath { source, phase, value: UiValue::I64(actual), .. } if source == number && phase == expected && actual == value)
        );
    }
    assert_eq!(
        ui.tree.kind(number),
        Some(&NodeKind::Text(original.to_string().into()))
    );
    assert!(ui.release([x, y]).consumed);
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn recycling_a_row_aborts_its_number_before_rebinding() {
    use fret_widgets::virtual_list::NodePool;
    let mut ui = Ui::new();
    let mut pool = NodePool::default();
    pool.reconcile(&mut ui.tree, [0], |_, _| {});
    let row = pool.get(&0).unwrap();
    ui.tree.append_child(ui.root, row).unwrap();
    let path = DataStore::new().path("row.value");
    let number = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(row),
            Primitive::DragNumber(DragNumber {
                value: UiValue::F64(2.0),
                range: NumberRange::Float {
                    min: 0.0,
                    max: 10.0,
                },
                speed: 0.5,
                path: Some(path),
            }),
            fixed(100.0, 20.0),
        )
        .unwrap();
    ui.layout();
    let [x, y] = center(ui.tree.bounds(number).unwrap());
    ui.press([x, y]);
    assert_eq!(
        ui.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            x: x + 6.0,
            y,
            delta: [6.0, 0.0]
        })
        .pointer_lock,
        Some(true)
    );
    assert_eq!(ui.tree.drain_actions().count(), 2);
    pool.reconcile(&mut ui.tree, [50], |tree, _| {
        assert!(ui.widgets.set_value(tree, number, UiValue::F64(8.0)));
    });
    assert_eq!(pool.get(&50), Some(row));
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
    assert_ne!(ui.tree.focused(), Some(number));
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("8".into())));
    assert!(matches!(
        ui.tree.drain_actions().next(),
        Some(UiAction::SetPath {
            phase: EditPhase::Cancel,
            value: UiValue::F64(2.0),
            ..
        })
    ));
}

#[test]
fn secondary_press_reverts_drag_number_and_releases_pointer_lock() {
    use fret_core::input::PointerPhase;
    let mut ui = Ui::new();
    let path = fret_core::PathId(7);
    let id = ui.spawn(
        Primitive::DragNumber(DragNumber {
            value: UiValue::F64(10.0),
            range: NumberRange::Float {
                min: 0.0,
                max: 100.0,
            },
            speed: 1.0,
            path: Some(path),
        }),
        fixed(100.0, 28.0),
    );
    ui.layout();
    let point = center(ui.tree.bounds(id).unwrap());
    ui.press(point);
    let mouse = PointerId::Mouse;
    let moved = [point[0] + 5.0, point[1]];
    assert_eq!(
        ui.send(PointerPhase::Move([5.0, 0.0]).at(mouse, moved))
            .pointer_lock,
        Some(true)
    );
    assert_eq!(
        ui.tree.semantic_node(id).unwrap().numeric.unwrap().value,
        15.0
    );
    let canceled = ui.send(PointerPhase::Down(PointerButton::Secondary).at(mouse, moved));
    assert!(canceled.consumed);
    assert_eq!(canceled.pointer_lock, Some(false));
    assert!(ui.tree.pointer_capture(mouse).is_none());
    ui.release(moved);
    assert_eq!(
        ui.tree.semantic_node(id).unwrap().numeric.unwrap().value,
        10.0
    );
    let actions: Vec<_> = ui.tree.drain_actions().collect();
    assert!(matches!(
        actions.as_slice(),
        [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                ..
            },
            UiAction::SetPath {
                phase: EditPhase::Live,
                ..
            },
            UiAction::SetPath {
                phase: EditPhase::Cancel,
                value: UiValue::F64(10.0),
                ..
            }
        ]
    ));
}
