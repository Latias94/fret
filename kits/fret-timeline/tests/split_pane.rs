mod support;

use fret_base::PartId;
use fret_core::{Direction, Modifiers, SeatId, UiValue, layout::Length};
use fret_render::{DrawCmd, Rect};
use fret_test::{Finder, golden::CpuGoldenRenderer};
use fret_timeline::{KeyId, TimeSnapMode, TimelineMount, TimelineSelectId, TrackId};
use support::{HEIGHT, NARROW, SplitScene, WIDE};

const _: fn() = {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TimelineMount>
};

#[test]
fn split_pane_container_switches_toolbar_and_inspector_and_settles() {
    let mut scene = SplitScene::new(WIDE);
    let panes = ["dope_sheet", "curve_editor"].map(|name| scene.node(name));
    let mut cpu = CpuGoldenRenderer::default();
    for width in [WIDE, NARROW, WIDE] {
        let [dope, curve] = scene.settle(width);
        assert_eq!(
            ["dope_sheet", "curve_editor"].map(|name| scene.node(name)),
            panes
        );
        assert_eq!([dope.x, dope.width], [curve.x, curve.width]);
        let inspector = scene.tester.tree.bounds(scene.node("inspector")).unwrap();
        let time = scene
            .tester
            .tree
            .bounds(scene.node("time_readout"))
            .unwrap();
        let title = scene.tester.tree.bounds(scene.node("title")).unwrap();
        for (handle, expected) in [
            ("view_mode", "Split view"),
            ("time_text", "1.75 s  /  24 fps"),
            ("selection_count", "2 selected"),
        ] {
            assert_eq!(
                scene
                    .tester
                    .tree
                    .text_content(scene.node(handle))
                    .map(|text| text.as_str()),
                Some(expected)
            );
        }
        if width == WIDE {
            assert!(inspector.x >= dope.x + dope.width);
            assert!(time.y < title.y + title.height);
        } else {
            assert!(inspector.y >= curve.y + curve.height);
            assert!(time.y >= title.y + title.height);
        }
        let image = cpu.capture(&scene.tester).unwrap().image;
        assert_eq!(image.size(), [width, HEIGHT]);
        let color = [31, 38, 51, 255];
        assert_eq!(
            image.pixel(inspector.x as u32 + 8, inspector.y as u32 + 10),
            Some(color)
        );
        assert!(
            image
                .ink_bounds(
                    Rect::new(inspector.x + 12.0, inspector.y + 10.0, 124.0, 25.0),
                    color,
                    8
                )
                .is_some()
        );

        let playhead = scene
            .timeline
            .time_axis()
            .time_to_screen(scene.timeline.playhead()) as f32
            - 0.5;
        let list = scene.extract();
        for pane in [dope, curve] {
            assert!(list.commands().iter().any(|command| matches!(command, DrawCmd::SdfQuad { bounds, fill, .. }
                if bounds.x == playhead && bounds.y == pane.y && bounds.height == pane.height && *fill == scene.renderer.style.playhead)));
        }
        let (mesh, batches) =
            scene
                .renderer
                .curve_strokes(&scene.timeline, curve, f64::from(dope.height), 1.0);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].indices.start, 0);
        assert_eq!(batches[0].indices.end, batches[1].indices.start);
        assert_eq!(batches[1].indices.end as usize, mesh.indices.len());
        assert!(
            mesh.indices
                .iter()
                .all(|&index| (index as usize) < mesh.vertices.len())
        );
        assert!(
            mesh.vertices
                .iter()
                .all(|vertex| vertex.position.into_iter().all(f32::is_finite))
        );
    }
    let [dope, curve] = scene.bounds();
    let base = &scene.tester.base;
    let root = scene.node("split_panes");
    let split = base.state(base.control(root).unwrap()).unwrap();
    let handle = split.part(PartId("handle")).unwrap();
    let divider = Finder::Label("Resize timeline panes");
    assert_eq!(divider.find(&scene.tester.snapshot()), [handle]);
    scene.tester.drag(&divider, [0.0, -34.0], true).unwrap();
    let [shorter, taller] = scene.settle(WIDE);
    assert_eq!([shorter.x, shorter.width], [taller.x, taller.width]);
    assert!(shorter.height < dope.height && taller.height > curve.height);
    let visible_end = scene
        .tester
        .store
        .find_path("timeline.visible_end")
        .unwrap();
    assert_eq!(
        scene
            .tester
            .store
            .get(visible_end)
            .and_then(|value| value.as_f64()),
        Some(4.0)
    );
}

#[test]
fn split_pane_ruler_uses_physical_x_in_rtl() {
    let mut scene = SplitScene::new(WIDE);
    scene
        .tester
        .store
        .set_system_locale(Some("ar"), Direction::Rtl);
    let [dope, curve] = scene.settle(WIDE);
    assert_eq!(scene.tester.tree.root_direction(), Direction::Rtl);
    let ruler = scene.node("ruler");
    let tree = &scene.tester.tree;
    let ruler_bounds = tree.bounds(ruler).unwrap();
    assert_eq!([ruler_bounds.x, ruler_bounds.width], [dope.x, dope.width]);
    assert_eq!(ruler_bounds.x, curve.x);
    let store = &scene.tester.store;
    let ticks = store
        .get(store.find_path("timeline.ruler").unwrap())
        .and_then(UiValue::as_list)
        .unwrap();
    let nodes = tree.children(ruler);
    assert!(nodes.len() > 2);
    assert_eq!(nodes.len(), ticks.len());
    let mut last = f32::NEG_INFINITY;
    for (node, tick) in nodes.iter().zip(ticks) {
        let Some(Length::Px(relative_x)) = tick.as_object().unwrap()["x"].as_length() else {
            panic!("expected a physical pixel offset")
        };
        let actual = tree.bounds(*node).unwrap().x;
        assert!((actual - (dope.x + relative_x)).abs() <= 0.5);
        assert!(actual > last);
        last = actual;
    }
}

#[test]
fn mounted_rows_and_ruler_allocate_nothing_during_live_key_updates() {
    let mut scene = SplitScene::new(WIDE);
    let [pane, _] = scene.settle(WIDE);
    let paths =
        ["timeline.rows", "timeline.ruler"].map(|name| scene.tester.store.find_path(name).unwrap());
    scene.timeline.set_snap_mode(TimeSnapMode::None);
    let x = scene.timeline.time_axis().time_to_screen(2.0);
    let target = TimelineSelectId::Key(TrackId(4), KeyId::Event(2));
    assert!(scene.timeline.select(
        SeatId::PRIMARY,
        target,
        Modifiers {
            ctrl: true,
            ..Default::default()
        }
    ));
    let edit = scene.timeline.begin_key_drag(target, x).unwrap();
    assert!(scene.timeline.drag_keys(edit, [x, 0.0]));
    scene
        .projection
        .publish(&scene.timeline, &mut scene.tester.store, pane);
    let revisions = paths.map(|path| scene.tester.store.revision(path));
    let (_, allocations) = fret_test::measure_allocations(|| {
        for frame in 1..=120 {
            assert!(
                scene
                    .timeline
                    .drag_keys(edit, [x + f64::from(frame) / 5.0, 0.0])
            );
            assert!(
                !scene
                    .projection
                    .publish(&scene.timeline, &mut scene.tester.store, pane)
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        paths.map(|path| scene.tester.store.revision(path)),
        revisions
    );
    let time = scene
        .timeline
        .snapshot()
        .track(TrackId(4))
        .unwrap()
        .key_position(KeyId::Event(2))
        .unwrap()[0];
    assert!((scene.timeline.time_axis().time_to_screen(time) - x - 24.0).abs() < 1e-9);
    assert!(!scene.extract().commands().is_empty());

    assert!(scene.timeline.set_playhead(1.8));
    assert!(
        scene
            .projection
            .publish(&scene.timeline, &mut scene.tester.store, pane)
    );
    assert_eq!(
        paths.map(|path| scene.tester.store.revision(path)),
        revisions
    );
    scene.tester.pump(std::time::Duration::ZERO).unwrap();
    assert_eq!(
        scene
            .tester
            .tree
            .text_content(scene.node("time_text"))
            .map(|text| text.as_str()),
        Some("1.80 s  /  24 fps")
    );
    assert!(scene.timeline.time_axis_mut().pan_by(3.0));
    assert!(
        scene
            .projection
            .publish(&scene.timeline, &mut scene.tester.store, pane)
    );
    assert_eq!(scene.tester.store.revision(paths[0]), revisions[0]);
    assert_ne!(scene.tester.store.revision(paths[1]), revisions[1]);

    let rows = scene.tester.store.get(paths[0]).unwrap().clone();
    assert!(
        scene
            .tester
            .store
            .set(paths[0], Vec::<UiValue>::new().into())
    );
    assert!(
        scene
            .projection
            .publish(&scene.timeline, &mut scene.tester.store, pane)
    );
    assert_eq!(scene.tester.store.get(paths[0]), Some(&rows));
}
