use fret_base::{BaseRuntime, UiSurfaceRuntime};
use fret_core::{InputEvent, KeyCode, KeyStroke, diagnostics::WakeSourceKind};
use fret_data::{
    BlueprintError,
    frame::{SurfaceFrame, SurfaceFrameInput},
    patch::MountedBlueprint,
};
use fret_tooling::oracle::WakeObservation;

pub(super) struct PreviewProbe<'a> {
    pub(super) runtime: SurfaceFrame<'a>,
    pub(super) base: &'a mut BaseRuntime,
    pub(super) mounted: &'a mut MountedBlueprint,
    pub(super) input: SurfaceFrameInput,
}

impl PreviewProbe<'_> {
    fn step(&mut self) -> Result<WakeObservation, BlueprintError> {
        self.runtime.tree.tick_caret(self.input.delta_seconds);
        let runtime = SurfaceFrame {
            tree: self.runtime.tree,
            store: self.runtime.store,
            text: self.runtime.text,
            paint_cache: self.runtime.paint_cache,
            draw_list: self.runtime.draw_list,
        };
        let frame =
            UiSurfaceRuntime::new(runtime, self.base).step(self.input, [&mut *self.mounted])?;
        let observed = WakeObservation::capture(
            self.runtime.tree,
            self.input.root,
            frame.repainted,
            frame.motion_busy,
        );
        // As on-demand hosts do, consume the request after presentation. The
        // observation must keep the request even though the tree no longer does.
        let _ = self.runtime.tree.take_anim_frame_request();
        Ok(observed)
    }

    pub(super) fn settle(
        &mut self,
        warmup: u32,
    ) -> Result<(WakeObservation, WakeObservation), BlueprintError> {
        const SETTLING_FRAMES: u32 = 120;
        let mut previous = self.step()?;
        let mut current = self.step()?;
        for frame in 2..SETTLING_FRAMES {
            if frame >= warmup
                && !current.repainted
                && !current.motion_busy
                && current
                    .sources
                    .iter()
                    .all(|source| source.source == WakeSourceKind::CaretBlink)
            {
                break;
            }
            previous = current;
            current = self.step()?;
        }
        Ok((previous, current))
    }

    pub(super) fn focus(&mut self, key: Option<&str>) -> bool {
        let root = self.input.root;
        let tree = &mut self.runtime.tree;
        let target = key.and_then(|key| tree.find_by_key(root, key));
        if key.is_some() && target.is_none() {
            return false;
        }
        let mut visited = std::collections::HashSet::new();
        loop {
            let stroke = KeyStroke::logical(KeyCode::Tab, Default::default());
            let _ = tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false,
                },
                Default::default(),
            );
            let _ = tree.dispatch(root, InputEvent::KeyUp { stroke }, Default::default());
            let Some(current) = tree.focused() else {
                return false;
            };
            if target.is_none_or(|target| current == target) {
                return tree.focus_visible();
            }
            if !visited.insert(current) {
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fret_core::{UiTree, layout::ViewportMetrics, paint::PaintCache, text::TextLayoutCache};
    use fret_data::{DataStore, parse_blueprint};
    use fret_render::DrawList;
    use fret_tooling::oracle::{OracleVerdict, inspect_idle};

    use super::*;

    #[test]
    fn samples_frame_requests_before_consuming_them() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = parse_blueprint("@fret(1)\ntemplate Main { box {} }\n")
            .unwrap()
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let root = mounted.root();
        let mut probe = PreviewProbe {
            runtime: SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut TextLayoutCache::new(),
                paint_cache: &mut PaintCache::new(),
                draw_list: &mut DrawList::new(),
            },
            base: &mut BaseRuntime::default(),
            mounted: &mut mounted,
            input: SurfaceFrameInput::new(root, ViewportMetrics::new([100.0, 100.0]), 1.0, 0.016),
        };
        probe.settle(3).unwrap();
        probe.runtime.tree.request_anim_frame(root);
        let previous = probe.step().unwrap();
        assert!(!probe.runtime.tree.has_anim_frame_request());
        probe.runtime.tree.request_anim_frame(root);
        let current = probe.step().unwrap();
        assert_eq!(
            inspect_idle(&previous, current).verdict,
            OracleVerdict::Fail
        );
        let (previous, current) = probe.settle(3).unwrap();
        assert_eq!(
            inspect_idle(&previous, current).verdict,
            OracleVerdict::Pass
        );
    }
}
