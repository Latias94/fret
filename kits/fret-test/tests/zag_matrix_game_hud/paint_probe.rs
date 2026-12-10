use fret_core::{NodeId, paint::inspect_text_runs};
use fret_test::FretTester;
use fret_tooling::oracle::{
    OracleVerdict, TextScaleSample, inspect_text_scale_overlay_tail_glyphs,
};

pub(super) fn assert_full_ink(ui: &mut FretTester, expected: &[(NodeId, &str)], scale: f32) {
    let mut text = std::mem::take(ui.text_cache());
    let mut counts = vec![0; expected.len()];
    inspect_text_runs(
        &ui.tree,
        ui.root(),
        &mut text,
        ui.draw_list(),
        ui.scale_factor(),
        |node, run, _| {
            if let Some(index) = expected.iter().position(|(target, _)| *target == node) {
                counts[index] += run.glyphs.len();
                if ui.tree.is_text_selectable(node) {
                    assert!(
                        run.glyphs.iter().all(|glyph| {
                            run.reaches_clip(fret_render::Rect::new(
                                glyph.x + run.offset[0],
                                glyph.y + run.offset[1] - 1.0,
                                1.0,
                                1.0,
                            ))
                        }),
                        "{} at {scale}x has a glyph outside the scrollport",
                        expected[index].1
                    );
                }
            }
        },
    );
    let sample = TextScaleSample::capture(
        &ui.tree,
        ui.root(),
        &mut text,
        ui.draw_list(),
        16.0 * scale,
        ui.scale_factor(),
    );
    *ui.text_cache() = text;
    for ((node, label), count) in expected.iter().zip(counts) {
        assert_eq!(count, label.chars().count(), "{label} at {scale}x");
        if !ui.tree.is_text_selectable(*node) {
            let finding = inspect_text_scale_overlay_tail_glyphs(&ui.tree, &sample, *node);
            assert_eq!(finding.verdict, OracleVerdict::Pass, "{label}: {finding:?}");
        }
    }
}

#[cfg(feature = "cpu-golden")]
pub(super) fn capture(ui: &mut FretTester, name: &str) {
    if let Some(directory) = std::env::var_os("FRET_ZAG_ARTIFACT_DIR") {
        ui.pump(std::time::Duration::ZERO).unwrap();
        fret_test::golden::CpuGoldenRenderer::default()
            .capture(ui)
            .unwrap()
            .image
            .save_png(&std::path::Path::new(&directory).join(name))
            .unwrap();
    }
}
