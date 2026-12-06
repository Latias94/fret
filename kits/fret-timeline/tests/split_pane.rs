mod support;

use fret_render::{DrawCmd, Rect};
use fret_test::{Finder, golden::CpuGoldenRenderer};
use support::{HEIGHT, NARROW, SplitScene, WIDE};

#[test]
fn split_pane_container_switches_toolbar_and_inspector_and_settles() {
    let mut scene = SplitScene::new(WIDE);
    let panes = ["dope-sheet", "curve-editor"].map(|key| scene.node(key));
    let mut cpu = CpuGoldenRenderer::default();
    for width in [WIDE, NARROW, WIDE] {
        let [dope, curve] = scene.settle(width);
        assert_eq!(
            ["dope-sheet", "curve-editor"].map(|key| scene.node(key)),
            panes
        );
        assert_eq!([dope.x, dope.width], [curve.x, curve.width]);
        let inspector = scene.tester.tree.bounds(scene.node("inspector")).unwrap();
        let time = scene
            .tester
            .tree
            .bounds(scene.node("time-readout"))
            .unwrap();
        let title = scene.tester.tree.bounds(scene.node("title")).unwrap();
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
    assert!(
        scene
            .tester
            .base
            .control(scene.node("split-panes"))
            .is_some()
    );
    scene
        .tester
        .drag(&Finder::Key("pane-divider"), [0.0, -34.0], true)
        .unwrap();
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
