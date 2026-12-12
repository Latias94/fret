use fret_core::DirtyFlags;
use fret_data::parse_blueprint;
use fret_test::FretTester;
use fret_tooling::oracle::{Measurements, OracleSeverity, OracleVerdict};

#[test]
fn settled_preview_reports_layout_and_paint_work_at_zero_time() {
    let mut ui = FretTester::mount(
        parse_blueprint(
            "@fret(1)\nexport component Preview() { frame(w: 80px, h: 32px, bg: #113355) }",
        )
        .unwrap(),
        "Preview",
        (100.0, 100.0),
        &[],
    )
    .unwrap();
    ui.pump_until_settled().unwrap();
    let idle = ui.inspect_preview_stability().unwrap();
    assert_eq!(idle.rule_id, "FRT-RT-014");
    assert_eq!(idle.verdict, OracleVerdict::Pass);

    for (flags, expected) in [
        (
            DirtyFlags::PAINT,
            "Frame 1 ran 0 layout passes and 1 dirty repaints",
        ),
        (
            DirtyFlags::LAYOUT | DirtyFlags::PAINT,
            "Frame 1 ran 1 layout passes and 1 dirty repaints",
        ),
    ] {
        ui.tree.mark_dirty(ui.root(), flags);
        let finding = ui.inspect_preview_stability().unwrap();
        assert_eq!(finding.rule_id, "FRT-RT-014");
        assert_eq!(finding.verdict, OracleVerdict::Fail);
        assert_eq!(finding.severity, OracleSeverity::Error);
        let Measurements::Constraints { guards } = finding.measurements else {
            panic!("missing frame evidence");
        };
        assert_eq!(guards, [expected]);
    }
    assert_eq!(
        ui.inspect_preview_stability().unwrap().verdict,
        OracleVerdict::Pass,
    );
}
