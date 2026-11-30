use fret_core::{
    ActionId, ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, KeyBinding, KeyChord,
    KeyCode, KeyStroke, NavDirection, NodeId, NodeKind, NodeStyle, PathId, PointerButton,
    PointerId, PseudoState, Transform2d, UiAction, UiTree, UiValue,
    layout::{FlexDirection, Length, Overflow, Size, ViewportMetrics, layout_tree},
    semantics::{Orientation, SemanticActionRequest, SemanticsActions as A, SemanticsRole},
};
use fret_render::Color;
use fret_widgets::primitives::{Primitive, ScrollBar, Slider, SplitPane, Widgets};

struct Ui {
    tree: UiTree,
    widgets: Widgets,
    root: NodeId,
}

impl Ui {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            sized(320.0, 480.0).with(|style| style.flex_direction = FlexDirection::Column),
        );
        Self {
            tree,
            root,
            widgets: Widgets::default(),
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
            ViewportMetrics::new((320.0, 480.0)),
            |_, _, _, _, _| Size::ZERO,
        );
        self.widgets.sync_layout(&mut self.tree);
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch_input(&mut self.tree, self.root, event)
    }

    fn press(&mut self, x: f32, y: f32) -> InputResponse {
        self.send(InputEvent::PointerDown {
            id: PointerId::Mouse,
            x,
            y,
            button: PointerButton::Primary,
        })
    }

    fn release(&mut self, x: f32, y: f32) -> InputResponse {
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            x,
            y,
            button: PointerButton::Primary,
        })
    }

    fn move_to(&mut self, x: f32, y: f32) -> InputResponse {
        self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            x,
            y,
            delta: [0.0; 2],
        })
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Default::default()),
            repeat: false,
        })
    }

    fn semantic(&mut self, id: NodeId, action: A, value: f64) -> bool {
        self.widgets.run_semantic_action(
            &mut self.tree,
            self.root,
            SemanticActionRequest {
                target: id,
                action,
                numeric: Some(value),
            },
        )
    }

    fn numeric(&self, id: NodeId) -> f64 {
        self.tree.semantic_node(id).unwrap().numeric.unwrap().value
    }

    fn edits(&mut self, id: NodeId, path: PathId) -> Vec<(EditPhase, f64, ChangeSource)> {
        self.tree
            .drain_actions()
            .map(|action| match action {
                UiAction::SetPath {
                    source,
                    path: actual_path,
                    mode: EditMode::Absolute(UiValue::F64(value)),
                    phase,
                    source_kind,
                } => {
                    assert_eq!((source, actual_path), (id, path));
                    (phase, value, source_kind)
                }
                other => panic!("unexpected action {other:?}"),
            })
            .collect()
    }
}

fn sized(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

#[test]
fn slider_jumps_tracks_drag_outside_and_publishes_one_edit_transaction() {
    let mut ui = Ui::new();
    let path = PathId(1);
    let mut config = Slider::new(20.0, 0.0, 100.0);
    config.path = Some(path);
    config.thumb_style.background = Color::WHITE;
    let id = ui.spawn(Primitive::Slider(Box::new(config)), sized(116.0, 24.0));
    ui.layout();
    let track = ui.tree.children(id)[0];
    let thumb = ui.tree.children(track)[0];
    assert_eq!(ui.tree.style(thumb).unwrap().background, Color::WHITE);
    assert_eq!(ui.tree.bounds(thumb).unwrap().x, 20.0);

    assert!(ui.press(83.0, 12.0).consumed);
    let capture = ui.tree.pointer_capture(PointerId::Mouse).unwrap();
    assert_eq!(capture.target, id);
    assert!(!capture.pointer_lock);
    assert_eq!(ui.numeric(id), 75.0);
    assert_eq!(ui.tree.bounds(thumb).unwrap().x, 75.0);
    assert!(ui.move_to(350.0, 12.0).consumed);
    assert!(ui.release(350.0, 12.0).consumed);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.tree.focused(), Some(id));
    assert_eq!(ui.numeric(id), 100.0);
    assert_eq!(
        ui.edits(id, path),
        [
            (EditPhase::Begin, 20.0, ChangeSource::Mouse),
            (EditPhase::Live, 75.0, ChangeSource::Mouse),
            (EditPhase::Live, 100.0, ChangeSource::Mouse),
            (EditPhase::Commit, 100.0, ChangeSource::Mouse),
        ]
    );

    assert!(ui.semantic(id, A::SET_VALUE, 42.25));
    assert_eq!(ui.tree.bounds(thumb).unwrap().x, 42.25);
    assert_eq!(
        ui.edits(id, path),
        [(EditPhase::Commit, 42.25, ChangeSource::Programmatic)]
    );
    assert!(ui.press(49.25, 12.0).consumed);
    assert!(ui.move_to(65.0, 12.0).consumed);
    assert_eq!(ui.numeric(id), 58.0);
    let _ = ui.send(InputEvent::WindowFocus(false));
    ui.widgets.prune(&mut ui.tree);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.numeric(id), 42.25);
    assert_eq!(
        ui.edits(id, path).last(),
        Some(&(EditPhase::Cancel, 42.25, ChangeSource::Mouse))
    );
}

#[test]
fn detaching_a_slider_thumb_rolls_back_the_edit_and_clears_both_active_states() {
    let mut ui = Ui::new();
    let path = PathId(4);
    let mut config = Slider::new(20.0, 0.0, 100.0);
    config.path = Some(path);
    let id = ui.spawn(Primitive::Slider(Box::new(config)), sized(116.0, 24.0));
    ui.layout();
    let track = ui.tree.children(id)[0];
    let thumb = ui.tree.children(track)[0];

    assert!(ui.press(83.0, 12.0).consumed);
    assert_eq!(ui.numeric(id), 75.0);
    assert!(ui.tree.pseudo_state(thumb).contains(PseudoState::ACTIVE));
    let detached_bounds = ui.tree.bounds(thumb);
    ui.tree.detach_subtree(thumb).unwrap();
    let _ = ui.release(83.0, 12.0);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    for node in [id, thumb] {
        assert!(!ui.tree.pseudo_state(node).contains(PseudoState::ACTIVE));
    }
    let semantics = ui.tree.semantic_node(id).unwrap();
    assert_eq!(semantics.numeric.unwrap().value, 20.0);
    assert!(!semantics.actions.contains(A::SET_VALUE));
    assert_eq!(ui.tree.bounds(thumb), detached_bounds);
    assert_eq!(
        ui.edits(id, path),
        [
            (EditPhase::Begin, 20.0, ChangeSource::Mouse),
            (EditPhase::Live, 75.0, ChangeSource::Mouse),
            (EditPhase::Cancel, 20.0, ChangeSource::Mouse),
        ]
    );

    ui.tree.append_child(track, thumb).unwrap();
    ui.layout();
    assert_eq!(ui.tree.bounds(thumb).unwrap().x, 20.0);
    assert!(
        ui.tree
            .semantic_node(id)
            .unwrap()
            .actions
            .contains(A::SET_VALUE)
    );
}

#[test]
fn vertical_slider_keyboard_precedes_spatial_focus_and_respects_the_keymap() {
    use KeyCode::{Arrow, End, Home, PageDown, PageUp};
    use NavDirection::{Down, Left, Right, Up};

    let mut ui = Ui::new();
    let mut config = Slider::new(40.0, 0.0, 100.0);
    config.orientation = Orientation::Vertical;
    config.step = 2.0;
    let id = ui.spawn(Primitive::Slider(Box::new(config)), sized(24.0, 116.0));
    let sibling = ui
        .tree
        .spawn_child(
            ui.root,
            NodeKind::Box,
            sized(24.0, 36.0).with(|style| style.focusable = true),
        )
        .unwrap();
    ui.layout();
    let thumb = ui.tree.children(ui.tree.children(id)[0])[0];
    let semantics = ui.tree.semantic_node(id).unwrap();
    assert_eq!(
        (semantics.role, semantics.orientation),
        (SemanticsRole::Slider, Some(Orientation::Vertical))
    );
    assert!((ui.tree.bounds(thumb).unwrap().y - 60.0).abs() < 0.001);
    assert!(ui.press(12.0, 8.0).consumed);
    assert!(ui.release(12.0, 8.0).consumed);
    assert_eq!(ui.numeric(id), 100.0);

    for (key, expected) in [
        (Home, 0.0),
        (Arrow(Right), 2.0),
        (Arrow(Up), 4.0),
        (PageUp, 24.0),
        (PageDown, 4.0),
        (Arrow(Left), 2.0),
        (Arrow(Down), 0.0),
        (End, 100.0),
    ] {
        assert!(ui.key(key).consumed);
        assert_eq!(ui.numeric(id), expected);
        assert_eq!(ui.tree.focused(), Some(id));
    }
    ui.tree.keymap_mut().bind(KeyBinding {
        chord: KeyChord::Single(KeyStroke::logical(Home, Default::default())),
        context: None,
        action: ActionId(12),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
    });
    assert!(ui.key(Home).consumed);
    assert_eq!(ui.numeric(id), 100.0);
    assert!(
        matches!(ui.tree.pending_actions(), [UiAction::Trigger { source, action: ActionId(12), .. }] if *source == id)
    );
    assert_eq!(ui.tree.focused(), Some(id));
    assert_ne!(ui.tree.focused(), Some(sibling));
}

#[test]
fn split_pane_drag_clamps_both_panes_and_double_click_resets_the_divider() {
    let mut ui = Ui::new();
    let path = PathId(2);
    let mut config = SplitPane::new(0.5);
    config.reset_ratio = 0.55;
    config.min_sizes = [60.0, 50.0];
    config.max_sizes = [130.0, 140.0];
    config.step = 0.10;
    config.path = Some(path);
    config.divider_style.width = Length::Px(10.0);
    let id = ui.spawn(Primitive::SplitPane(Box::new(config)), sized(210.0, 60.0));
    ui.layout();
    let [first, divider, second]: [NodeId; 3] = ui.tree.children(id).try_into().unwrap();
    let semantics = ui.tree.semantic_node(divider).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Splitter);
    assert_eq!(semantics.orientation, Some(Orientation::Vertical));
    assert_eq!(semantics.controls, [first]);
    assert_eq!(
        (
            semantics.numeric.unwrap().min,
            semantics.numeric.unwrap().max
        ),
        (0.3, 0.65)
    );
    assert_eq!(ui.tree.bounds(first).unwrap().width, 100.0);

    assert!(ui.press(105.0, 20.0).consumed);
    assert!(ui.move_to(5.0, 20.0).consumed);
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        divider
    );
    assert!(ui.release(5.0, 20.0).consumed);
    ui.layout();
    assert!((ui.tree.bounds(first).unwrap().width - 60.0).abs() < 0.001);
    assert!((ui.tree.bounds(second).unwrap().width - 140.0).abs() < 0.001);
    assert_eq!(ui.numeric(divider), 0.3);
    assert_eq!(
        ui.edits(id, path),
        [
            (EditPhase::Begin, 0.5, ChangeSource::Mouse),
            (EditPhase::Live, 0.3, ChangeSource::Mouse),
            (EditPhase::Commit, 0.3, ChangeSource::Mouse),
        ]
    );
    assert_eq!(ui.tree.focused(), Some(divider));
    assert!(ui.key(KeyCode::Arrow(NavDirection::Right)).consumed);
    ui.layout();
    assert!((ui.tree.bounds(first).unwrap().width - 80.0).abs() < 0.001);
    assert_eq!(
        ui.edits(id, path),
        [(EditPhase::Commit, 0.4, ChangeSource::Keyboard)]
    );

    for _ in 0..2 {
        assert!(ui.press(85.0, 20.0).consumed);
        assert!(ui.release(85.0, 20.0).consumed);
        let _ = ui.tree.tick_caret(0.1);
    }
    ui.layout();
    assert!((ui.tree.bounds(first).unwrap().width - 110.0).abs() < 0.001);
    assert_eq!(
        ui.edits(id, path),
        [(EditPhase::Commit, 0.55, ChangeSource::Mouse)]
    );
    assert!(ui.semantic(divider, A::SET_VALUE, 0.9));
    ui.layout();
    assert!((ui.tree.bounds(first).unwrap().width - 130.0).abs() < 0.001);
    assert!((ui.tree.bounds(second).unwrap().width - 70.0).abs() < 0.001);
    assert_eq!(
        ui.edits(id, path),
        [(EditPhase::Commit, 0.65, ChangeSource::Programmatic)]
    );
}

#[test]
fn detaching_a_split_part_cancels_the_edit_and_retires_only_its_generated_link() {
    for detach_divider in [true, false] {
        let mut ui = Ui::new();
        let path = PathId(5);
        let mut config = SplitPane::new(0.5);
        config.path = Some(path);
        config.divider_style.width = Length::Px(10.0);
        let id = ui.spawn(Primitive::SplitPane(Box::new(config)), sized(210.0, 60.0));
        ui.layout();
        let parts: [NodeId; 3] = ui.tree.children(id).try_into().unwrap();
        let [first, divider, second] = parts;
        let semantics = ui
            .tree
            .authored_semantics(divider)
            .unwrap()
            .clone()
            .with(|node| {
                node.label = Some("Editor size".into());
                node.controls.push(second);
            });
        ui.tree.set_semantics(divider, Some(semantics));

        assert!(ui.press(105.0, 20.0).consumed);
        assert!(ui.move_to(55.0, 20.0).consumed);
        assert_eq!(ui.numeric(divider), 0.25);
        assert_eq!(ui.tree.style(second).unwrap().flex_grow, 3.0);
        let detached = if detach_divider { divider } else { first };
        ui.tree.detach_subtree(detached).unwrap();
        if detached == first {
            ui.tree
                .style_mut(first, |style| style.flex_grow = 7.0)
                .unwrap();
        }
        let detached_weight = ui.tree.style(detached).unwrap().flex_grow;
        let _ = ui.release(55.0, 20.0);
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
        assert!(!ui.tree.pseudo_state(divider).contains(PseudoState::ACTIVE));
        assert_eq!(ui.tree.style(second).unwrap().flex_grow, 1.0);
        assert_eq!(ui.tree.style(detached).unwrap().flex_grow, detached_weight);
        let semantics = ui.tree.semantic_node(divider).unwrap();
        assert_eq!(semantics.label.as_deref(), Some("Editor size"));
        assert_eq!(semantics.controls, [second]);
        assert!(semantics.numeric.is_none());
        assert!(
            !semantics
                .actions
                .intersects(A::SET_VALUE | A::INCREMENT | A::DECREMENT)
        );
        assert_eq!(
            ui.edits(id, path),
            [
                (EditPhase::Begin, 0.5, ChangeSource::Mouse),
                (EditPhase::Live, 0.25, ChangeSource::Mouse),
                (EditPhase::Cancel, 0.5, ChangeSource::Mouse),
            ]
        );

        ui.tree.append_child(id, detached).unwrap();
        ui.tree.reorder_children(id, &parts).unwrap();
        ui.layout();
        if detached == first {
            // The post-layout sync restores the weights of the reattached pane.
            ui.layout();
        }
        assert_eq!(ui.tree.bounds(first).unwrap().width, 100.0);
        assert_eq!(ui.numeric(divider), 0.5);
        assert_eq!(
            ui.tree.semantic_node(divider).unwrap().controls,
            [second, first]
        );
    }
}

#[test]
fn scrollbar_pages_drags_and_tracks_external_scroll_and_layout_changes() {
    let mut ui = Ui::new();
    let target = ui
        .tree
        .spawn_child(
            ui.root,
            NodeKind::Box,
            sized(120.0, 100.0).with(|style| {
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    let content = ui
        .tree
        .spawn_child(target, NodeKind::Box, sized(220.0, 400.0))
        .unwrap();
    let id = ui.spawn(
        Primitive::ScrollBar(Box::new(ScrollBar::new(target, Orientation::Vertical))),
        sized(16.0, 100.0),
    );
    ui.layout();
    let track = ui.tree.children(id)[0];
    let thumb = ui.tree.children(track)[0];
    assert_eq!(ui.tree.bounds(thumb).unwrap().height, 25.0);
    let semantics = ui.tree.semantic_node(id).unwrap();
    assert_eq!(semantics.role, SemanticsRole::ScrollBar);
    assert_eq!(semantics.controls, [target]);
    assert_eq!(semantics.numeric.unwrap().max, 300.0);

    assert!(ui.tree.set_scroll_offset(target, [40.0, 0.0]));
    let _ = ui.press(8.0, 175.0);
    let _ = ui.release(8.0, 175.0);
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 100.0]);
    assert_eq!(ui.tree.bounds(thumb).unwrap().y, 125.0);
    assert!(ui.press(8.0, 130.0).consumed);
    assert!(ui.move_to(200.0, 155.0).consumed);
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 200.0]);
    let _ = ui.send(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    ui.widgets.prune(&mut ui.tree);
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 100.0]);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());

    assert!(ui.press(8.0, 130.0).consumed);
    assert!(ui.move_to(8.0, 155.0).consumed);
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 200.0]);
    ui.tree.detach_subtree(thumb).unwrap();
    let _ = ui.release(8.0, 155.0);
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 100.0]);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.tree.semantic_node(id).unwrap().controls, [target]);
    ui.tree.append_child(track, thumb).unwrap();
    ui.layout();

    assert!(ui.semantic(id, A::SET_VALUE, 150.0));
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 150.0]);
    assert_eq!(ui.tree.bounds(thumb).unwrap().y, 137.5);
    ui.tree
        .set_pseudo_state(target, PseudoState::DISABLED, true);
    assert!(!ui.semantic(id, A::SET_VALUE, 230.0));
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 150.0]);
    ui.tree
        .set_pseudo_state(target, PseudoState::DISABLED, false);
    assert!(ui.tree.set_scroll_offset(target, [40.0, 300.0]));
    ui.layout();
    assert_eq!(ui.tree.bounds(thumb).unwrap().y, 175.0);
    ui.tree.set_style(content, sized(220.0, 180.0)).unwrap();
    ui.layout();
    assert_eq!(ui.tree.scroll_offset(target), [40.0, 80.0]);
    let rect = ui.tree.bounds(thumb).unwrap();
    assert!((rect.height - 500.0 / 9.0).abs() < 0.001);
    assert!((rect.y + rect.height - 200.0).abs() < 0.001);
    assert_eq!(ui.numeric(id), 80.0);

    let mut semantics = ui.tree.authored_semantics(id).unwrap().clone();
    semantics.controls.push(content);
    ui.tree.set_semantics(id, Some(semantics));
    ui.tree.detach_subtree(content).unwrap();
    assert!(ui.tree.remove_subtree(target));
    ui.layout();
    let semantics = ui.tree.semantic_node(id).unwrap();
    assert_eq!(semantics.controls, [content]);
    assert!(!semantics.actions.contains(A::SET_VALUE));
    assert_eq!(
        ui.tree.bounds(thumb).unwrap(),
        ui.tree.bounds(track).unwrap()
    );
}

#[test]
fn transformed_slider_maps_its_track_using_layout_coordinates() {
    let mut ui = Ui::new();
    let id = ui.spawn(
        Primitive::Slider(Box::new(Slider::new(0.0, 0.0, 100.0))),
        sized(116.0, 24.0),
    );
    assert!(
        ui.tree
            .set_transform(
                id,
                Transform2d {
                    translate: [40.0, 40.0],
                    rotation: std::f32::consts::FRAC_PI_2,
                    origin: [0.0; 2],
                    ..Default::default()
                }
            )
            .unwrap()
    );
    ui.layout();
    assert!(ui.press(28.0, 98.0).consumed);
    assert!(ui.release(28.0, 98.0).consumed);
    assert!((ui.numeric(id) - 50.0).abs() < 0.001);
}

#[test]
fn removing_an_active_slider_releases_capture_and_cancels_the_bound_edit() {
    let mut ui = Ui::new();
    let path = PathId(3);
    let mut config = Slider::new(20.0, 0.0, 100.0);
    config.path = Some(path);
    let id = ui.spawn(Primitive::Slider(Box::new(config)), sized(116.0, 24.0));
    ui.layout();
    let track = ui.tree.children(id)[0];
    let thumb = ui.tree.children(track)[0];

    assert!(ui.press(83.0, 12.0).consumed);
    assert!(ui.tree.remove_subtree(id));
    ui.widgets.prune(&mut ui.tree);
    assert_eq!(ui.widgets.kind(id), None);
    assert!(ui.tree.kind(track).is_none());
    assert!(ui.tree.kind(thumb).is_none());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(
        ui.edits(id, path).last(),
        Some(&(EditPhase::Cancel, 20.0, ChangeSource::Mouse))
    );
    let _ = ui.release(83.0, 12.0);
    assert!(ui.tree.pending_actions().is_empty());
}
