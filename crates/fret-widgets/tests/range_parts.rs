use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId,
    NodeKind, NodeStyle, PointerButton, PointerId, PseudoState, UiAction, UiTree, UiValue,
    layout::{FlexDirection, LayoutDirection, LayoutPass, Length, ViewportMetrics},
    semantics::{Orientation, SemanticsActions, SemanticsRole},
};
use fret_data::DataStore;
use fret_render::Color;
use fret_widgets::virtual_list::{ScrollAnchor, SizeModel, VirtualAxis};
use fret_widgets::{Primitive, ScrollBar, ScrollSource, Slider, SplitPane, Widgets};

fn sized(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

fn layout(tree: &mut UiTree, widgets: &mut Widgets) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 240.0])));
    widgets.sync_layout(tree);
}

fn numeric(tree: &UiTree, id: NodeId) -> f64 {
    tree.semantic_node(id).unwrap().numeric.unwrap().value
}

#[test]
fn slider_geometry_and_arrow_keys_follow_inherited_rtl() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let parent = tree.spawn(
        NodeKind::Box,
        sized(116.0, 24.0).with(|style| {
            style.direction = LayoutDirection::Rtl;
        }),
    );
    let mut config = Slider::new(25.0, 0.0, 100.0);
    config.step = 10.0;
    config.track_style.height = Length::Px(8.0);
    config.fill_style.height = Length::Px(4.0);
    config.fill_style.background = Color::WHITE;
    config.thumb_style.width = Length::Px(16.0);
    let id = widgets
        .spawn(
            &mut tree,
            Some(parent),
            Primitive::Slider(Box::new(config)),
            sized(116.0, 24.0),
        )
        .unwrap();
    layout(&mut tree, &mut widgets);
    let parts = widgets.slider_parts(id).unwrap();
    let fill = parts.fill.unwrap();
    let track = tree.bounds(parts.track).unwrap();
    let thumb = tree.bounds(parts.thumb).unwrap();
    let filled = tree.bounds(fill).unwrap();
    assert_eq!(thumb.x - track.x, 75.0);
    assert_eq!(filled.width, 29.0);
    assert_eq!(filled.x, track.x + 87.0);
    assert_eq!(filled.y, track.y + 2.0);
    assert_eq!(tree.style(fill).unwrap().background, Color::WHITE);

    assert!(tree.set_focus_in(parent, id));
    assert!(
        widgets
            .dispatch(
                &mut tree,
                parent,
                key(KeyCode::Arrow(NavDirection::Right)),
                Default::default()
            )
            .consumed
    );
    assert_eq!(numeric(&tree, id), 15.0);
    assert!(
        widgets
            .dispatch(
                &mut tree,
                parent,
                key(KeyCode::Arrow(NavDirection::Left)),
                Default::default()
            )
            .consumed
    );
    assert_eq!(numeric(&tree, id), 25.0);
    let point = [track.x + 8.0, track.y + 4.0];
    for event in [
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
    ] {
        assert!(
            widgets
                .dispatch(&mut tree, parent, event, Default::default())
                .consumed
        );
    }
    assert_eq!(numeric(&tree, id), 100.0);
    assert_eq!(tree.bounds(fill).unwrap().width, track.width);
    assert_eq!(tree.bounds(parts.thumb).unwrap().x, track.x);
}

#[test]
fn null_slider_restores_its_mixed_state_on_pointer_cancel() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let mut config = Slider::new(20.0, 0.0, 100.0);
    let path = DataStore::new().path("slider.value");
    config.path = Some(path);
    let id = widgets
        .spawn(
            &mut tree,
            None,
            Primitive::Slider(Box::new(config)),
            sized(116.0, 24.0),
        )
        .unwrap();
    layout(&mut tree, &mut widgets);
    let fill = widgets.slider_parts(id).unwrap().fill.unwrap();
    assert!(widgets.set_value(&mut tree, id, UiValue::Null));
    assert!(tree.pseudo_state(id).contains(PseudoState::INDETERMINATE));
    assert_eq!(tree.bounds(fill).unwrap().width, 0.0);
    assert!(tree.pending_actions().is_empty());

    let press = InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: [83.0, 12.0],
    };
    assert!(
        widgets
            .dispatch(&mut tree, id, press, Default::default())
            .consumed
    );
    assert_eq!(numeric(&tree, id), 75.0);
    assert!(!tree.pseudo_state(id).contains(PseudoState::INDETERMINATE));
    let _ = widgets.dispatch(
        &mut tree,
        id,
        InputEvent::PointerCancel {
            id: PointerId::Mouse,
        },
        Default::default(),
    );
    assert!(tree.pseudo_state(id).contains(PseudoState::INDETERMINATE));
    let actions: Vec<_> = tree.drain_actions().collect();
    assert_eq!(actions.len(), 3);
    for (action, (phase, value)) in actions.iter().zip([
        (EditPhase::Begin, UiValue::Null),
        (EditPhase::Live, UiValue::F64(75.0)),
        (EditPhase::Cancel, UiValue::Null),
    ]) {
        assert!(
            matches!(action, UiAction::SetPath { source, path: target, mode: EditMode::Absolute(actual), phase: edit, .. }
            if (*source, *target, actual, *edit) == (id, path, &value, phase))
        );
    }
}

#[test]
fn virtual_scrollbar_drives_a_hundred_thousand_row_axis() {
    let axis = VirtualAxis::new(100_000, 1, SizeModel::Uniform(10.0)).unwrap();
    let viewport = 100.0;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut widgets = Widgets::default();
    let path = store.path("rows.scroll");
    assert!(store.set(path, UiValue::F64(0.0)));
    let config = ScrollBar::new(
        ScrollSource::Virtual {
            content_size: axis.total_size(),
            viewport_size: viewport,
            offset: 0.0,
            path: Some(path),
        },
        Orientation::Vertical,
    );
    let id = widgets
        .spawn(
            &mut tree,
            None,
            Primitive::ScrollBar(Box::new(config)),
            sized(20.0, 100.0),
        )
        .unwrap();
    layout(&mut tree, &mut widgets);
    let parts = widgets.scroll_bar_parts(id).unwrap();
    assert_eq!(tree.bounds(parts.thumb).unwrap().height, 16.0);
    let semantics = tree.semantic_node(id).unwrap();
    assert!(semantics.controls.is_empty());
    assert_eq!(semantics.role, SemanticsRole::ScrollBar);
    assert_eq!(semantics.numeric.unwrap().max, 999_900.0);

    assert!(tree.set_focus_in(id, id));
    assert!(
        widgets
            .dispatch(&mut tree, id, key(KeyCode::PageDown), Default::default())
            .consumed
    );
    let actions = store.drain_actions(&mut tree);
    let [
        UiAction::SetPath {
            source,
            path: target,
            mode: EditMode::Absolute(value),
            phase,
            source_kind,
        },
    ] = actions.as_slice()
    else {
        panic!("expected one keyboard scroll edit, got {actions:?}");
    };
    assert_eq!(
        (*source, *target, *phase, *source_kind),
        (id, path, EditPhase::Commit, ChangeSource::Keyboard)
    );
    assert_eq!(*value, UiValue::F64(axis.page_offset(0.0, viewport, 1.0)));
    assert!(store.set(path, value.clone()));
    let offset = store.get(path).unwrap().as_f64().unwrap();
    let frame = axis.begin_frame(offset, viewport, ScrollAnchor::Start);
    assert_eq!(axis.plan(&frame, 1, &[], &[]).visible, 10..20);

    assert!(
        widgets
            .dispatch(&mut tree, id, key(KeyCode::End), Default::default())
            .consumed
    );
    assert_eq!(numeric(&tree, id), 999_900.0);
    assert_eq!(tree.bounds(parts.thumb).unwrap().y, 84.0);
    let _ = tree.drain_actions().count();
    assert!(widgets.set_virtual_scroll_metrics(&mut tree, id, 150.0, viewport));
    assert_eq!(numeric(&tree, id), 50.0);
    assert!(tree.pending_actions().is_empty());
    assert!(store.set(path, UiValue::F64(20.0)));
    widgets.sync_store(&mut tree, &store);
    assert_eq!(numeric(&tree, id), 20.0);
    assert!(tree.pending_actions().is_empty());
    assert!(widgets.set_virtual_scroll_metrics(&mut tree, id, 30.0, viewport));
    assert_eq!(
        tree.bounds(parts.thumb).unwrap(),
        tree.bounds(parts.track).unwrap()
    );
    assert!(
        !tree
            .semantic_node(id)
            .unwrap()
            .actions
            .contains(SemanticsActions::SET_VALUE)
    );
}

#[test]
fn canceling_a_virtual_scroll_drag_restores_an_offset_valid_for_new_metrics() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let path = DataStore::new().path("rows.scroll");
    let config = ScrollBar::new(
        ScrollSource::Virtual {
            content_size: 1_000.0,
            viewport_size: 100.0,
            offset: 500.0,
            path: Some(path),
        },
        Orientation::Vertical,
    );
    let id = widgets
        .spawn(
            &mut tree,
            None,
            Primitive::ScrollBar(Box::new(config)),
            sized(20.0, 100.0),
        )
        .unwrap();
    layout(&mut tree, &mut widgets);
    let parts = widgets.scroll_bar_parts(id).unwrap();
    let thumb = tree.bounds(parts.thumb).unwrap();
    let point = [thumb.x + 5.0, thumb.y + 5.0];
    let press = InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point,
    };
    assert!(
        widgets
            .dispatch(&mut tree, id, press, Default::default())
            .consumed
    );
    assert_eq!(tree.pointer_capture(PointerId::Mouse).unwrap().target, id);
    let moved = InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: [point[0], point[1] + 20.0],
        delta: [0.0, 20.0],
    };
    assert!(
        widgets
            .dispatch(&mut tree, id, moved, Default::default())
            .consumed
    );
    assert!(numeric(&tree, id) > 500.0);
    let _ = tree.drain_actions().count();

    assert!(widgets.set_virtual_scroll_metrics(&mut tree, id, 300.0, 100.0));
    assert!(tree.pending_actions().is_empty());
    let _ = widgets.dispatch(
        &mut tree,
        id,
        InputEvent::PointerCancel {
            id: PointerId::Mouse,
        },
        Default::default(),
    );
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(numeric(&tree, id), 200.0);
    assert!(matches!(tree.pending_actions(), [UiAction::SetPath {
        path: target, mode: EditMode::Absolute(UiValue::F64(200.0)), phase: EditPhase::Cancel, ..
    }] if *target == path));
}

#[test]
fn split_pane_parts_expose_the_styled_panes_and_divider() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(
        NodeKind::Box,
        sized(240.0, 240.0).with(|style| style.flex_direction = FlexDirection::Column),
    );
    let mut config = SplitPane::new(0.25);
    config.divider_style.width = Length::Px(8.0);
    config.divider_style.background = Color::WHITE;
    config.pane_styles[0].background = Color::BLACK;
    let id = widgets
        .spawn(
            &mut tree,
            Some(root),
            Primitive::SplitPane(Box::new(config)),
            sized(208.0, 30.0),
        )
        .unwrap();
    layout(&mut tree, &mut widgets);
    let parts = widgets.split_pane_parts(id).unwrap();
    assert_eq!(
        tree.children(id),
        [parts.panes[0], parts.divider, parts.panes[1]]
    );
    assert_eq!(tree.bounds(parts.panes[0]).unwrap().width, 50.0);
    assert_eq!(tree.bounds(parts.panes[1]).unwrap().width, 150.0);
    assert_eq!(tree.style(parts.panes[0]).unwrap().background, Color::BLACK);
    assert_eq!(tree.style(parts.divider).unwrap().background, Color::WHITE);
    assert_eq!(
        tree.semantic_node(parts.divider).unwrap().controls,
        [parts.panes[0]]
    );
}
