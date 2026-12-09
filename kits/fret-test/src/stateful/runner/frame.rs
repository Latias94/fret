use std::time::Duration;

use fret_core::{NodeId, UiTree, text::TextLayoutCache};
use fret_render::Rect;

use crate::FretTester;

use super::UiOp;

pub(in crate::stateful) const STEP: Duration = Duration::from_millis(16);
pub(in crate::stateful) const STORM_STEP: Duration = Duration::from_millis(8);
const MAX_FOLLOW_UP_FRAMES: usize = 4;

pub(in crate::stateful) struct FrameAudit<'a> {
    pub operation: Option<UiOp>,
    pub checked_frames: usize,
    pub checking: &'a mut dyn FnMut(Option<UiOp>, &'static str),
}

impl FrameAudit<'_> {
    pub fn at(&mut self, stage: &'static str) {
        (self.checking)(self.operation, stage);
    }

    pub fn present(&mut self, ui: &mut FretTester, dt: Duration, stage: &'static str) {
        self.present_with(ui, dt, stage, FretTester::assert_surface_invariants);
    }

    pub fn present_with(
        &mut self,
        ui: &mut FretTester,
        dt: Duration,
        stage: &'static str,
        check_surface: impl FnOnce(&mut FretTester),
    ) {
        self.present_checked(ui, dt, stage, |ui| {
            check_surface(ui);
            ui.assert_layout_equivalent();
        });
    }

    /// Completes the cold layout reference for fixture parts positioned by a controller.
    pub fn present_with_layout(
        &mut self,
        ui: &mut FretTester,
        dt: Duration,
        stage: &'static str,
        mut project: impl FnMut(&UiTree, NodeId, &mut Rect),
    ) {
        self.present_checked(ui, dt, stage, |ui| {
            ui.assert_surface_invariants();
            let mut text = TextLayoutCache::new();
            *text.font_collection_mut() = ui.text.font_collection().clone();
            for (node, mut expected) in
                ui.tree
                    .clean_layout_rects(Some(ui.root), ui.viewport, &mut text, ui.scale_factor)
            {
                project(&ui.tree, node, &mut expected);
                let actual = ui.tree.local_bounds(node).expect("laid-out node");
                let values = |rect: Rect| [rect.x, rect.y, rect.width, rect.height];
                assert!(
                    values(actual)
                        .into_iter()
                        .zip(values(expected))
                        .all(|(a, b)| (a - b).abs() <= 0.001),
                    "{stage}: layout differs for {:?}: {actual:?} vs {expected:?}",
                    ui.tree.key(node)
                );
            }
        });
    }

    fn present_checked(
        &mut self,
        ui: &mut FretTester,
        dt: Duration,
        stage: &'static str,
        check: impl FnOnce(&mut FretTester),
    ) {
        self.at(stage);
        ui.tree.admit_anim_frame_requests(ui.root());
        ui.pump(dt).expect("present the oracle surface");
        check(ui);
        self.check_edits(ui);
        self.checked_frames += 1;
    }

    pub fn check_edits(&mut self, ui: &mut FretTester) {
        if let Some(audit) = ui.replay_audit.as_mut() {
            audit.assert_gesture_claims(&ui.tree);
            audit.assert_edit_leases(&ui.tree, &ui.base);
        }
    }

    pub fn settle(&mut self, ui: &mut FretTester) {
        settle_feedback(|dt| {
            let stage = if dt.is_zero() {
                "layout follow-up"
            } else {
                "operation frame"
            };
            self.present(ui, dt, stage);
            ui.tree.has_anim_frame_request()
        });
    }
}

fn settle_feedback(mut present: impl FnMut(Duration) -> bool) {
    // Explicit redraw requests can be settled without advancing time. Retained motion and
    // controller wake leases are driven by positive time steps from the operation stream.
    for dt in std::iter::once(STEP).chain(std::iter::repeat_n(Duration::ZERO, MAX_FOLLOW_UP_FRAMES))
    {
        if !present(dt) {
            return;
        }
    }
    panic!("oracle surface kept requesting zero-dt follow-up frames");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "oracle surface kept requesting zero-dt follow-up frames")]
    fn zero_dt_feedback_remains_bounded() {
        let mut steps = 0;
        settle_feedback(|dt| {
            assert_eq!(dt, if steps == 0 { STEP } else { Duration::ZERO });
            steps += 1;
            true
        });
    }
}
