use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent,
    InputResponse, NavDirection, NodeId, NodeKind, NodeStyle, PointerButton, PointerId,
    PseudoState, UiAction, UiTree, UiValue, WriteBinding,
    behaviors::{KeepLifecycle, SelectionMode},
    input::{CueId, CueSpec, CueTrigger, DragKindId, KeyCode, KeyStroke, Modifiers, PhysicalKey},
    layout::{Display, FlexDirection, LayoutPass, Length, Size, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    semantics::{HasPopup, SemanticsActions, SemanticsFlags, SemanticsRole},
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

#[test]
fn theme_defaults_preserve_pending_and_explicit_bindings() {
    use fret_data::expr::CompiledExpr;
    use std::sync::Arc;

    let mut ui = Ui::new();
    let button = ui.spawn(
        Primitive::Button {
            label: "Save".into(),
            action: None,
        },
        NodeStyle::default(),
    );
    let mut store = DataStore::new();
    let explicit = store.path("host.button.fill");
    let alpha = store.path("host.button.opacity");
    let mut paths = fret_widgets::WidgetThemePaths::canonical(&mut store, None);
    let custom_text = store.path("host.button.ink");
    paths.text_primary = Some(custom_text);
    assert!(store.set(explicit, Color::WHITE.into()));
    assert!(store.set(alpha, 0.5.into()));
    assert!(store.set(custom_text, Color::BLACK.into()));
    assert!(store.set(paths.surface_raised.unwrap(), Color::BLACK.into()));
    store.replace_bindings(
        &ui.tree,
        button,
        [
            (
                "background".into(),
                Arc::new(CompiledExpr::Direct(explicit)),
                None,
            ),
            (
                "opacity".into(),
                Arc::new(CompiledExpr::Direct(alpha)),
                None,
            ),
        ],
    );
    ui.widgets.bind_theme(&ui.tree, &mut store, ui.root, paths);
    store.flush(&mut ui.tree);
    let style = ui.tree.style(button).unwrap();
    assert_eq!(
        (style.background, style.opacity, style.text_color),
        (Color::WHITE, 0.5, Color::BLACK)
    );
    assert!(store.set(alpha, 0.75.into()));
    ui.widgets.bind_theme(&ui.tree, &mut store, ui.root, paths);
    assert_eq!(store.flush(&mut ui.tree).bindings_evaluated, 1);
    assert_eq!(ui.tree.style(button).unwrap().opacity, 0.75);
}

#[test]
fn registry_rejects_overlapping_node_keys_from_a_foreign_tree() {
    let mut a = Ui::new();
    let mut b = Ui::new();
    let a_toggle = a.spawn(
        Primitive::Toggle(fret_widgets::Toggle::new(false, None)),
        NodeStyle::default(),
    );
    let b_toggle = b.spawn(
        Primitive::Toggle(fret_widgets::Toggle::new(false, None)),
        NodeStyle::default(),
    );
    assert_eq!(a_toggle, b_toggle);
    assert!(!a.widgets.set_value(&mut b.tree, b_toggle, true.into()));
    assert!(!a.widgets.remove(&mut b.tree, b_toggle));
    assert!(b.tree.kind(b_toggle).is_some());
    assert!(!b.tree.pseudo_state(b_toggle).contains(PseudoState::CHECKED));
    assert_eq!(
        a.widgets.spawn(
            &mut b.tree,
            Some(b.root),
            Primitive::ScrollView,
            NodeStyle::default()
        ),
        Err(fret_core::TreeError::ForeignTree)
    );
}

#[test]
fn widget_dispatch_prunes_external_removals() {
    let mut ui = Ui::new();
    let retired = ui.spawn(Primitive::ScrollView, NodeStyle::default());
    assert!(ui.tree.remove_subtree(retired));
    let live = ui.spawn(Primitive::ScrollView, NodeStyle::default());
    assert_eq!(ui.widgets.kind(retired), Some(WidgetKind::ScrollView));

    let _ = ui.send(InputEvent::WindowFocus(true));

    assert_eq!(ui.widgets.kind(retired), None);
    assert_eq!(ui.widgets.kind(live), Some(WidgetKind::ScrollView));
}

#[test]
fn widget_dispatch_prunes_widgets_and_outline_rows_after_removal_lag() {
    let mut ui = Ui::new();
    let menu = ui.spawn(
        Primitive::Dropdown(Dropdown {
            items: vec![fret_widgets::MenuItem::option("Choice")],
            selected: None,
            path: None,
        }),
        NodeStyle::default(),
    );
    let items = ["retired", "live"].map(|key| TreeItem {
        key: key.into(),
        label: key.into(),
        expanded: false,
        children: vec![],
    });
    let outline = ui.spawn(
        Primitive::TreeView(TreeView::new(items.into(), SelectionMode::Single)),
        NodeStyle::default(),
    );
    let retired = ui.widgets.tree_row(outline, "retired").unwrap();
    let live = ui.widgets.tree_row(outline, "live").unwrap();
    let retired_group = ui.widgets.tree_row_parts(retired).unwrap().group;
    let mut probe = ui.tree.removal_cursor();
    assert!(ui.tree.remove_subtree(menu));
    assert!(ui.tree.remove_subtree(retired_group));
    for _ in 0..8_192 {
        let transient = ui.tree.spawn(NodeKind::Box, NodeStyle::default());
        assert!(ui.tree.remove_subtree(transient));
    }
    assert!(ui.tree.drain_removals(&mut probe).is_err());

    let _ = ui.widgets.dispatch(
        &mut ui.tree,
        ui.root,
        InputEvent::WindowFocus(true),
        fret_core::DispatchOptions {
            drop_allowed: Some(&|_, _, _, _, _| true),
            ..Default::default()
        },
    );

    assert_eq!(ui.widgets.kind(menu), None);
    assert_eq!(ui.widgets.dropdown_layer(menu), None);
    assert_eq!(ui.widgets.kind(outline), Some(WidgetKind::TreeView));
    assert_eq!(ui.widgets.tree_row(outline, "retired"), None);
    assert_eq!(ui.widgets.tree_row_parts(retired), None);
    assert_eq!(ui.widgets.tree_row(outline, "live"), Some(live));
    assert!(ui.widgets.tree_row_parts(live).is_some());
}

impl Ui {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let widgets = Widgets::default();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(240.0, 320.0).with(|style| {
                style.flex_direction = FlexDirection::Column;
            }),
        );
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

    fn node(&mut self, kind: NodeKind, style: NodeStyle) -> NodeId {
        self.tree.spawn_child(self.root, kind, style).unwrap()
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([240.0, 320.0])).with_measure(
                &mut |_, kind, _, _, _| {
                    let units = match kind {
                        NodeKind::Text(text) => text.chars().count(),
                        _ => 0,
                    };
                    Size {
                        width: 8.0 * units as f32,
                        height: 20.0,
                    }
                },
            ),
        );
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch(&mut self.tree, self.root, event, Default::default())
    }

    fn press(&mut self, [x, y]: [f32; 2]) -> InputResponse {
        self.send(InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [x, y],
        })
    }

    fn release(&mut self, [x, y]: [f32; 2]) -> InputResponse {
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [x, y],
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
                seat: fret_core::SeatId::PRIMARY,
                device: ActiveInputDevice::Gamepad
            })
            .consumed
        );
    }

    fn navigate(&mut self, direction: NavDirection) {
        assert!(
            self.send(InputEvent::Navigate {
                seat: fret_core::SeatId::PRIMARY,
                direction,
                device: ActiveInputDevice::Gamepad
            })
            .consumed
        );
    }
}

fn fixed(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

fn center(rect: Rect) -> [f32; 2] {
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

#[test]
fn box_text_sprite_button_input_scroll_and_viewport_use_the_shared_tree() {
    let mut ui = Ui::new();
    ui.tree.set_cue_capacity(128);
    let mut store = DataStore::new();
    let text = ui.node(NodeKind::Text("Label".into()), fixed(80.0, 20.0));
    let insets = NineSliceInsets::all(3.0);
    let sprite = ui.node(
        NodeKind::Sprite {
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
        param: None,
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
        fixed(80.0, 30.0).with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let row = ui
        .tree
        .spawn_child(scroll, NodeKind::Box, fixed(80.0, 90.0))
        .unwrap();
    let uv = UvRect {
        u0: 0.25,
        v0: 0.0,
        u1: 0.75,
        v1: 1.0,
    };
    let viewport = ui.spawn(
        Primitive::Viewport {
            texture: Some(TextureId(12)),
            uv,
            interactive: true,
            content_size: Some([160.0, 80.0]),
        },
        fixed(120.0, 120.0),
    );
    for id in [ui.root, text, sprite] {
        assert_eq!(ui.widgets.kind(id), None);
    }
    for (id, kind) in [
        (button, WidgetKind::Button),
        (input, WidgetKind::TextInput),
        (scroll, WidgetKind::ScrollView),
        (viewport, WidgetKind::Viewport),
    ] {
        assert_eq!(ui.widgets.kind(id), Some(kind));
    }
    let token = store.path_with_origin("$surface.raised", PathOrigin::Token);
    let _ = store.set(token, UiValue::Color(Color::WHITE));
    let paths = fret_widgets::WidgetThemePaths::canonical(&mut store, None);
    ui.widgets.bind_theme(&ui.tree, &mut store, ui.root, paths);
    store.flush(&mut ui.tree);
    assert_eq!(ui.tree.style(button).unwrap().background, Color::WHITE);
    let _ = store.set(token, UiValue::Color(Color::BLACK));
    store.flush(&mut ui.tree);
    assert_eq!(ui.tree.style(button).unwrap().background, Color::BLACK);
    ui.layout();

    ui.click(button);
    assert!(matches!(
        ui.tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            payload: None,
            source,
            action: ActionId(9),
            source_kind: ChangeSource::Mouse,
            ..
        }] if *source == button
    ));
    assert_eq!(
        ui.tree.drain_cues().next().unwrap().trigger,
        CueTrigger::Click
    );
    ui.click(input);
    assert!(ui.tree.is_text_editing(input));
    ui.send(InputEvent::TextCommit("猫".into()));
    assert!(
        matches!(ui.tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Keyboard, channel: None, .. }] if *source == input && *target == path && *value == UiValue::Str("a猫".into()))
    );

    let [x, y] = center(ui.tree.bounds(scroll).unwrap());
    assert!(
        ui.send(InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [0.0, 15.0],
            modifiers: Default::default(),
            point: [x, y]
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
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(draw.commands().iter().any(
        |op| matches!(op, DrawCmd::Sprite { paint: Some(paint), .. } if draw.texture_paint(*paint).and_then(|record| record.nine_slice) == Some(insets))
    ));
    assert!(draw.commands().iter().any(|op| matches!(op, DrawCmd::ExternalTexture { uv: actual, bounds: area, .. } if *actual == uv && *area == ui.tree.viewport_content_rect(viewport).unwrap())));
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
            format: Default::default(),
        }),
        fixed(100.0, 20.0),
    );
    ui.layout();
    assert_eq!(ui.widgets.kind(number), Some(WidgetKind::DragNumber));
    let [x, y] = center(ui.tree.bounds(number).unwrap());
    let forward = |dx| InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [dx, 0.0],
        point: [x + dx, y],
    };
    ui.press([x, y]);
    assert_eq!(ui.send(forward(4.0)).pointer_lock, Some(true));
    let other = ui.send(InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Secondary,
        point: [x, y],
    });
    assert_eq!(other.pointer_lock, None);
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        number
    );
    ui.send(forward(5.0));
    ui.send(forward(3.0));
    assert_eq!(ui.release([x + 8.0, y]).pointer_lock, Some(false));

    let mut before = None;
    let mut undo = Vec::new();
    let mut live = Vec::new();
    for action in store.drain_actions(&mut ui.tree) {
        let UiAction::SetPath {
            source,
            path: actual,
            mode: EditMode::Absolute(UiValue::F64(value)),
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
    assert_eq!(ui.send(forward(4.0)).pointer_lock, Some(true));
    ui.send(forward(5.0));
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
    assert_eq!(
        ui.tree.selected_range_utf16(number),
        Some(fret_core::Utf16Range::new(0, 1))
    );
    ui.send(InputEvent::TextCommit("9.25".into()));
    assert!(ui.key(KeyCode::Enter).consumed);
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("9.25".into())));
    let actions = store.drain_actions(&mut ui.tree);
    assert!(matches!(
        actions.as_slice(),
        [
            UiAction::SetPath {
                phase: EditPhase::Begin,
                mode: EditMode::Absolute(UiValue::F64(6.0)),
                ..
            },
            UiAction::SetPath {
                phase: EditPhase::Live,
                mode: EditMode::Absolute(UiValue::F64(9.25)),
                ..
            },
            UiAction::SetPath {
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(UiValue::F64(9.25)),
                ..
            }
        ]
    ));
}

#[test]
fn textureless_viewport_routes_child_material_and_captures_canvas_drag() {
    use fret_core::input::{PointerCapture, PointerPhase};
    use fret_render::MaterialId;

    let mut ui = Ui::new();
    let canvas = ui.spawn(
        Primitive::Viewport {
            texture: None,
            uv: UvRect::FULL,
            interactive: true,
            content_size: None,
        },
        fixed(120.0, 80.0),
    );
    let material = ui
        .tree
        .spawn_child(canvas, NodeKind::custom(MaterialId(7)), fixed(120.0, 80.0))
        .unwrap();
    ui.layout();
    let bounds = ui.tree.bounds(canvas).unwrap();
    let inside = [bounds.x + 24.0, bounds.y + 32.0];
    let down = ui.press(inside);
    assert_eq!(down.target, Some(material));
    assert_eq!(down.viewport_hit, Some((canvas, [24.0, 32.0])));
    assert_eq!(ui.tree.focused(), Some(canvas));
    let mouse = PointerId::Mouse;
    assert!(ui.tree.pointer_capture(mouse).is_none());
    assert!(!ui.tree.pseudo_state(material).contains(PseudoState::ACTIVE));
    assert!(ui.tree.capture_pointer(PointerCapture {
        id: mouse,
        button: PointerButton::Primary,
        target: canvas,
        pointer_lock: false,
        cancel_on_escape: true
    }));
    let outside = [bounds.x + 172.0, bounds.y + 10.0];
    let moved = ui.send(PointerPhase::Move([148.0, -22.0]).at(mouse, outside));
    assert!(moved.consumed);
    assert_eq!(moved.target, Some(canvas));
    let up = ui.send(PointerPhase::Up(PointerButton::Primary).at(mouse, outside));
    assert!(up.consumed);
    assert_eq!(up.target, Some(canvas));
    assert!(ui.tree.pointer_capture(mouse).is_none());

    let mut draw = DrawList::new();
    extract_draw_list(
        &ui.tree,
        ui.root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(draw.commands().iter().any(|command| matches!(
        command,
        DrawCmd::CustomMaterial {
            material: MaterialId(7),
            ..
        }
    )));
    assert!(
        !draw
            .commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::ExternalTexture { .. }))
    );
}

#[test]
fn mixed_number_scrubs_each_host_baseline_and_types_one_absolute_value() {
    let mut ui = Ui::new();
    let mut store = DataStore::new();
    let path = store.path("selection.roughness");
    let number = ui.spawn(
        Primitive::DragNumber(DragNumber {
            value: UiValue::Null,
            range: NumberRange::Float { min: 0.0, max: 1.0 },
            speed: 0.025,
            path: Some(path),
            format: Default::default(),
        }),
        fixed(100.0, 20.0),
    );
    ui.layout();
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("—".into())));
    assert!(
        ui.tree
            .pseudo_state(number)
            .contains(PseudoState::INDETERMINATE)
    );
    assert!(ui.tree.semantic_node(number).unwrap().numeric.is_none());
    let [x, y] = center(ui.tree.bounds(number).unwrap());
    let mut values = [0.20, 0.60];
    let mut baseline = None;
    let mut undo = Vec::new();
    let mut drain = |tree: &mut UiTree, expected: &[(EditPhase, f64)], result: [f64; 2]| {
        let actions = store.drain_actions(tree);
        assert_eq!(actions.len(), expected.len());
        for (action, &(expected_phase, expected_delta)) in actions.into_iter().zip(expected) {
            let UiAction::SetPath {
                source,
                path: actual,
                mode: EditMode::RelativeDelta(delta),
                phase,
                ..
            } = action
            else {
                panic!("expected a relative edit, got {action:?}");
            };
            assert_eq!((source, actual, phase), (number, path, expected_phase));
            assert!((delta - expected_delta).abs() < 1e-8);
            match phase {
                EditPhase::Begin => baseline = Some(values),
                EditPhase::Live => values = baseline.unwrap().map(|value| value + delta),
                EditPhase::Commit => {
                    let before = baseline.take().unwrap();
                    values = before.map(|value| value + delta);
                    undo.push(before);
                }
                EditPhase::Cancel => values = baseline.take().unwrap(),
            }
        }
        assert!(
            values
                .into_iter()
                .zip(result)
                .all(|(actual, expected)| (actual - expected).abs() < 1e-8)
        );
        assert_eq!(store.get(path), Some(&UiValue::Null));
    };
    let motion = |dx| InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [dx, 0.0],
        point: [x + dx, y],
    };
    for cancel in [true, false] {
        ui.press([x, y]);
        assert_eq!(ui.send(motion(4.0)).pointer_lock, Some(true));
        ui.send(motion(4.0));
        drain(
            &mut ui.tree,
            &[(EditPhase::Begin, 0.0), (EditPhase::Live, 0.10)],
            [0.30, 0.70],
        );
        ui.send(motion(2.0));
        drain(&mut ui.tree, &[(EditPhase::Live, 0.15)], [0.35, 0.75]);
        if cancel {
            assert_eq!(ui.key(KeyCode::Escape).pointer_lock, Some(false));
            drain(&mut ui.tree, &[(EditPhase::Cancel, 0.0)], [0.20, 0.60]);
            ui.release([x, y]);
        } else {
            assert_eq!(ui.release([x, y]).pointer_lock, Some(false));
            drain(&mut ui.tree, &[(EditPhase::Commit, 0.15)], [0.35, 0.75]);
        }
    }
    assert_eq!(undo, [[0.20, 0.60]]);
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("—".into())));

    ui.click(number);
    assert!(ui.send(InputEvent::TextCommit("0.42".into())).consumed);
    let preview = store.drain_actions(&mut ui.tree);
    assert!(matches!(
        preview.as_slice(),
        [
            UiAction::SetPath {
                mode: EditMode::Absolute(UiValue::Null),
                phase: EditPhase::Begin,
                ..
            },
            UiAction::SetPath {
                mode: EditMode::Absolute(UiValue::F64(0.42)),
                phase: EditPhase::Live,
                ..
            },
        ]
    ));
    assert!(ui.key(KeyCode::Enter).consumed);
    let actions = store.drain_actions(&mut ui.tree);
    let [
        UiAction::SetPath {
            mode: EditMode::Absolute(UiValue::F64(value)),
            phase: EditPhase::Commit,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one absolute commit, got {actions:?}");
    };
    values.fill(*value);
    assert_eq!(values, [0.42, 0.42]);
    assert!(
        !ui.tree
            .pseudo_state(number)
            .contains(PseudoState::INDETERMINATE)
    );
}

#[test]
fn numeric_draft_keeps_invalid_text_and_surfaces_the_latest_host_update() {
    let mut ui = Ui::new();
    let mut store = DataStore::new();
    let path = store.key::<f64>("roughness");
    assert!(store.set_typed(path, 0.2));
    let number = ui.spawn(
        Primitive::DragNumber(DragNumber {
            value: UiValue::F64(0.2),
            range: NumberRange::Float { min: 0.0, max: 1.0 },
            speed: 0.025,
            path: Some(path.id()),
            format: Default::default(),
        }),
        fixed(100.0, 20.0),
    );
    let feedback = ui.node(NodeKind::Text("".into()), fixed(200.0, 20.0));
    assert!(
        ui.widgets
            .set_number_feedback_label(&mut ui.tree, number, feedback)
    );
    ui.layout();
    ui.click(number);
    assert!(ui.send(InputEvent::TextCommit("12..5".into())).consumed);
    assert!(ui.key(KeyCode::Enter).consumed);
    assert!(ui.tree.is_text_editing(number));
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("12..5".into())));
    assert!(
        ui.tree
            .pseudo_state(number)
            .contains(PseudoState::INVALID | PseudoState::FOCUSED)
    );
    assert_eq!(
        ui.tree.kind(feedback),
        Some(&NodeKind::Text("Enter a valid number.".into()))
    );
    assert!(store.drain_actions(&mut ui.tree).is_empty());

    assert!(ui.tree.set_text_selection_utf16(number, [0, 5]));
    assert!(ui.send(InputEvent::TextCommit("1.20".into())).consumed);
    assert_eq!(
        ui.tree.kind(feedback),
        Some(&NodeKind::Text("Maximum is 1.".into()))
    );
    for external in [0.6, 0.8] {
        assert!(store.set_typed(path, external));
        assert!(
            ui.widgets
                .set_value(&mut ui.tree, number, UiValue::F64(external))
        );
    }
    let semantics = ui.tree.semantic_node(number).unwrap();
    assert!(
        semantics
            .description
            .unwrap()
            .contains("Value changed externally")
    );
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("1.20".into())));
    assert!(ui.key(KeyCode::Escape).consumed);
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("0.8".into())));
    assert_eq!(ui.tree.kind(feedback), Some(&NodeKind::Text("".into())));
    assert!(!ui.tree.pseudo_state(number).contains(PseudoState::INVALID));
    assert!(store.drain_actions(&mut ui.tree).is_empty());
    assert_eq!(store.get_typed(path), Some(0.8));
}

#[test]
fn removing_an_unfocused_number_draft_clears_its_external_feedback_label() {
    let mut ui = Ui::new();
    let number = ui.spawn(
        Primitive::DragNumber(DragNumber {
            value: UiValue::F64(0.2),
            range: NumberRange::Float { min: 0.0, max: 1.0 },
            speed: 0.025,
            path: None,
            format: Default::default(),
        }),
        fixed(100.0, 20.0),
    );
    let feedback = ui.node(NodeKind::Text("".into()), fixed(200.0, 20.0));
    assert!(
        ui.widgets
            .set_number_feedback_label(&mut ui.tree, number, feedback)
    );
    ui.layout();
    ui.click(number);
    assert!(ui.send(InputEvent::TextCommit("12..5".into())).consumed);
    ui.click(feedback);
    assert_eq!(ui.tree.focused(), None);
    assert_eq!(
        ui.tree.kind(feedback),
        Some(&NodeKind::Text("Enter a valid number.".into()))
    );
    assert!(ui.tree.remove_subtree(number));
    ui.widgets.prune(&mut ui.tree);
    assert_eq!(ui.tree.kind(feedback), Some(&NodeKind::Text("".into())));
}

#[test]
fn compatible_reload_preserves_a_conflicted_number_draft_until_explicit_commit() {
    use fret_data::{
        blueprint::parse_blueprint,
        patch::{mount_blueprint, patch_blueprint},
    };

    let mut ui = Ui::new();
    let mut store = DataStore::new();
    let path = store.path("selection.roughness");
    let source = |width| {
        parse_blueprint(&format!(
            "template Main {{ host_slot id=tools width={width} height=28; }}"
        ))
        .unwrap()
    };
    let mut mount = mount_blueprint(&mut ui.tree, &mut store, source(100), "Main", None).unwrap();
    ui.tree.append_child(ui.root, mount.root()).unwrap();
    let slot = mount.host_slot("tools").unwrap();
    let number = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(slot),
            Primitive::DragNumber(DragNumber {
                value: UiValue::Null,
                range: NumberRange::Float { min: 0.0, max: 1.0 },
                speed: 0.025,
                path: Some(path),
                format: Default::default(),
            }),
            fixed(100.0, 20.0),
        )
        .unwrap();
    let peer = ui.spawn(
        Primitive::Button {
            label: "Peer".into(),
            action: None,
        },
        fixed(80.0, 24.0),
    );
    ui.layout();
    ui.click(number);
    assert!(ui.send(InputEvent::TextCommit("0.42".into())).consumed);
    assert_eq!(store.drain_actions(&mut ui.tree).len(), 2);
    assert!(ui.widgets.set_value(&mut ui.tree, number, UiValue::Null));
    assert!(
        ui.tree
            .semantic_node(number)
            .unwrap()
            .description
            .unwrap()
            .contains("Value changed externally")
    );

    patch_blueprint(&mut ui.tree, &mut store, &mut mount, source(120)).unwrap();
    assert_eq!(mount.host_slot("tools"), Some(slot));
    assert_eq!(ui.tree.focused(), Some(number));
    assert_eq!(ui.tree.text_edit(number).unwrap().draft(), "0.42");
    ui.layout();
    ui.click(peer);
    assert!(ui.tree.pending_actions().is_empty());
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("0.42".into())));
    ui.click(number);
    assert!(ui.key(KeyCode::Enter).consumed);
    assert!(matches!(
        store.drain_actions(&mut ui.tree).as_slice(),
        [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(UiValue::F64(0.42)), phase: EditPhase::Commit, .. }]
            if *source == number && *target == path
    ));
    assert!(ui.tree.semantic_node(number).unwrap().description.is_none());
}

#[test]
fn hardware_escape_cancels_typed_drag_number() {
    let mut ui = Ui::new();
    let path = DataStore::new().path("gain");
    let number = ui.spawn(
        Primitive::DragNumber(DragNumber {
            value: UiValue::F64(2.0),
            range: NumberRange::Float {
                min: 0.0,
                max: 10.0,
            },
            speed: 0.5,
            path: Some(path),
            format: Default::default(),
        }),
        fixed(100.0, 20.0),
    );
    ui.layout();
    ui.click(number);
    assert!(ui.send(InputEvent::TextCommit("9.25".into())).consumed);
    assert!(
        ui.send(InputEvent::KeyDown {
            stroke: KeyStroke {
                key: KeyCode::Escape,
                modifiers: Modifiers::default(),
                physical_key: Some(PhysicalKey(0x29)),
            },
            repeat: false,
        })
        .consumed
    );

    assert!(matches!(
        ui.tree.pending_actions(),
        [
            UiAction::SetPath {
                mode: EditMode::Absolute(UiValue::F64(2.0)),
                phase: EditPhase::Begin,
                ..
            },
            UiAction::SetPath {
                mode: EditMode::Absolute(UiValue::F64(9.25)),
                phase: EditPhase::Live,
                ..
            },
            UiAction::SetPath {
                mode: EditMode::Absolute(UiValue::F64(2.0)),
                phase: EditPhase::Cancel,
                ..
            },
        ]
    ));
    assert!(!ui.tree.is_text_editing(number));
    assert_eq!(ui.tree.kind(number), Some(&NodeKind::Text("2".into())));
}

#[test]
fn dropdown_exposes_collection_size_and_tracks_focus_separately_from_selection() {
    let mut ui = Ui::new();
    let dropdown = ui.spawn(
        Primitive::Dropdown(Dropdown {
            items: vec![
                fret_widgets::MenuItem::option("A"),
                fret_widgets::MenuItem::option("B"),
                fret_widgets::MenuItem::option("C"),
            ],
            selected: Some("B".into()),
            path: None,
        }),
        fixed(100.0, 24.0),
    );
    let list = ui.widgets.dropdown_layer(dropdown).unwrap();
    let state = |tree: &UiTree| tree.semantic_node(dropdown).unwrap();
    let closed = state(&ui.tree);
    assert_eq!(closed.role, SemanticsRole::ComboBox);
    assert_eq!(closed.has_popup, Some(HasPopup::ListBox));
    assert_eq!(closed.controls, [list]);
    assert!(closed.actions.contains(SemanticsActions::ACTIVATE));
    assert!(!closed.flags.contains(SemanticsFlags::EXPANDED));
    assert_eq!(closed.active_descendant, None);

    ui.layout();
    assert!(ui.tree.set_focus_in(ui.root, dropdown));
    assert!(ui.key(KeyCode::Enter).consumed);
    ui.layout();
    let list_state = ui.tree.semantic_node(list).unwrap();
    assert_eq!(list_state.role, SemanticsRole::ListBox);
    assert!(!list_state.flags.contains(SemanticsFlags::HIDDEN));
    assert_eq!(list_state.size_of_set, Some(3));
    let options = ui.tree.children(list).to_vec();
    for (index, &option) in options.iter().enumerate() {
        let item = ui.tree.semantic_node(option).unwrap();
        assert_eq!(item.role, SemanticsRole::Option);
        assert_eq!(item.position_in_set, Some(index + 1));
        assert_eq!(item.size_of_set, Some(3));
        assert_eq!(item.flags.contains(SemanticsFlags::SELECTED), index == 1);
    }
    let opened = state(&ui.tree);
    assert!(opened.flags.contains(SemanticsFlags::EXPANDED));
    assert_eq!(opened.active_descendant, Some(options[1]));
    assert_eq!(ui.tree.focused(), Some(options[1]));

    let mut a11y = ui.tree.subscribe_a11y();
    assert!(ui.key(KeyCode::Arrow(NavDirection::Down)).consumed);
    let moved = state(&ui.tree);
    assert_eq!(moved.active_descendant, Some(options[2]));
    assert_eq!(moved.value.as_deref(), Some("B"));
    assert!(a11y.pull(&ui.tree).unwrap().any(|(id, _)| id == dropdown));

    assert!(ui.tree.set_focus_in(ui.root, options[0]));
    ui.widgets.prune(&mut ui.tree);
    assert_eq!(state(&ui.tree).active_descendant, Some(options[0]));
    assert!(ui.widgets.set_value(&mut ui.tree, dropdown, "C".into()));
    assert_eq!(state(&ui.tree).value.as_deref(), Some("C"));
    assert_eq!(state(&ui.tree).active_descendant, Some(options[0]));

    assert!(ui.key(KeyCode::Enter).consumed);
    let selected = state(&ui.tree);
    assert_eq!(selected.value.as_deref(), Some("A"));
    assert_eq!(selected.active_descendant, None);
    assert!(!selected.flags.contains(SemanticsFlags::EXPANDED));
    assert_eq!(ui.tree.focused(), Some(dropdown));

    assert!(ui.key(KeyCode::Enter).consumed);
    assert!(ui.key(KeyCode::Escape).consumed);
    assert_eq!(state(&ui.tree).active_descendant, None);
    assert!(!state(&ui.tree).flags.contains(SemanticsFlags::EXPANDED));

    assert!(ui.key(KeyCode::Enter).consumed);
    assert!(ui.tree.close_layer(list));
    ui.widgets.prune(&mut ui.tree);
    assert_eq!(state(&ui.tree).active_descendant, None);
    assert!(!state(&ui.tree).flags.contains(SemanticsFlags::EXPANDED));
}

#[test]
fn dropdown_roves_gamepad_focus_flips_and_returns_focus_to_its_trigger() {
    let mut ui = Ui::new();
    ui.node(NodeKind::Box, fixed(110.0, 280.0));
    let path = DataStore::new().path("choice");
    let dropdown = ui.spawn(
        Primitive::Dropdown(Dropdown {
            items: vec![
                fret_widgets::MenuItem::option("A"),
                fret_widgets::MenuItem::option("B"),
                fret_widgets::MenuItem::option("C"),
            ],
            selected: Some("A".into()),
            path: Some(path),
        }),
        fixed(110.0, 30.0).with(|style| {
            style.border_width = 2.0;
        }),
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
        matches!(ui.tree.pending_actions(), [UiAction::SetPath { source, mode: EditMode::Absolute(value), source_kind: ChangeSource::Gamepad, .. }] if *source == dropdown && value.as_str() == Some("C"))
    );
    ui.tree.drain_actions().for_each(drop);
    ui.confirm();
    assert!(ui.press([180.0, 20.0]).consumed);
    assert!(ui.release([180.0, 20.0]).consumed);
    assert!(!ui.tree.layers().contains(menu));
    assert_eq!(ui.tree.style(menu).unwrap().display, Display::None);
    assert!(ui.tree.pending_actions().is_empty());
    let semantic = ui.tree.semantic_node(dropdown).unwrap();
    assert_eq!(semantic.active_descendant, None);
    assert!(!semantic.flags.contains(SemanticsFlags::EXPANDED));
}

#[test]
fn second_seat_selects_dropdown_and_receives_open_close_and_value_cues() {
    use fret_core::{HapticKind, SeatId};

    let mut ui = Ui::new();
    ui.tree.set_cue_capacity(128);
    let primary = ui.spawn(
        Primitive::Button {
            label: "Player one".into(),
            action: Some(ActionId(13)),
        },
        fixed(100.0, 25.0),
    );
    let dropdown = ui.spawn(
        Primitive::Dropdown(Dropdown {
            items: vec![
                fret_widgets::MenuItem::option("A"),
                fret_widgets::MenuItem::option("B"),
            ],
            selected: Some("A".into()),
            path: None,
        }),
        fixed(100.0, 25.0),
    );
    ui.layout();
    let menu = ui.widgets.dropdown_layer(dropdown).unwrap();
    let options = ui.tree.children(menu).to_vec();
    let player_two = SeatId(1);
    assert!(ui.tree.set_focus_in(ui.root, primary));
    assert!(ui.tree.set_focus_for_seat(ui.root, player_two, dropdown));
    for trigger in [CueTrigger::Open, CueTrigger::Close, CueTrigger::ValueChange] {
        ui.tree.set_cue(
            dropdown,
            trigger,
            Some(CueSpec {
                cue: CueId("controls/menu".into()),
                haptic: HapticKind::Light,
                param: None,
            }),
        );
    }
    let confirm = || InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat: player_two,
    };
    assert!(ui.send(confirm()).consumed);
    assert!(ui.tree.layers().contains(menu));
    assert_eq!(ui.tree.focused_for_seat(player_two), Some(options[0]));
    assert_eq!(
        ui.tree.semantic_node(dropdown).unwrap().active_descendant,
        ui.tree.focused().filter(|id| options.contains(id))
    );
    assert_eq!(ui.tree.active_input_device(), ActiveInputDevice::Mouse);
    ui.layout();
    assert_eq!(
        ui.send(InputEvent::Navigate {
            direction: NavDirection::Down,
            device: ActiveInputDevice::Gamepad,
            seat: player_two
        })
        .target,
        Some(options[1])
    );
    assert!(ui.send(confirm()).consumed);
    assert!(!ui.tree.layers().contains(menu));
    assert_eq!(ui.tree.focused(), Some(primary));
    assert_eq!(ui.tree.focused_for_seat(player_two), Some(dropdown));
    assert_eq!(
        ui.tree.semantic_node(dropdown).unwrap().value.as_deref(),
        Some("B")
    );
    let cues = ui.tree.drain_cues().collect::<Vec<_>>();
    assert_eq!(
        cues.iter()
            .map(|cue| (cue.source, cue.trigger, cue.seat))
            .collect::<Vec<_>>(),
        [
            (dropdown, CueTrigger::Open, player_two),
            (dropdown, CueTrigger::Close, player_two),
            (dropdown, CueTrigger::ValueChange, player_two),
        ]
    );
}

#[test]
fn toggle_tree_view_and_tabs_keep_typed_state_and_node_identity() {
    let mut ui = Ui::new();
    let path = DataStore::new().path("toggle");
    let toggle = ui.spawn(
        Primitive::Toggle(
            fret_widgets::Toggle::new(false, Some(path)).with_indicators("yes", "no"),
        ),
        fixed(40.0, 20.0),
    );
    assert_eq!(ui.tree.kind(toggle), Some(&NodeKind::Text("no".into())));
    ui.tree.set_focus(Some(toggle));
    ui.confirm();
    assert_eq!(ui.widgets.kind(toggle), Some(WidgetKind::Toggle));
    assert_eq!(ui.tree.kind(toggle), Some(&NodeKind::Text("yes".into())));
    assert!(ui.tree.pseudo_state(toggle).contains(PseudoState::CHECKED));
    assert!(
        matches!(ui.tree.drain_actions().next(), Some(UiAction::SetPath { source, mode: EditMode::Absolute(UiValue::Bool(true)), .. }) if source == toggle)
    );

    let item = |key: &str, children| TreeItem {
        key: key.into(),
        label: key.into(),
        expanded: false,
        children,
    };
    let outline = ui.spawn(
        Primitive::TreeView(
            TreeView::new(
                vec![item("A", vec![item("B", vec![])]), item("C", vec![])],
                SelectionMode::Multiple,
            )
            .with_drag_kind(DragKindId(13))
            .with_indicators("−", "+"),
        ),
        NodeStyle::default(),
    );
    assert_eq!(ui.widgets.kind(outline), Some(WidgetKind::TreeView));
    let [a, b, c] = ["A", "B", "C"].map(|key| ui.widgets.tree_row(outline, key).unwrap());
    let fret_widgets::TreeRowParts {
        fold: Some(fold),
        label: Some(label),
        children: Some(children),
        ..
    } = ui.widgets.tree_row_parts(a).unwrap()
    else {
        panic!("Rust tree rows have label, children, and fold parts");
    };
    assert_eq!(ui.tree.kind(fold), Some(&NodeKind::Text("+".into())));
    assert_eq!(ui.tree.kind(label), Some(&NodeKind::Text("A".into())));
    assert!(!ui.widgets.is_tree_row_expanded(&ui.tree, a));
    ui.layout();
    ui.tree.set_focus(Some(a));
    ui.navigate(NavDirection::Right);
    assert!(ui.widgets.is_tree_row_expanded(&ui.tree, a));
    assert_eq!(ui.tree.kind(fold), Some(&NodeKind::Text("−".into())));
    assert_eq!(ui.tree.style(children).unwrap().display, Display::Flex);
    ui.confirm();
    assert!(ui.widgets.tree_selection(outline).unwrap().contains("A"));
    ui.layout();
    let from = center(ui.tree.bounds(a).unwrap());
    let to = center(ui.tree.bounds(b).unwrap());
    ui.press(from);
    ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [to[0] - from[0], to[1] - from[1]],
        point: [to[0], to[1]],
    });
    assert!(ui.tree.drag_session().is_some());
    assert!(!ui.tree.pseudo_state(b).contains(PseudoState::DRAG_OVER));
    ui.release(to);
    assert!(matches!(
        ui.tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::DragCancel { source, .. }] if *source == a
    ));
    let from = center(ui.tree.bounds(b).unwrap());
    let to = center(ui.tree.bounds(c).unwrap());
    ui.press(from);
    ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [to[0] - from[0], to[1] - from[1]],
        point: [to[0], to[1]],
    });
    assert!(ui.tree.pseudo_state(c).contains(PseudoState::DRAG_OVER));
    ui.release(to);
    assert_eq!(ui.tree.parent(ui.tree.parent(b).unwrap()), Some(children));
    let [drop, terminal]: [_; 2] = ui
        .tree
        .drain_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(
        matches!(drop, UiAction::DragDrop { source: Some(source), target, .. } if source == b && target == c)
    );
    assert!(matches!(terminal, UiAction::DragEnd { source, .. } if source == b));
    assert!(ui.widgets.apply_tree_drop(&mut ui.tree, &drop));
    assert_eq!(ui.widgets.tree_row(outline, "B"), Some(b));
    assert_eq!(
        ui.tree.parent(ui.tree.parent(b).unwrap()),
        ui.widgets.tree_row_parts(c).unwrap().children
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
                key: format!("{lifecycle:?}").into(),
                label: format!("{lifecycle:?}").into(),
                lifecycle,
                closable: false,
            })
            .collect(),
            ..Tabs::default()
        }),
        NodeStyle::default(),
    );
    assert_eq!(ui.widgets.kind(tabs), Some(WidgetKind::Tabs));
    assert!(ui.widgets.tab_panel(tabs, "Destroy").is_none());
    let first = ui.widgets.tab_panel(tabs, "Keep").unwrap();
    assert!(
        ui.tree
            .node_mut(first)
            .is_ok_and(|mut node| node.apply_property("display", &UiValue::Str("grid".into())))
    );
    let second = ui.widgets.tab_panel(tabs, "Release").unwrap();
    let parked = ui.tree.parent(second).unwrap();
    let strip = ui.tree.children(tabs)[0];
    ui.layout();
    ui.tree.set_focus(Some(ui.tree.children(strip)[0]));
    ui.navigate(NavDirection::Right);
    assert_eq!(ui.widgets.selected_tab(tabs), Some("Release"));
    assert_eq!(ui.tree.parent(second), Some(tabs));
    assert_eq!(ui.tree.style(first).unwrap().display, Display::None);
    ui.navigate(NavDirection::Right);
    let third = ui.widgets.tab_panel(tabs, "Destroy").unwrap();
    assert_eq!(ui.tree.parent(second), Some(parked));
    let mut store = DataStore::new();
    let label = ui
        .tree
        .spawn_child(
            third,
            NodeKind::Text("Temporary".into()),
            Default::default(),
        )
        .unwrap();
    let color = store.path("$text.primary");
    let _ = store.set(color, UiValue::Color(Color::BLACK));
    let paths = fret_widgets::WidgetThemePaths::canonical(&mut store, None);
    ui.widgets.bind_theme(&ui.tree, &mut store, third, paths);
    assert!(store.flush(&mut ui.tree).bindings_evaluated > 0);
    assert_eq!(ui.tree.style(label).unwrap().text_color, Color::BLACK);
    ui.navigate(NavDirection::Right);
    assert_eq!(ui.widgets.selected_tab(tabs), Some("Keep"));
    assert_eq!(ui.widgets.tab_panel(tabs, "Keep"), Some(first));
    assert_eq!(ui.tree.style(first).unwrap().display, Display::Grid);
    assert!(ui.tree.kind(third).is_none());
    let _ = store.set(color, UiValue::Color(Color::WHITE));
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
                    key: "one".into(),
                    label: "One".into(),
                    lifecycle: KeepLifecycle::Keep,
                    closable: false,
                },
                Tab {
                    key: "two".into(),
                    label: "Two".into(),
                    lifecycle: KeepLifecycle::Release,
                    closable: false,
                },
            ],
            ..Tabs::default()
        }),
        NodeStyle::default(),
    );
    let panel = ui.widgets.tab_panel(tabs, "one").unwrap();
    let outline = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(panel),
            Primitive::TreeView(
                TreeView::new(
                    vec![TreeItem {
                        key: "row".into(),
                        label: "Row".into(),
                        expanded: false,
                        children: vec![],
                    }],
                    SelectionMode::Single,
                )
                .with_drag_kind(DragKindId(9)),
            ),
            NodeStyle::default(),
        )
        .unwrap();
    let row = ui.widgets.tree_row(outline, "row").unwrap();
    ui.tree.set_click_action(row, Some(ActionId(81)));
    let toggle = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(row),
            Primitive::Toggle(fret_widgets::Toggle::new(false, Some(path))),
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
                format: Default::default(),
            }),
            fixed(160.0, 20.0),
        )
        .unwrap();
    ui.layout();
    ui.click(toggle);
    assert!(
        matches!(ui.tree.pending_actions(), [UiAction::SetPath { source, mode: EditMode::Absolute(UiValue::Bool(true)), .. }] if *source == toggle)
    );
    ui.tree.drain_actions().for_each(drop);

    let [x, y] = center(ui.tree.bounds(number).unwrap());
    ui.press([x, y]);
    let moved = ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [8.0, 0.0],
        point: [x + 8.0, y],
    });
    assert_eq!(moved.pointer_lock, Some(true));
    assert!(ui.tree.drag_session().is_none());
    ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [3.0, 0.0],
        point: [x + 8.0, y],
    });
    assert!(
        ui.widgets
            .set_value(&mut ui.tree, tabs, UiValue::Str("two".into()))
    );
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
    let actions: Vec<_> = ui.tree.drain_actions().collect();
    assert_eq!(actions.len(), 3);
    for (action, (expected, value)) in actions.into_iter().zip([
        (EditPhase::Begin, original),
        (EditPhase::Live, original + 3),
        (EditPhase::Cancel, original),
    ]) {
        assert!(
            matches!(action, UiAction::SetPath { source, phase, mode: EditMode::Absolute(UiValue::I64(actual)), .. } if source == number && phase == expected && actual == value)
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
                format: Default::default(),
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
            delta: [4.0, 0.0],
            point: [x + 4.0, y]
        })
        .pointer_lock,
        Some(true)
    );
    ui.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [6.0, 0.0],
        point: [x + 6.0, y],
    });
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
            mode: EditMode::Absolute(UiValue::F64(2.0)),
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
            format: Default::default(),
        }),
        fixed(100.0, 28.0),
    );
    ui.layout();
    let point = center(ui.tree.bounds(id).unwrap());
    ui.press(point);
    let mouse = PointerId::Mouse;
    let moved = [point[0] + 4.0, point[1]];
    assert_eq!(
        ui.send(PointerPhase::Move([4.0, 0.0]).at(mouse, moved))
            .pointer_lock,
        Some(true)
    );
    ui.send(PointerPhase::Move([5.0, 0.0]).at(mouse, moved));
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
                mode: EditMode::Absolute(UiValue::F64(10.0)),
                ..
            }
        ]
    ));
}
