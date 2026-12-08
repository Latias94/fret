use super::super::window_seam::tests::FakeWindow;
use super::PlatformWindowSeam;
use super::{CaretClock, HostedSurface, ImeCache, ImeTarget, ImeUpdate, SurfaceCoordinates};
use crate::SurfaceId;
use crate::session::{
    input::{ime_input, surface_input, surface_input_after_intercept},
    key::input_modifiers,
};
use fret_core::input::PointerPhase;
use fret_core::text::TextLayoutCache;
use fret_core::{
    ImePurpose, ImeQuery, InputEvent, InputOrigin, KeyCode, KeyStroke, NodeKind, NodeStyle,
    PointerButton, PointerId, UiTree, Utf16Range,
};
use fret_render::Rect;
use std::time::{Duration, Instant};
use winit::{event::Ime, keyboard::ModifiersState};

fn editor() -> (HostedSurface, TextLayoutCache) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("alpha beta".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    ui.layout(
        SurfaceCoordinates::new([240, 60], 1.0, 1.0).surface(),
        &mut text,
    );
    (ui, text)
}

#[test]
fn native_ime_sends_only_changes_to_the_window() {
    use ImeUpdate::{CursorArea, Disable, Enable};
    let mut cache = ImeCache::default();
    let query = ImeQuery {
        node: Default::default(),
        cursor_area: Rect::new(4.0, 8.0, 1.0, 12.0),
        purpose: ImePurpose::Password,
        marked_range_utf16: None,
    };
    let sync = |cache: &mut ImeCache, query, zoom| {
        let mut calls = Vec::new();
        let mapping = SurfaceCoordinates::new([240, 80], 1.0, zoom).mapping();
        cache.sync_for_window(query, mapping, |call| {
            calls.push(call);
            true
        });
        calls
    };

    assert!(sync(&mut cache, None, 1.0).is_empty());
    assert!(sync(&mut cache, Some(query.clone()), 1.0).is_empty());
    assert!(sync(&mut cache, Some(query.clone()), 1.0).is_empty());

    let query = ImeQuery {
        purpose: ImePurpose::Normal,
        ..query
    };
    assert_eq!(
        sync(&mut cache, Some(query.clone()), 1.0),
        [Enable([4.0, 8.0, 1.0, 12.0])]
    );
    let zoomed = CursorArea([8.0, 16.0, 2.0, 24.0]);
    assert_eq!(sync(&mut cache, Some(query.clone()), 2.0), [zoomed]);
    assert!(sync(&mut cache, Some(query.clone()), 2.0).is_empty());

    let query = ImeQuery {
        cursor_area: Rect::new(6.0, 8.0, 1.0, 12.0),
        ..query
    };
    let moved = [12.0, 16.0, 2.0, 24.0];
    assert_eq!(
        sync(&mut cache, Some(query.clone()), 2.0),
        [CursorArea(moved)]
    );
    assert_eq!(sync(&mut cache, None, 2.0), [Disable]);
    assert!(sync(&mut cache, None, 2.0).is_empty());
    assert_eq!(
        sync(&mut cache, Some(query.clone()), 2.0),
        [Enable([12.0, 16.0, 2.0, 24.0])]
    );
    assert!(cache.invalidate_cursor_area());
    assert_eq!(
        sync(&mut cache, Some(query.clone()), 2.0),
        [CursorArea(moved)]
    );
    assert!(sync(&mut cache, Some(query.clone()), 2.0).is_empty());

    let coordinates = SurfaceCoordinates::new([200, 100], 2.0, 1.0).with_policy(
        fret_core::UiScalePolicy::ContainAspect {
            reference: [100.0, 100.0],
        },
        fret_core::UiScaleSnap::Continuous,
    );
    let mut calls = Vec::new();
    cache.sync_for_window(Some(query), coordinates.mapping(), |call| {
        calls.push(call);
        true
    });
    assert_eq!(calls, [CursorArea([28.0, 4.0, 0.5, 6.0])]);
}

#[test]
fn native_ime_candidate_area_tracks_nested_scroll_and_transforms_at_each_dpi() {
    use fret_core::{
        FocusMode, Transform2d,
        layout::{FlexDirection, Length, Overflow},
        text::TextVerticalAlign,
    };
    use winit::dpi::{LogicalPosition, LogicalSize};

    // The 8px editor clips its empty caret to a 1px by 8px content rect.
    // The local transforms produce [52, 60, 4, 24] in surface coordinates.
    // Scrolling moves it to [44, 44],
    // and the editor's second translation moves it to [48, 52].
    for (dpi, pixels, [initial, scrolled, transformed]) in [
        (
            1.0,
            [200, 160],
            [[52, 60, 4, 24], [44, 44, 4, 24], [48, 52, 4, 24]],
        ),
        (
            1.25,
            [250, 200],
            [[65, 75, 5, 30], [55, 55, 5, 30], [60, 65, 5, 30]],
        ),
        (
            1.5,
            [300, 240],
            [[78, 90, 6, 36], [66, 66, 6, 36], [72, 78, 6, 36]],
        ),
        (
            2.0,
            [400, 320],
            [[104, 120, 8, 48], [88, 88, 8, 48], [96, 104, 8, 48]],
        ),
    ] {
        let platform = FakeWindow::with_geometry(pixels, dpi);
        let coordinates = platform.coordinates(1.0);
        let mut tree = UiTree::new();
        let fixed_box = |width, height| {
            NodeStyle::default().with(|style| {
                style.width = Length::Px(width);
                style.height = Length::Px(height);
                style.flex_shrink = 0.0;
            })
        };
        let root = tree.spawn(
            NodeKind::Box,
            fixed_box(200.0, 160.0).with(|style| {
                style.flex_direction = FlexDirection::Column;
                style.overflow_y = Overflow::Scroll;
                style.padding.left = Some(Length::Px(16.0));
                style.padding.top = Length::Px(16.0);
            }),
        );
        let inner = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed_box(104.0, 96.0).with(|style| {
                    style.flex_direction = FlexDirection::Column;
                    style.overflow_x = Overflow::Scroll;
                    style.overflow_y = Overflow::Scroll;
                }),
            )
            .unwrap();
        let editor = tree
            .spawn_child(
                inner,
                NodeKind::Text("".into()),
                fixed_box(80.0, 8.0).with(|style| {
                    style.focus_mode = FocusMode::All;
                    style.margin.left = Some(Length::Px(24.0));
                    style.margin.top = Length::Px(20.0);
                }),
            )
            .unwrap();
        tree.spawn_child(root, NodeKind::Box, fixed_box(24.0, 160.0))
            .unwrap();
        tree.spawn_child(inner, NodeKind::Box, fixed_box(144.0, 108.0))
            .unwrap();
        tree.node_mut(inner)
            .unwrap()
            .set_transform(Transform2d {
                origin: [0.0; 2],
                translate: [8.0, 4.0],
                scale: [1.0, 2.0],
                ..Default::default()
            })
            .unwrap();
        let editor_transform = Transform2d {
            origin: [0.0; 2],
            translate: [4.0, 0.0],
            scale: [4.0, 1.5],
            ..Default::default()
        };
        tree.node_mut(editor)
            .unwrap()
            .set_transform(editor_transform)
            .unwrap();
        tree.set_text_input(editor, Some(Default::default()));
        assert!(tree.set_text_vertical_align(editor, Some(TextVerticalAlign::Top)));
        assert!(tree.set_focus_in(root, editor));
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut text = TextLayoutCache::new();
        ui.layout(coordinates.surface(), &mut text);

        let mut ime = ImeCache::default();
        let mut settle = |ui: &HostedSurface| {
            ime.settle_target(
                Some((SurfaceId::ROOT, ui)),
                ui.tree.ime_query(root, &mut text),
                coordinates.mapping(),
                &platform,
            );
            std::mem::take(&mut *platform.ime.borrow_mut())
        };
        let physical = |[x, y, width, height]: [f64; 4]| {
            let position = LogicalPosition::new(x, y).to_physical::<i32>(dpi);
            let size = LogicalSize::new(width, height).to_physical::<i32>(dpi);
            [position.x, position.y, size.width, size.height]
        };
        let updates = settle(&ui);
        let [ImeUpdate::Enable(area), ImeUpdate::Surrounding { .. }] = updates.as_slice() else {
            panic!("DPI {dpi}: expected IME enable and surrounding text, got {updates:?}");
        };
        assert_eq!(physical(*area), initial, "DPI {dpi}, initial area");
        let assert_area = |updates: Vec<ImeUpdate>, expected| {
            let [ImeUpdate::CursorArea(area)] = updates.as_slice() else {
                panic!("DPI {dpi}: expected CursorArea {expected:?}, got {updates:?}");
            };
            assert_eq!(physical(*area), expected, "DPI {dpi}");
        };

        assert!(ui.tree.set_scroll_offset(root, [0.0, 8.0]));
        assert!(ui.tree.set_scroll_offset(inner, [8.0, 4.0]));
        assert_area(settle(&ui), scrolled);
        ui.tree
            .node_mut(editor)
            .unwrap()
            .set_transform(Transform2d {
                translate: [8.0, 4.0],
                ..editor_transform
            })
            .unwrap();
        assert_area(settle(&ui), transformed);

        let scale = coordinates.mapping().scale();
        assert!(ui.tree.set_scroll_offset(inner, [8.0 - 0.25 / scale, 4.0]));
        assert!(settle(&ui).is_empty(), "DPI {dpi}, same physical pixel");
        assert!(ui.tree.set_scroll_offset(inner, [8.0 - 1.0 / scale, 4.0]));
        let mut next_pixel = transformed;
        next_pixel[0] += 1;
        assert_area(settle(&ui), next_pixel);
        assert!(settle(&ui).is_empty(), "DPI {dpi}, unchanged area");
    }
}

#[test]
fn native_ime_fences_events_when_the_editor_changes_in_the_same_pane() {
    let mut tree = UiTree::new();
    let first = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mapping = SurfaceCoordinates::new([240, 60], 1.0, 1.0).mapping();
    let mut cache = ImeCache::default();
    let sync = |cache: &mut ImeCache, node, x| {
        let mut updates = Vec::new();
        cache.sync_target(
            Some(ImeTarget {
                surface: SurfaceId::ROOT,
                tree: tree.id(),
                node,
                identity: tree.semantics_id(node),
                focus_revision: 0,
                epoch: 0,
            }),
            Some(ImeQuery {
                node,
                cursor_area: Rect::new(x, 8.0, 1.0, 12.0),
                purpose: ImePurpose::Normal,
                marked_range_utf16: None,
            }),
            mapping,
            |update| {
                updates.push(update);
                true
            },
        );
        updates
    };
    let preedit = Ime::Preedit("中".into(), Some((0, 3)));
    let commit = Ime::Commit("中".into());

    assert_eq!(
        sync(&mut cache, first, 4.0),
        [ImeUpdate::Enable([4.0, 8.0, 1.0, 12.0])]
    );
    assert!(cache.accepts_event(&Ime::Enabled));
    assert!(cache.accepts_event(&preedit));

    assert_eq!(
        sync(&mut cache, second, 4.0),
        [ImeUpdate::Disable, ImeUpdate::Enable([4.0, 8.0, 1.0, 12.0])]
    );
    assert!(!cache.accepts_event(&preedit));
    assert!(!cache.accepts_event(&commit));
    assert!(!cache.accepts_event(&Ime::Disabled));
    assert!(cache.accepts_event(&Ime::Enabled));
    assert!(cache.accepts_event(&preedit));
    assert!(sync(&mut cache, second, 4.0).is_empty());

    assert_eq!(
        sync(&mut cache, second, 12.0),
        [ImeUpdate::CursorArea([12.0, 8.0, 1.0, 12.0])]
    );
    assert!(sync(&mut cache, second, 12.0).is_empty());
    assert!(cache.accepts_event(&commit));
}

#[test]
fn native_ime_clamps_empty_cursor_height_and_debounces_subpixel_jitter() {
    use ImeUpdate::{CursorArea, Disable, Enable};
    let mut cache = ImeCache::default();
    let query = |x, purpose| ImeQuery {
        node: Default::default(),
        cursor_area: Rect::new(x, 8.0, 0.0, 0.0),
        purpose,
        marked_range_utf16: None,
    };
    let mut sync = |query| {
        let mut updates = Vec::new();
        cache.sync(Some(query), 2.0, |update| {
            updates.push(update);
            true
        });
        updates
    };
    assert_eq!(
        sync(query(4.0, ImePurpose::Normal)),
        [Enable([2.0, 4.0, 0.0, 0.5])]
    );
    assert!(sync(query(4.75, ImePurpose::Normal)).is_empty());
    assert_eq!(
        sync(query(5.0, ImePurpose::Normal)),
        [CursorArea([2.5, 4.0, 0.0, 0.5])]
    );
    assert_eq!(sync(query(5.0, ImePurpose::Password)), [Disable]);
    assert!(sync(query(6.0, ImePurpose::Password)).is_empty());
}

#[test]
fn native_ime_reopens_the_same_editor_and_fences_the_retired_composition() {
    let (mut ui, mut text) = editor();
    let node = ui.root;
    let surface = SurfaceId::ROOT;
    let mapping = SurfaceCoordinates::new([240, 60], 1.0, 1.0).mapping();
    let mut cache = ImeCache::default();
    let mut settle = |cache: &mut ImeCache, ui: &HostedSurface| {
        let mut updates = Vec::new();
        cache.sync_target(
            ImeTarget::current(surface, ui),
            ui.tree.ime_query(node, &mut text),
            mapping,
            |update| {
                updates.push(update);
                true
            },
        );
        updates
    };
    let commit = Ime::Commit("日本語".into());
    let preedit = Ime::Preedit("かな".into(), None);
    settle(&mut cache, &ui);
    assert!(cache.accepts_event(&Ime::Enabled));

    assert!(cache.accepts_event(&Ime::Disabled));
    let target = cache.target.unwrap();
    cache.native_disabled(target);
    assert!(!cache.accepts_event(&Ime::Disabled));
    assert!(matches!(
        settle(&mut cache, &ui).as_slice(),
        [ImeUpdate::Enable(_)]
    ));
    assert!(settle(&mut cache, &ui).is_empty());
    assert!(cache.accepts_event(&commit));

    assert!(cache.accepts_event(&preedit));
    surface_input(&mut ui, &ime_input(preedit.clone()).unwrap(), |_| None);
    assert!(cache.accepts_event(&Ime::Disabled));
    assert!(ui.tree.discard_text_preedit(node, node));
    let reopened = ImeTarget::current(surface, &ui).unwrap();
    assert_ne!(reopened, target);
    cache.native_disabled(reopened);
    assert!(!cache.accepts_event(&commit));
    assert!(!cache.accepts_event(&Ime::Preedit(String::new(), None)));
    assert!(cache.accepts_event(&preedit));
    assert!(cache.accepts_event(&commit));
}

#[test]
fn native_escape_after_a_preedit_clear_and_redraw_retires_the_pending_commit() {
    let (mut ui, mut text) = editor();
    let node = ui.root;
    let surface = SurfaceId::ROOT;
    let mapping = SurfaceCoordinates::new([240, 60], 1.0, 1.0).mapping();
    let mut cache = ImeCache::default();
    let mut settle = |cache: &mut ImeCache, ui: &HostedSurface| {
        cache.sync_target(
            ImeTarget::current(surface, ui),
            ui.tree.ime_query(node, &mut text),
            mapping,
            |_| true,
        );
    };
    settle(&mut cache, &ui);
    assert!(cache.accepts_event(&Ime::Enabled));
    let target = cache.target.unwrap();
    let now = Instant::now();
    let clear = Ime::Preedit(String::new(), None);
    surface_input(
        &mut ui,
        &ime_input(Ime::Preedit("かな".into(), None)).unwrap(),
        |_| None,
    );
    assert!(cache.accepts_event(&clear));
    cache.escape.observe(target, &clear, true, now, "windows");
    surface_input(&mut ui, &ime_input(clear).unwrap(), |_| None);
    assert_eq!(ui.tree.marked_range_utf16(node), None);
    assert!(ui.tree.text_commit_is_ime(node));

    for _ in 0..3 {
        let _ = ui.tree.tick_animations(0.05);
        settle(&mut cache, &ui);
    }
    let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
    let press = InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    };
    let after_redraw = now + Duration::from_millis(150);
    assert!(cache.owns_key(surface, &mut ui, &press, after_redraw));
    assert_ne!(ImeTarget::current(surface, &ui), Some(target));
    assert!(!ui.tree.text_commit_is_ime(node));
    settle(&mut cache, &ui);
    assert!(!cache.accepts_event(&Ime::Commit("stale".into())));
    assert!(cache.owns_key(
        surface,
        &mut ui,
        &InputEvent::KeyUp { stroke },
        after_redraw
    ));
    assert!(!cache.owns_key(surface, &mut ui, &press, after_redraw));
    assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "alpha beta");
}

#[test]
fn native_ime_disabled_keeps_the_forwarded_confirm_key_owned() {
    for os in ["windows", "linux", "macos"] {
        let (mut ui, mut text) = editor();
        let node = ui.root;
        let surface = SurfaceId::ROOT;
        let submit = fret_core::ActionId(1);
        ui.tree
            .set_event_actions(node, &[(fret_core::EventKind::Submit, submit)]);
        let mut cache = ImeCache::default();
        cache.sync_target(
            ImeTarget::current(surface, &ui),
            ui.tree.ime_query(node, &mut text),
            SurfaceCoordinates::new([240, 60], 1.0, 1.0).mapping(),
            |_| true,
        );
        assert!(cache.accepts_event(&Ime::Enabled));
        for event in [
            Ime::Preedit("かな".into(), None),
            Ime::Preedit(String::new(), None),
            Ime::Commit("仮名".into()),
        ] {
            assert!(cache.accepts_event(&event));
            surface_input(&mut ui, &ime_input(event).unwrap(), |_| None);
        }
        assert!(cache.accepts_event(&Ime::Disabled));
        cache.disable_editor(cache.target.unwrap(), &mut ui, os);

        let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
        let enter = InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        };
        let response = surface_input(&mut ui, &enter, |_| None);
        assert_eq!(response.ime_owned, os != "macos", "{os}");
        let submits = |action: &fret_core::UiAction| matches!(action, fret_core::UiAction::Trigger { action, .. } if *action == submit);
        assert_eq!(
            ui.tree.drain_actions().any(|action| submits(&action)),
            os == "macos",
            "{os}"
        );
        if os != "macos" {
            assert!(surface_input(&mut ui, &InputEvent::KeyUp { stroke }, |_| None).ime_owned);
            assert!(!surface_input(&mut ui, &enter, |_| None).ime_owned);
            assert!(
                ui.tree.drain_actions().any(|action| submits(&action)),
                "{os}"
            );
        }
    }
}

#[test]
fn native_ime_restores_the_same_candidate_area_after_refocus() {
    let (mut ui, mut text) = editor();
    assert!(ui.tree.set_text_selection_utf16(ui.root, [2, 5]));
    let mut cache = ImeCache::default();
    let mut sync = |ui: &HostedSurface| {
        let mut calls = Vec::new();
        let query = ui.tree.ime_query(ui.root, &mut text);
        cache.sync(query, 1.0, |call| {
            calls.push(call);
            true
        });
        calls
    };
    let first = sync(&ui);
    assert!(matches!(first.as_slice(), [ImeUpdate::Enable(_)]));

    surface_input(&mut ui, &InputEvent::WindowFocus(false), |_| None);
    assert_eq!(sync(&ui), [ImeUpdate::Disable]);
    assert!(sync(&ui).is_empty());
    assert_eq!(
        ui.tree.selected_range_utf16(ui.root),
        Some(Utf16Range::new(2, 5))
    );

    surface_input(&mut ui, &InputEvent::WindowFocus(true), |_| None);
    assert_eq!(sync(&ui), first);
}

#[cfg(feature = "backend-cpu")]
impl crate::session::driver::Driver<()> {
    pub(in crate::session) fn native_dock_ime(
        events: &dyn winit::event_loop::ActiveEventLoop,
        proxy: &crate::session::HostEventProxy,
    ) {
        use crate::session::{HostApp, HostCommand, driver::Driver};
        use crate::{HostWindowId, SurfaceId};
        use dockspace::{DockLayout, DockNode, ItemId};
        use fret_core::{
            CommitPolicy, PathId, UiScalePolicy, WriteBinding, behaviors::KeepLifecycle,
        };
        use winit::event::{Ime, WindowEvent};

        const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
        const DOCUMENT: SurfaceId = SurfaceId::ROOT;
        const OTHER: SurfaceId = SurfaceId(2);

        struct App;
        impl HostApp for App {
            fn on_error(&mut self, window: HostWindowId, error: &str) {
                panic!("{window:?}: {error}");
            }
        }

        fn assert_cursor_area(driver: &mut Driver<App>) -> [f64; 4] {
            let window = &driver.session.windows[&PRIMARY];
            let pane = window.pane_placement.unwrap();
            let mapping = window.input_mapping();
            let ui = &driver.session.surfaces[&DOCUMENT].0;
            let local = ui
                .tree
                .ime_query(ui.root, &mut driver.session.text)
                .unwrap()
                .cursor_area;
            let physical = mapping
                .physical_rect(local.translated([pane.layout_bounds.x, pane.layout_bounds.y]));
            let expected = [
                physical.x,
                physical.y,
                physical.width,
                physical.height.max(1.0),
            ]
            .map(|value| f64::from(value) / f64::from(mapping.dpi()));
            let actual = window
                .ime
                .last_sent_ime_area
                .map(super::ImeArea::window_logical)
                .expect("native candidate area");
            for (sent, expected) in actual.into_iter().zip(expected) {
                assert!(
                    (sent - expected).abs() <= f64::from(mapping.dpi()).recip(),
                    "{actual:?} should match {expected}"
                );
            }
            actual
        }

        let (mut ui, _) = editor();
        let (node, tree_id) = (ui.root, ui.tree.id());
        ui.tree.set_write_bindings(
            node,
            &[(
                "value".into(),
                WriteBinding {
                    path: PathId(1),
                    commit: CommitPolicy::Enter,
                },
            )],
        );
        let mut session = Driver::<App>::native_test_session(ui);
        session.config.ui_scale_policy = UiScalePolicy::ContainAspect {
            reference: [640.0, 360.0],
        };
        let text = session.text_cache_mut();
        assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        assert!(
            text.register_font_bytes(include_bytes!(
                "../../../fret-wgpu/tests/fixtures/atlas_cjk.otf"
            )) > 0
        );
        assert!(session.add_tab(OTHER, editor().0, KeepLifecycle::Keep));
        session
            .set_dockspace(DockLayout::single(DockNode::tabs([
                ItemId::new(DOCUMENT.0),
                ItemId::new(OTHER.0),
            ])))
            .unwrap();
        let mut driver = Driver::open_native_test_window(session, App, events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        if driver.session.windows[&PRIMARY].active != Some(DOCUMENT) {
            let pane = driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .placement(DOCUMENT)
                .unwrap();
            driver.native_test_move(
                events,
                [pane.layout_bounds.x + 8.0, pane.layout_bounds.y + 8.0],
            );
            driver.native_test_button(events, winit::event::ElementState::Pressed);
            driver.native_test_button(events, winit::event::ElementState::Released);
        }
        driver.native_test_event(events, PRIMARY, WindowEvent::Focused(true));
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let ui = &mut driver.session.surfaces.get_mut(&DOCUMENT).unwrap().0;
        assert!(ui.tree.set_text_selection_utf16(node, [10, 10]));
        driver.native_test_event(events, PRIMARY, WindowEvent::Ime(Ime::Enabled));
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::Ime(Ime::Commit(" draft".into())),
        );
        let ui = &mut driver.session.surfaces.get_mut(&DOCUMENT).unwrap().0;
        assert!(ui.tree.set_text_selection_utf16(node, [5, 0]));
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::Ime(Ime::Preedit("中午".into(), Some((3, 6)))),
        );
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let before = driver.session.windows[&PRIMARY].pane_placement.unwrap();
        let old_area = assert_cursor_area(&mut driver);
        assert_eq!(
            driver.session.surfaces[&DOCUMENT]
                .0
                .tree
                .marked_range_utf16(node),
            Some(Utf16Range::new(0, 2))
        );

        driver.native_test_command(events, HostCommand::FloatPane(DOCUMENT));
        driver.native_test_command(
            events,
            HostCommand::Zoom {
                window: PRIMARY,
                factor: 0.75,
            },
        );
        assert!(
            driver
                .drop_native_dock_candidate(events)
                .contains(&DOCUMENT)
        );
        assert_eq!(
            driver.session.windows[&PRIMARY].pane_placement,
            Some(before)
        );
        assert_eq!(
            driver.session.windows[&PRIMARY]
                .ime
                .last_sent_ime_area
                .map(super::ImeArea::window_logical),
            Some(old_area)
        );

        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let floating = driver.session.windows[&PRIMARY].pane_placement.unwrap();
        assert_ne!(floating.layout_bounds, before.layout_bounds);
        let ui = &driver.session.surfaces[&DOCUMENT].0;
        assert_eq!(ui.tree.id(), tree_id);
        assert_eq!(ui.tree.focused(), Some(node));
        assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "中午 beta draft");
        assert_eq!(
            ui.tree.selected_range_utf16(node),
            Some(Utf16Range::new(1, 2))
        );
        assert_eq!(
            ui.tree.marked_range_utf16(node),
            Some(Utf16Range::new(0, 2))
        );
        let floating_area = assert_cursor_area(&mut driver);
        assert_ne!(floating_area, old_area);

        driver.native_test_command(events, HostCommand::DockPane(DOCUMENT));
        assert!(
            driver
                .drop_native_dock_candidate(events)
                .contains(&DOCUMENT)
        );
        assert_eq!(
            driver.session.windows[&PRIMARY]
                .ime
                .last_sent_ime_area
                .map(super::ImeArea::window_logical),
            Some(floating_area)
        );
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::Ime(Ime::Commit("中文".into())),
        );
        let ui = &driver.session.surfaces[&DOCUMENT].0;
        assert_eq!(ui.tree.id(), tree_id);
        assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "中文 beta draft");
        assert!(ui.tree.marked_range_utf16(node).is_none());
        assert_eq!(
            driver.session.windows[&PRIMARY].pane_placement,
            Some(floating)
        );
        assert_eq!(
            driver.session.windows[&PRIMARY]
                .ime
                .last_sent_ime_area
                .map(super::ImeArea::window_logical),
            Some(floating_area)
        );
    }
}

#[test]
fn native_clock_schedules_only_the_next_caret_change() {
    let (mut ui, _) = editor();
    let start = Instant::now();
    let mut clock = CaretClock::new(start);
    let (changed, deadline) = clock.tick_for_wait(&mut ui, start);
    assert!(!changed);
    let first = deadline.unwrap();
    assert!(first > start);

    let redraw = start + (first - start) / 3;
    assert!(!clock.tick(&mut ui, redraw));
    let (changed, deadline) = clock.tick_for_wait(&mut ui, redraw);
    assert!(!changed);
    let deadline = deadline.unwrap();
    assert!(deadline.max(first) - deadline.min(first) < Duration::from_micros(1));

    let wake = first + Duration::from_millis(1);
    let (changed, deadline) = clock.tick_for_wait(&mut ui, wake);
    assert!(changed);
    assert!(deadline.unwrap() > wake);
    assert!(!clock.tick(&mut ui, wake));

    ui.tree.set_reduced_motion(true);
    assert_eq!(clock.tick_for_wait(&mut ui, wake), (false, None));
    ui.tree.set_reduced_motion(false);
    let response = surface_input_after_intercept(
        &mut ui,
        &InputEvent::WindowFocus(false),
        InputOrigin::Real,
        true,
        |_| None,
    )
    .unwrap();
    assert!(response.consumed);
    assert_eq!(
        clock.tick_for_wait(&mut ui, wake + Duration::from_secs(10)),
        (false, None)
    );
}

#[test]
fn native_clock_expires_idle_clicks_and_native_shift_extends_selection() {
    let (mut ui, mut text) = editor();
    let mut point_for = |ui: &HostedSurface, index| {
        let rect = ui
            .tree
            .bounds_for_range_utf16(ui.root, Utf16Range::new(index, index), &mut text)
            .unwrap();
        [rect.x, rect.y + rect.height * 0.5]
    };
    let alpha = point_for(&ui, 1);
    let beta = point_for(&ui, 7);
    let start = Instant::now();
    let mut clock = CaretClock::new(start);
    let mut click = |ui: &mut HostedSurface, elapsed: Duration, point| {
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            clock.tick(ui, start + elapsed);
            surface_input(ui, &phase.at(PointerId::Mouse, point), |_| None);
        }
        ui.tree.selected_range_utf16(ui.root).unwrap()
    };

    assert_eq!(click(&mut ui, Duration::ZERO, alpha), Utf16Range::new(1, 1));
    assert_eq!(
        click(&mut ui, Duration::from_millis(120), alpha),
        Utf16Range::new(0, 5)
    );
    assert_eq!(
        click(&mut ui, Duration::from_secs(2), alpha),
        Utf16Range::new(1, 1)
    );
    ui.tree
        .set_input_modifiers(input_modifiers(ModifiersState::SHIFT.into()));
    assert_eq!(
        click(&mut ui, Duration::from_secs(3), beta),
        Utf16Range::new(1, 7)
    );
}
