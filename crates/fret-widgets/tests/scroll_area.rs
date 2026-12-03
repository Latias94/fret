use std::cell::Cell;

use fret_core::input::{DragKindId, DragPayload, DropTarget, DropZone, PointerPhase};
use fret_core::layout::{Length, Overflow, Position, ViewportMetrics};
use fret_core::paint::PaintCache;
use fret_core::semantics::{Orientation, SemanticActionRequest, SemanticsActions, SemanticsRole};
use fret_core::text::TextLayoutCache;
use fret_core::{
    CursorIcon, DispatchOptions, InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers,
    NavDirection, NodeId, NodeStyle, PointerButton, PointerId, PseudoState, Transform2d, UiAction,
    UiTree, UiValue,
};
use fret_data::frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult};
use fret_data::patch::{MountOptions, MountedBlueprint};
use fret_data::{DataStore, parse_blueprint};
use fret_render::{DrawList, Rect};
use fret_widgets::virtual_list::{
    BandInsert, NodePool, PoolChange, ScrollAnchor, SizeModel, VirtualAxis, VirtualPlan,
};
use fret_widgets::{UiSurfaceRuntime, WIDGET_TAGS, Widgets};

const APP_THEME: &str = include_str!("../../../registries/fret-ui-app/themes/light.fret");
const FIELD: &str = include_str!("../../../registries/fret-ui-app/components/field.fret");
const SELECT: &str = include_str!("../../../registries/fret-ui-app/components/select.fret");
const SCROLL_AREA: &str =
    include_str!("../../../registries/fret-ui-app/components/scroll_area.fret");

#[test]
fn registered_scroll_view_spellings_share_the_vertical_default() {
    let compiled = parse_blueprint(
        "template Main { scroll_view; scroll-view; scroll_view scroll-axis=horizontal; }",
    )
    .unwrap()
    .compile(WIDGET_TAGS)
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = compiled
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let axes: Vec<_> = tree
        .children(mount.root())
        .iter()
        .map(|&node| {
            let style = tree.style(node).unwrap();
            [style.overflow_x, style.overflow_y]
        })
        .collect();
    assert_eq!(
        axes,
        [
            [Overflow::Visible, Overflow::Scroll],
            [Overflow::Visible, Overflow::Scroll],
            [Overflow::Scroll, Overflow::Visible],
        ]
    );
}

struct Fixture {
    tree: UiTree,
    store: DataStore,
    widgets: Widgets,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    cache: PaintCache,
    draw: DrawList,
}

impl Fixture {
    fn new(source: &str, mut store: DataStore) -> Self {
        let mut tree = UiTree::new();
        let mount = parse_blueprint(source)
            .unwrap()
            .compile(WIDGET_TAGS)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut ui = Self {
            tree,
            store,
            widgets: Widgets::default(),
            mount,
            text: TextLayoutCache::new(),
            cache: PaintCache::new(),
            draw: DrawList::new(),
        };
        ui.frame(0.0);
        ui
    }

    fn scroll_area(visibility: &str, reverse: bool, content: &str, height: f64) -> Self {
        let mut store = DataStore::new();
        let path = store.path("content_height");
        assert!(store.set(path, UiValue::F64(height)));
        Self::new(
            &format!(
                r#"
{APP_THEME}
{SCROLL_AREA}
template Main {{
    box id=page flex-direction=column padding=10 {{
        button id=before label="Before" width=120 height=20
        use ScrollArea id=area width=120 height=100 visibility="{visibility}" reverse=#{reverse} {{
            {content}
        }}
        button id=after label="After" width=120 height=20
    }}
}}
"#
            ),
            store,
        )
    }

    fn frame(&mut self, dt: f32) -> SurfaceFrameResult {
        let input = SurfaceFrameInput::new(
            self.mount.root(),
            ViewportMetrics::new([240.0, 220.0]),
            1.0,
            dt,
        );
        UiSurfaceRuntime {
            frame: SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut self.cache,
                draw_list: &mut self.draw,
            },
            widgets: &mut self.widgets,
        }
        .step(input, [&mut self.mount])
        .unwrap()
    }

    fn find(&self, key: &str) -> NodeId {
        self.tree
            .find_by_key(self.mount.root(), key)
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn bounds(&self, key: &str) -> Rect {
        self.tree.bounds(self.find(key)).unwrap()
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch(&mut self.tree, self.mount.root(), event, Default::default())
    }

    fn mouse(&mut self, phase: PointerPhase, point: [f32; 2]) -> InputResponse {
        self.send(phase.at(PointerId::Mouse, point))
    }

    fn key(&mut self, key: KeyCode, shift: bool) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                key,
                Modifiers {
                    shift,
                    ..Default::default()
                },
            ),
            repeat: false,
        })
    }

    fn resize_content(&mut self, height: f64) {
        let path = self.store.find_path("content_height").unwrap();
        assert!(self.store.set(path, UiValue::F64(height)));
        self.frame(0.0);
    }
}

fn mount_rows(tree: &mut UiTree, pool: &mut NodePool<usize>, rows: NodeId, plan: &VirtualPlan) {
    pool.reconcile(tree, plan.indices(), |tree, change| {
        if let PoolChange::Bind { key, node, .. } = change {
            if tree.parent(node).is_none() {
                tree.append_child(rows, node).unwrap();
            }
            tree.node_mut(node)
                .unwrap()
                .set_style(NodeStyle::default().with(|style| {
                    style.position = Position::Absolute;
                    style.inset.top = Length::Px(*key as f32 * 10.0);
                    style.width = Length::Percent(100.0);
                    style.height = Length::Px(10.0);
                }))
                .unwrap();
        }
    });
}

#[test]
fn gutter_drag_mounts_the_last_virtual_item_and_keeps_the_viewport_width() {
    let mut axis = VirtualAxis::new(100_000, 1, SizeModel::Uniform(10.0)).unwrap();
    let mut ui = Fixture::scroll_area(
        "always",
        false,
        r#"host_slot id=rows height="{content_height}" width="100%" flex-shrink=0"#,
        axis.total_size(),
    );
    let viewport = ui.find("scroll-area-viewport");
    let track_id = ui.find("scroll-area-track");
    let thumb_id = ui.find("scroll-area-thumb");
    let rows = ui.mount.host_slot("rows").unwrap();
    let view = ui.tree.bounds(viewport).unwrap();
    let track = ui.tree.bounds(track_id).unwrap();
    let thumb = ui.tree.bounds(thumb_id).unwrap();
    assert_eq!(
        (view.width, track.width, thumb.width, thumb.height),
        (120.0, 14.0, 7.0, 48.0)
    );
    let mut pool = NodePool::default();
    let first = axis
        .begin_viewport_frame(
            &ui.tree,
            viewport,
            Orientation::Vertical,
            ScrollAnchor::Start,
        )
        .unwrap();
    mount_rows(
        &mut ui.tree,
        &mut pool,
        rows,
        &axis.plan(&first, 0, &[], &[]),
    );
    ui.frame(0.0);
    assert!(pool.get(&0).is_some());
    assert!(pool.get(&99_999).is_none());

    let point = [thumb.x - 2.0, thumb.y + thumb.height / 2.0];
    let end = [point[0], point[1] + track.height - thumb.height];
    assert!(!thumb.contains(point[0], point[1]));
    assert_eq!(ui.tree.hit_test(ui.mount.root(), point), Some(thumb_id));
    assert!(
        ui.mouse(PointerPhase::Down(PointerButton::Primary), point)
            .consumed
    );
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        track_id
    );
    assert!(
        ui.mouse(PointerPhase::Move([0.0, end[1] - point[1]]), end)
            .consumed
    );
    assert!(
        ui.mouse(PointerPhase::Up(PointerButton::Primary), end)
            .consumed
    );
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 999_900.0]);

    let mut frame = axis
        .begin_viewport_frame(&ui.tree, viewport, Orientation::Vertical, ScrollAnchor::End)
        .unwrap();
    let plan = axis.plan(&frame, 0, &[], &[]);
    assert_eq!(plan.visible, 99_990..100_000);
    mount_rows(&mut ui.tree, &mut pool, rows, &plan);
    ui.frame(0.0);
    let last = ui.tree.visual_bounds(pool.get(&99_999).unwrap()).unwrap();
    assert_eq!(
        (last.y + last.height, last.width),
        (view.y + view.height, view.width)
    );
    assert!(pool.get(&0).is_none());
    assert_eq!(ui.tree.bounds(viewport), Some(view));
    assert_eq!(ui.tree.bounds(track_id), Some(track));

    axis.prepend(BandInsert::Uniform(2), &mut frame).unwrap();
    ui.resize_content(axis.total_size());
    let plan = axis.plan(&frame, 0, &[], &[]);
    assert_eq!(plan.scroll_delta, 20.0);
    assert!(plan.apply_scroll_to_viewport(&mut ui.tree, viewport, Orientation::Vertical));
    ui.frame(0.0);
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 999_920.0]);
    assert_eq!(
        ui.tree
            .semantic_node(track_id)
            .unwrap()
            .numeric
            .unwrap()
            .value,
        999_920.0
    );
}

#[test]
fn scroll_view_edge_scroll_retargets_stationary_widget_drags_with_the_current_policies() {
    let mut ui = Fixture::new(
        r#"
        template Main {
            box width=120 height=160 flex-direction=column {
                box id=source width=100 height=20
                scroll_view id=scroll width=100 height=80 flex-direction=column {
                    box id=first width=100 height=80 flex-shrink=0
                    box id=second width=100 height=80 flex-shrink=0
                    box id=third width=100 height=80 flex-shrink=0
                }
            }
        }
    "#,
        DataStore::new(),
    );
    let [source, scroll, first, second, third] =
        ["source", "scroll", "first", "second", "third"].map(|key| ui.find(key));
    let kind = DragKindId(42);
    ui.tree
        .set_drag_source(source, Some(DragPayload::new(kind, 1)));
    for target in [scroll, first, second, third] {
        ui.tree.set_drop_target(target, Some(DropTarget::new(kind)));
    }
    let start = ui.tree.visual_bounds(source).unwrap();
    let view = ui.tree.visual_bounds(scroll).unwrap();
    let point = [view.x + 15.0, view.y + view.height - 3.0];
    let _ = ui.mouse(
        PointerPhase::Down(PointerButton::Primary),
        [start.x + 10.0, start.y + 10.0],
    );
    let move_event = PointerPhase::Move([0.0, 87.0]);
    let _ = ui.mouse(move_event, point);
    assert_eq!(ui.tree.drag_over(), Some((first, DropZone::Inside)));
    ui.frame(0.05);
    assert!(ui.tree.scroll_offset(scroll)[1] > 0.0);
    assert_eq!(ui.tree.drag_over(), Some((second, DropZone::Inside)));
    assert!(!ui.tree.pseudo_state(first).contains(PseudoState::DRAG_OVER));
    assert!(
        ui.tree
            .pseudo_state(second)
            .contains(PseudoState::DRAG_OVER)
    );

    let vetoed = Cell::new(None);
    let filter = |node, _| node != third;
    let allowed = |_: &UiTree, _, target, _: &DragPayload, _| {
        if target == scroll {
            vetoed.set(Some(target));
            return false;
        }
        true
    };
    let options = DispatchOptions {
        hit_filter: Some(&filter),
        drop_allowed: Some(&allowed),
    };
    let _ = ui.widgets.dispatch(
        &mut ui.tree,
        ui.mount.root(),
        move_event.at(PointerId::Mouse, point),
        options,
    );
    assert_eq!(ui.tree.drag_over(), Some((second, DropZone::Inside)));
    ui.frame(0.10);
    assert_eq!(ui.tree.hit_test(ui.mount.root(), point), Some(third));
    assert!(ui.tree.drag_over().is_none());
    ui.widgets.sync_layout_with_options(&mut ui.tree, options);
    assert_eq!(vetoed.get(), Some(scroll));
    assert!(ui.tree.drag_over().is_none());
    assert!(
        !ui.tree
            .pseudo_state(second)
            .contains(PseudoState::DRAG_OVER)
    );
    assert!(!ui.tree.pseudo_state(third).contains(PseudoState::DRAG_OVER));
}

#[test]
fn reversed_scroll_area_drag_moves_the_signed_viewport_offset_in_the_same_direction() {
    let mut ui = Fixture::scroll_area(
        "always",
        true,
        r#"box width="100%" height="{content_height}" flex-shrink=0"#,
        300.0,
    );
    let viewport = ui.find("scroll-area-viewport");
    assert_eq!(ui.tree.scroll_limit(viewport), [0.0, -200.0]);
    let track = ui.bounds("scroll-area-track");
    let thumb = ui.bounds("scroll-area-thumb");
    assert_eq!(thumb.y + thumb.height, track.y + track.height);
    let point = [thumb.x + thumb.width / 2.0, thumb.y + thumb.height / 2.0];
    let distance = track.height - thumb.height;
    let end = [point[0], point[1] - distance];
    assert!(
        ui.mouse(PointerPhase::Down(PointerButton::Primary), point)
            .consumed
    );
    assert!(ui.mouse(PointerPhase::Move([0.0, -distance]), end).consumed);
    assert!(
        ui.mouse(PointerPhase::Up(PointerButton::Primary), end)
            .consumed
    );
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, -200.0]);
    assert_eq!(ui.bounds("scroll-area-thumb").y, track.y);
}

#[test]
fn keyboard_paging_uses_the_reversed_viewports_inner_extent_from_track_or_content() {
    let mut ui = Fixture::scroll_area(
        "always",
        true,
        r#"box width="100%" height="{content_height}" flex-shrink=0"#,
        400.0,
    );
    let viewport = ui.find("scroll-area-viewport");
    let track = ui.find("scroll-area-track");
    ui.tree
        .node_mut(viewport)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.border_width = 10.0;
                style.focus_mode = fret_core::FocusMode::All;
            })
        })
        .unwrap();
    ui.frame(0.0);
    let [_, end] = ui.tree.scroll_limit(viewport);
    assert!(end < -160.0);
    for focus in [track, viewport] {
        assert!(ui.tree.set_focus_in(ui.mount.root(), focus));
        for (key, offset) in [
            (KeyCode::PageDown, -80.0),
            (KeyCode::End, end),
            (KeyCode::PageUp, end + 80.0),
            (KeyCode::Home, 0.0),
        ] {
            assert!(ui.key(key, false).consumed);
            assert_eq!(ui.tree.scroll_offset(viewport)[1], offset, "{focus:?}");
        }
    }
    assert!(ui.tree.set_focus_in(ui.mount.root(), track));
    assert!(ui.key(KeyCode::Space, false).consumed);
    assert_eq!(ui.tree.scroll_offset(viewport)[1], -80.0);
    assert!(ui.key(KeyCode::Space, true).consumed);
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 0.0);
}

#[test]
fn wheel_then_press_hits_the_live_thumb_and_wakes_an_idle_gutter_before_redraw() {
    let mut ui = Fixture::scroll_area(
        "scrolling",
        false,
        r#"box width="100%" height="{content_height}" flex-shrink=0"#,
        400.0,
    );
    let viewport = ui.find("scroll-area-viewport");
    let track = ui.find("scroll-area-track");
    let gutter = ui.bounds("scroll-area-track");
    assert_eq!(ui.tree.style(track).unwrap().opacity, 0.0);
    assert!(
        ui.mouse(
            PointerPhase::Wheel([0.0, 300.0], Modifiers::default()),
            [gutter.x - 20.0, gutter.y + 10.0],
        )
        .consumed
    );
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 300.0);

    let point = [gutter.x + 1.0, gutter.y + gutter.height - 10.0];
    let press = ui.mouse(PointerPhase::Down(PointerButton::Primary), point);
    assert_eq!(press.target, Some(ui.find("scroll-area-thumb")));
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        track
    );
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 300.0);
    let end = [point[0], point[1] - 26.0];
    assert!(ui.mouse(PointerPhase::Move([0.0, -26.0]), end).consumed);
    assert!(
        ui.mouse(PointerPhase::Up(PointerButton::Primary), end)
            .consumed
    );
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 150.0);
}

#[test]
fn overlay_track_follows_the_transformed_viewport_with_no_content_scroll_drift() {
    let mut ui = Fixture::scroll_area(
        "always",
        false,
        r#"box width="100%" height="{content_height}" flex-shrink=0"#,
        400.0,
    );
    let viewport = ui.find("scroll-area-viewport");
    let wrapper = ui.tree.parent(viewport).unwrap();
    let track = ui.find("scroll-area-track");
    let thumb = ui.find("scroll-area-thumb");
    for (id, scale, translate) in [
        (wrapper, [1.25, 1.5], [15.0, 6.0]),
        (viewport, [0.75, 0.8], [3.0, 5.0]),
    ] {
        ui.tree
            .node_mut(id)
            .and_then(|mut node| {
                node.set_transform(Transform2d {
                    scale,
                    translate,
                    origin: [0.0; 2],
                    ..Default::default()
                })
            })
            .unwrap();
    }
    ui.frame(0.0);
    let view = ui.tree.visual_bounds(viewport).unwrap();
    let gutter = ui.tree.visual_bounds(track).unwrap();
    assert_eq!(
        (gutter.x + gutter.width, gutter.y),
        (view.x + view.width, view.y)
    );
    assert!((gutter.height - view.height).abs() < 0.001);
    assert_eq!(gutter.width, 14.0 * 1.25);

    let thumb = ui.tree.visual_bounds(thumb).unwrap();
    let press = [gutter.x + 1.0, thumb.y + thumb.height * 0.5];
    let travel = gutter.height - thumb.height;
    let release = [press[0], press[1] + travel];
    assert!(
        ui.mouse(PointerPhase::Down(PointerButton::Primary), press)
            .consumed
    );
    assert!(
        ui.mouse(PointerPhase::Move([0.0, travel]), release)
            .consumed
    );
    assert!(
        ui.mouse(PointerPhase::Up(PointerButton::Primary), release)
            .consumed
    );
    ui.frame(0.0);
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 300.0]);
    assert_eq!(ui.tree.visual_bounds(track), Some(gutter));
}

#[test]
fn wheel_over_the_gutter_keyboard_and_accessibility_share_one_offset_and_no_empty_tab_stop() {
    let mut ui = Fixture::scroll_area(
        "always",
        false,
        r#"box width="100%" height="{content_height}" flex-shrink=0"#,
        400.0,
    );
    let viewport = ui.find("scroll-area-viewport");
    let track = ui.find("scroll-area-track");
    let gutter = ui.tree.bounds(track).unwrap();
    let point = [gutter.x + 1.0, gutter.y + 20.0];
    assert!(
        ui.mouse(
            PointerPhase::Wheel([0.0, 20.0], Modifiers::default()),
            point
        )
        .consumed
    );
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 20.0);
    ui.frame(0.0);

    let root = ui.mount.root();
    let before = ui.find("before");
    let after = ui.find("after");
    assert!(ui.tree.set_focus_in(root, before));
    assert!(ui.key(KeyCode::Tab, false).consumed);
    assert_eq!(ui.tree.focused(), Some(track));
    assert!(ui.key(KeyCode::Arrow(NavDirection::Down), false).consumed);
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 60.0);
    assert!(ui.key(KeyCode::Space, false).consumed);
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 160.0);
    assert!(ui.key(KeyCode::Space, true).consumed);
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 60.0);
    let semantics = ui.tree.semantic_node(track).unwrap();
    assert_eq!(semantics.role, SemanticsRole::ScrollBar);
    assert_eq!(semantics.controls, [viewport]);
    let request =
        SemanticActionRequest::new(&ui.tree, track, SemanticsActions::SET_VALUE, Some(105.0));
    assert!(ui.widgets.run_semantic_action(&mut ui.tree, root, request));
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 105.0);

    ui.resize_content(30.0);
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 0.0);
    assert_eq!(ui.tree.style(track).unwrap().opacity, 0.0);
    assert!(
        !ui.tree
            .semantic_node(track)
            .unwrap()
            .actions
            .contains(SemanticsActions::SET_VALUE)
    );
    assert_ne!(ui.tree.focused(), Some(track));
    assert!(ui.tree.set_focus_in(root, before));
    assert!(ui.key(KeyCode::Tab, false).consumed);
    assert_eq!(ui.tree.focused(), Some(after));
}

#[test]
fn scrolling_and_hover_bars_fade_and_pass_a_real_click_to_underlying_content() {
    for mode in ["scrolling", "hover"] {
        let mut ui = Fixture::scroll_area(
            mode,
            false,
            r#"
button id=row label="Clickable row" on-click="row.clicked" width="100%" height="{content_height}" flex-shrink=0
"#,
            400.0,
        );
        let track = ui.find("scroll-area-track");
        let row = ui.find("row");
        let gutter = ui.tree.bounds(track).unwrap();
        let point = [gutter.x + 1.0, gutter.y + 25.0];
        assert_eq!(ui.tree.style(track).unwrap().opacity, 0.0);
        if mode == "hover" {
            ui.mouse(PointerPhase::Move([0.0; 2]), point);
            ui.frame(0.0);
            ui.mouse(PointerPhase::Move([80.0, 0.0]), [point[0] + 80.0, point[1]]);
        } else {
            assert!(
                ui.mouse(
                    PointerPhase::Wheel([0.0, 32.0], Modifiers::default()),
                    point
                )
                .consumed
            );
            ui.frame(0.0);
        }
        assert_eq!(ui.tree.style(track).unwrap().opacity, 1.0);
        ui.frame(0.0);
        assert!(ui.frame(0.7).motion_busy);
        assert!((0.0..1.0).contains(&ui.tree.style(track).unwrap().opacity));
        assert!(!ui.frame(0.2).motion_busy);
        assert_eq!(ui.tree.style(track).unwrap().opacity, 0.0);
        assert!(!ui.frame(0.0).motion_busy);

        assert_eq!(
            ui.mouse(PointerPhase::Down(PointerButton::Primary), point)
                .target,
            Some(row)
        );
        assert!(
            ui.mouse(PointerPhase::Up(PointerButton::Primary), point)
                .consumed
        );
        assert!(
            matches!(ui.tree.pending_actions(), [UiAction::Trigger { source, .. }] if *source == row)
        );
    }
}

#[test]
fn app_select_popup_matches_the_trigger_width_and_keeps_its_options_interactive() {
    let mut store = DataStore::new();
    let selected = store.path("selected");
    let options = store.path("options");
    assert!(store.set(selected, UiValue::Str("A".into())));
    assert!(store.set(
        options,
        UiValue::List([UiValue::Str("A".into()), UiValue::Str("B".into())].into())
    ));
    let select = SELECT.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let select = select
        .lines()
        .skip_while(|line| line.starts_with("import "))
        .collect::<Vec<_>>()
        .join("\n");
    let overlay_motion =
        include_str!("../../../registries/fret-ui-app/components/overlay_motion.fret");
    let mut ui = Fixture::new(
        &format!(
            r#"
{APP_THEME}
{FIELD}
{SCROLL_AREA}
{overlay_motion}
{select}
template Main {{
    box id=page width=144 flex-direction=column {{
        use Select id=quality label="Quality" value="{{selected}}" options="{{options}}"
    }}
}}
"#
        ),
        store,
    );
    let trigger = ui.find("select-trigger");
    let popup = ui.find("select-options");
    let trigger_bounds = ui.tree.visual_bounds(trigger).unwrap();
    assert_eq!(trigger_bounds.width, 144.0);
    assert!(!ui.tree.layers().contains(popup));
    let point = [trigger_bounds.x + 10.0, trigger_bounds.y + 10.0];
    assert!(
        ui.mouse(PointerPhase::Down(PointerButton::Primary), point)
            .consumed
    );
    assert!(
        ui.mouse(PointerPhase::Up(PointerButton::Primary), point)
            .consumed
    );
    assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
    ui.frame(0.0);

    let placed = ui.tree.layer_placement(popup).unwrap();
    assert_eq!(
        placed.target,
        fret_core::behaviors::PlacementTarget::Anchor(trigger)
    );
    assert_eq!(placed.bounds.width, trigger_bounds.width);
    assert_eq!(placed.bounds.x, trigger_bounds.x);
    assert!(ui.key(KeyCode::Arrow(NavDirection::Down), false).consumed);
    assert!(ui.key(KeyCode::Enter, false).consumed);
    let action = ui.store.drain_actions(&mut ui.tree);
    assert!(
        matches!(action.as_slice(), [UiAction::SetPath { path, mode: fret_core::EditMode::Absolute(UiValue::Str(value)), .. }]
        if *path == selected && value.as_ref() == "B"),
        "{action:?}"
    );
    ui.frame(0.12);
    assert!(!ui.tree.layers().contains(popup));
}

#[test]
fn authored_button_cursor_and_slider_thumb_focus_are_visible_in_the_normal_frame() {
    let mut store = DataStore::new();
    let level = store.path("level");
    assert!(store.set(level, UiValue::F64(35.0)));
    let mut ui = Fixture::new(
        &format!(
            r#"
{APP_THEME}
template Main {{
    box id=page width=150 flex-direction=column {{
        button id=before class=plain-button width=100 height=24 {{ text "Before"; }}
        slider id=slider aria-label="Level" bind:value="{{level}}" width=150 height=32 align-items=center {{
            box part=track width="100%" height=5 bg=$slider.track {{
                box id=slider-thumb part=thumb class=slider-thumb width=16 height=16 bg=$surface.overlay
            }}
        }}
        button id=after label="After" cursor=crosshair width=100 height=24
    }}
}}
style ".plain-button:hover" {{ bg $accent.subtle; }}
style ".slider-thumb:focus-visible" {{ ring-width 2; ring-offset 1; ring-color $border.focus; }}
"#
        ),
        store,
    );
    let before = ui.find("before");
    let after = ui.find("after");
    let slider = ui.find("slider");
    let thumb = ui.find("slider-thumb");
    for (id, expected) in [
        (before, CursorIcon::Pointer),
        (after, CursorIcon::Crosshair),
    ] {
        let bounds = ui.tree.bounds(id).unwrap();
        ui.mouse(
            PointerPhase::Move([0.0; 2]),
            [bounds.x + 2.0, bounds.y + 8.0],
        );
        ui.frame(0.0);
        assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), expected);
    }
    assert!(ui.tree.set_focus_in(ui.mount.root(), before));
    assert!(ui.key(KeyCode::Tab, false).consumed);
    assert_eq!(ui.tree.focused(), Some(slider));
    ui.frame(0.0);
    assert!(
        ui.tree
            .pseudo_state(thumb)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    assert_eq!(
        ui.tree.style(thumb).unwrap().decoration.unwrap().ring_width,
        2.0
    );

    let rect = ui.tree.bounds(thumb).unwrap();
    let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    assert!(
        ui.mouse(PointerPhase::Down(PointerButton::Primary), point)
            .consumed
    );
    assert!(
        ui.mouse(PointerPhase::Up(PointerButton::Primary), point)
            .consumed
    );
    ui.frame(0.0);
    assert_eq!(ui.tree.focused(), Some(slider));
    assert!(
        !ui.tree
            .pseudo_state(thumb)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    assert_eq!(
        ui.tree
            .style(thumb)
            .unwrap()
            .decoration
            .map_or(0.0, |decoration| decoration.ring_width),
        0.0
    );
}
