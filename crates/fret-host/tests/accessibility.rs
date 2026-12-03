#![cfg(not(target_arch = "wasm32"))]

use fret_core::EventKind;
use std::sync::Arc;

use accesskit::{Action, ActionData, ActionRequest, Node, NodeId as AccessId, TreeId, TreeUpdate};
use fret_base::BaseRuntime;
use fret_core::{
    ActionId, ChangeSource, CommitPolicy, EditMode, EditPhase, NodeId, NodeKind, NodeStyle, PathId,
    UiAction, UiTree, UiValue, WriteBinding,
    behaviors::{Layer, LayerKind},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsNode, SemanticsNumeric},
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_host::{
    a11y::{Accessibility, GraftTarget},
    dock::SurfaceId,
    session::{HostApp, HostedSurface},
};
use fret_render::{Rect, UiSurface};

fn access_id(id: NodeId) -> AccessId {
    AccessId(id.semantics_id())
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

fn request(id: NodeId, action: Action, data: Option<ActionData>) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: access_id(id),
        data,
    }
}

#[test]
fn dock_center_drop_preserves_focus_actions_and_accessibility_with_replacement_chrome() {
    use fret_core::{
        input::{PointerButton, PointerId, PointerPhase},
        layout::{LayoutPass, ViewportMetrics},
    };
    use fret_data::{DataStore, parse_blueprint};
    use fret_host::dock::{
        DockRect, Dockspace, DropTarget, DropViewport, HostWindowId, PaneHit, PointerClearance,
        PresentationReceipt,
    };

    for (source, template, id) in [
        (
            r#"template TabRail { button "Document" id=tab class="rail-tab" width=80 height=24 on-click=select; }"#,
            "TabRail",
            "tab",
        ),
        (
            r#"template PanelBar { box class="panel-bar" padding=12 {
                box class="button-wrap" { button "Document" id=entry class="panel-entry" width=120 height=36 on-click=select; }
            } }"#,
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

        let primary = HostWindowId::PRIMARY;
        let detached = HostWindowId(2);
        let base = SurfaceId::ROOT;
        let document = SurfaceId(2);
        let mut dock = Dockspace::default();
        assert!(dock.register(base, primary));
        let opening = dock.begin_presentation(document, detached).unwrap();
        assert!(
            dock.acknowledge(opening, PresentationReceipt::Presented(detached))
                .is_some()
        );
        assert!(dock.begin_drag(document));
        let bounds = DockRect::new([0.0; 2], [400.0, 300.0]);
        let viewport = DropViewport {
            window: primary,
            container: bounds,
            floating_bounds: bounds,
            pane: Some(PaneHit {
                anchor: base,
                bounds,
            }),
        };
        let center = [200.0, 150.0];
        let clearance = PointerClearance::Unobstructed;
        assert_eq!(
            dock.hover_drag(center, viewport, clearance).unwrap().target,
            Some(DropTarget::CenterTab)
        );
        let ticket = dock.drop_drag(center, viewport, clearance).unwrap();
        assert!(
            dock.acknowledge(ticket, PresentationReceipt::Presented(primary))
                .is_some()
        );
        assert_eq!(dock.active_surface(primary), Some(document));
        assert_eq!(tree.focused(), Some(tab));
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let projected = update(&mut bridge, &tree, root, &mut text);
        assert_eq!(projected.focus, access_id(tab));
        assert_eq!(
            node(&projected, access_id(tab)).role(),
            accesskit::Role::Button
        );
    }
}

#[test]
fn property_row_custom_slot_keeps_the_control_labelled() {
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    use fret_data::{DataStore, parse_blueprint};

    let source = concat!(
        include_str!("../../../registries/fret-ui-studio/themes/light.fret"),
        "\n",
        include_str!("../../../registries/fret-ui-studio/components/property_row.fret"),
        r#"
        template Inspector {
            use PropertyRow label="Exposure" {
                slot label { text "EV" id=custom-label; }
                slot control { text_input id=editor labelled-by="{label_ref}"; }
            }
        }
        "#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(fret_base::CONTROL_TAGS)
        .unwrap()
        .mount(&mut tree, &mut store, "Inspector", Default::default())
        .unwrap();
    let root = mount.root();
    let column = tree.find_by_key(root, "label-column").unwrap();
    let custom = tree.find_by_key(root, "custom-label").unwrap();
    let editor = tree.find_by_key(root, "editor").unwrap();
    assert_eq!(tree.parent(custom), Some(column));
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([300.0, 60.0])).with_text(&mut text, 1.0));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let projected = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&projected, access_id(editor)).labelled_by(),
        [access_id(column)]
    );
    assert_eq!(
        node(&projected, access_id(column)).label(),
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
    assert!(node(&snapshot, access_id(row)).supports_action(Action::ShowContextMenu));
    assert!(ui.accessibility_action(
        SurfaceId::ROOT,
        &mut SemanticHost::default(),
        &bridge,
        request(row, Action::ShowContextMenu, None),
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
                request(root, native, data)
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
        request(root, Action::Click, None)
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
        request(root, Action::Click, None)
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
    template Surface {
        box width=200 height=140 flex-direction=column {
            select default-value=One {
                button "Options" id=trigger part=trigger width=80 height=24
                box part=content flex-direction=column {
                    button "One" part=option item-key=One
                    button "Two" part=option item-key=Two
                }
            }
            button "Peer" id=peer on-click=peer width=80 height=24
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
    let click = |id| request(id, Action::Click, None);
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, click(menu)));
    assert_eq!(
        ui.tree.layers().top_overlay(ui.root).unwrap().kind,
        LayerKind::Popover
    );
    update(&mut bridge, &ui.tree, root, &mut text);
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, click(peer)));
    assert!(ui.tree.layers().top_overlay(ui.root).is_some());
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, click(menu)));
    assert!(ui.tree.layers().top_overlay(ui.root).is_none());
    assert!(
        matches!(ui.tree.pending_actions(), [UiAction::Trigger { source, .. }] if *source == peer)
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
    let mount = controls.mount(&mut tree, &mut store, fret_data::parse_blueprint(r#"
    template Surface {
        box {
            scroll_bar id=bar orientation=vertical width=140 height=100 step=40 {
                scroll_view id=viewport part=viewport width=120 height=100 scroll-axis=vertical flex-direction=column-reverse {
                    box height=200 flex-shrink=0
                }
                box part=track width=14 height=100 {
                    box id=thumb part=thumb width=14 height=12 aria-label="Scroll"
                }
            }
        }
    }
    "#).unwrap(), "Surface", Default::default()).unwrap();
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
    assert_eq!(node(&first, access_id(bar)).numeric_value(), Some(0.0));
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
            request(bar, action, None)
        ));
        assert_eq!(app.requests.pop().unwrap().numeric, Some(proposed));
        assert_eq!(ui.tree.scroll_offset(viewport), [0.0, offset]);
    }
    app.scroll_before_fallback = Some((viewport, [0.0, -60.0]));
    assert!(ui.accessibility_action(
        SurfaceId(1),
        &mut app,
        &bridge,
        request(bar, Action::Increment, None),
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
    let selection = *node(&first, access_id(field)).text_selection().unwrap();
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
                    request(field, action, data)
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
