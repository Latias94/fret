use fret_base::{BaseRuntime, UiSurfaceRuntime};
use fret_core::{
    InputEvent, InputResponse, KeyCode, KeyStroke,
    paint::{PaintCache, extract_public_draw_list},
};
use fret_data::{
    BlueprintError,
    frame::{PublishedAction, PublishedBatch, SurfaceFrame, SurfaceFrameInput},
    patch::MountedBlueprint,
};
use fret_render::DrawList;
use fret_tooling::oracle::{OracleFinding, WakeObservation, presents_public_text, wake_finding};

use super::metrics::FrameWork;

pub(super) struct PreviewProbe<'a> {
    pub(super) runtime: SurfaceFrame<'a>,
    pub(super) base: &'a mut BaseRuntime,
    pub(super) mounted: &'a mut MountedBlueprint,
    pub(super) input: SurfaceFrameInput,
    pub(super) work: Option<FrameWork>,
}

pub(super) struct Settlement {
    pub sampled_frames: u32,
    pub wake: OracleFinding,
    pub idle: WakeObservation,
}

impl PreviewProbe<'_> {
    pub(super) fn extract_public(&mut self, paint: &mut PaintCache, draw: &mut DrawList) {
        extract_public_draw_list(
            self.runtime.tree,
            self.input.root,
            self.runtime.text,
            paint,
            self.input.scale_factor(),
            draw,
        );
    }

    fn surface_runtime<'a>(
        runtime: &'a mut SurfaceFrame<'_>,
        base: &'a mut BaseRuntime,
    ) -> UiSurfaceRuntime<'a> {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: runtime.tree,
                store: runtime.store,
                text: runtime.text,
                paint_cache: runtime.paint_cache,
                draw_list: runtime.draw_list,
            },
            base,
        )
    }

    fn step(&mut self) -> Result<WakeObservation, BlueprintError> {
        let root = self.input.root;
        let tree = &mut *self.runtime.tree;
        let was_dirty = tree.has_dirty_surface_visuals(root);
        let private_blink = tree.tick_caret(self.input.delta_seconds)
            && !was_dirty
            && tree
                .focused()
                .is_some_and(|node| !presents_public_text(tree, node));
        // A private caret can invalidate live paint while the public frame stays identical.
        let before = private_blink.then(|| {
            let mut paint = PaintCache::new();
            let mut draw = DrawList::new();
            self.extract_public(&mut paint, &mut draw);
            let fingerprint = draw.fingerprint();
            (paint, draw, fingerprint)
        });
        if let Some(work) = &self.work {
            work.begin_frame(self.runtime.text);
        }
        let frame = Self::surface_runtime(&mut self.runtime, self.base)
            .step(self.input, [&mut *self.mounted])?;
        if let Some(work) = &mut self.work {
            work.end_frame(self.runtime.tree, self.runtime.text, frame.repainted);
        }
        let repainted = frame.repainted
            && before.is_none_or(|(mut paint, mut draw, fingerprint)| {
                self.extract_public(&mut paint, &mut draw);
                draw.fingerprint() != fingerprint
            });
        let observed =
            WakeObservation::capture(self.runtime.tree, root, repainted, frame.motion_busy)
                .with_layout_feedback(
                    self.runtime
                        .store
                        .has_pending_layout_feedback(self.runtime.tree, root),
                );
        // As on-demand hosts do, consume the request after presentation. The
        // observation must keep the request even though the tree no longer does.
        let _ = self.runtime.tree.take_anim_frame_request();
        Ok(observed)
    }

    pub(super) fn settle(&mut self, warmup: u32) -> Result<Settlement, BlueprintError> {
        const SETTLING_FRAMES: u32 = 120;
        debug_assert!(warmup <= SETTLING_FRAMES - 2);
        let mut active = None;
        let mut previous = None;
        for frame in 1..=SETTLING_FRAMES {
            let current = self.step()?;
            if active.is_none() && current.active_redraw() {
                active = Some(current.clone());
            }
            if frame > warmup {
                if let Some(previous) = previous
                    && (current.is_quiet() || frame == SETTLING_FRAMES)
                {
                    return Ok(Settlement {
                        sampled_frames: frame - warmup,
                        idle: current.clone(),
                        wake: wake_finding(active, &previous, current),
                    });
                }
                previous = Some(current);
            }
        }
        unreachable!("the settling budget includes two observations after warmup")
    }

    pub(super) fn focus(&mut self, key: Option<&str>) -> Result<bool, BlueprintError> {
        let root = self.input.root;
        let target = key.and_then(|key| self.node_for_key(key));
        if key.is_some() && target.is_none() {
            return Ok(false);
        }
        let mut visited = std::collections::HashSet::new();
        loop {
            self.key(KeyCode::Tab)?;
            let tree = &self.runtime.tree;
            let current = tree.focused();
            if current.is_some() && target.is_none_or(|target| current == Some(target)) {
                return Ok(tree.focus_visible());
            }
            let live_layers = tree
                .surface_layers(root)
                .filter(|layer| tree.eligibility(layer.root).is_focus_eligible())
                .count();
            if !visited.insert((current, live_layers)) {
                return Ok(false);
            }
        }
    }

    pub(super) fn node_for_key(&self, key: &str) -> Option<fret_core::NodeId> {
        self.runtime
            .tree
            .find_by_key(self.input.root, key)
            .or_else(|| self.mounted.named_node(key))
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Result<(), BlueprintError> {
        self.dispatch_key(code);
        self.publish()?;
        Ok(())
    }

    pub(super) fn dispatch_key(&mut self, code: KeyCode) {
        let stroke = KeyStroke::logical(code, Default::default());
        self.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.dispatch(InputEvent::KeyUp { stroke });
    }

    pub(super) fn publish(&mut self) -> Result<Vec<PublishedAction>, BlueprintError> {
        Ok(self.publish_batch()?.actions)
    }

    pub(super) fn publish_batch(&mut self) -> Result<PublishedBatch, BlueprintError> {
        let mut batch = Self::surface_runtime(&mut self.runtime, self.base)
            .publish([&mut *self.mounted], |_, _, _, _| {})?;
        for request in batch.confirmations.drain(..) {
            self.runtime
                .store
                .resolve_confirmation(self.runtime.tree, request, false);
        }
        Ok(batch)
    }

    pub(super) fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        let response = self.base.dispatch(
            self.runtime.tree,
            self.runtime.store,
            self.input.root,
            event,
            Default::default(),
        );
        let attempts = self.runtime.tree.take_matching_dismiss_attempts(|attempt| {
            self.base
                .part_owner(attempt.root)
                .is_some_and(|owner| self.base.collection(owner.control).is_some())
        });
        for attempt in attempts {
            self.base.resolve_collection_dismissal(
                self.runtime.tree,
                self.runtime.store,
                attempt,
                true,
            );
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use fret_core::{UiTree, layout::ViewportMetrics, text::TextLayoutCache};
    use fret_data::{DataStore, parse_blueprint};
    use fret_tooling::oracle::{OracleVerdict, inspect_idle};

    use super::*;

    #[test]
    fn tab_dismisses_the_open_menu_and_continues_from_its_trigger() {
        let blueprint = parse_blueprint(
            r#"@fret(1)
component Item(...root: Props<Layout, A11y>) wraps headless::MenuItem {
    row &item(...root, h: 24px, a11y_label: "Item") { text("Item") }
}

component Popup() wraps headless::Menu {
    state open: Bool = false
    col &menu(open <=> open) @portal_host(space: .local, clip: .surface, modal: .surface) {
        row &trigger(key: "menu_button", w: 80px, h: 24px, a11y_label: "Menu") as part trigger {
            text("Menu")
        }
        col(key: "panel", w: 100px) as part content @portal(to: &menu)
            @anchor_to(&trigger, placement: .bottom_start, collision: .flip_shift) {
            Item() as part entry
        }
    }
}

export component Main() {
    col {
        Popup()
        button &after(w: 80px, h: 24px, a11y_label: "After") { text("After") }
    }
}
"#,
        )
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mut mounted = blueprint
            .compile(fret_base::CONTROL_TAGS)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Main",
                fret_data::patch::MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        base.attach(&mut tree, &mut store, &mounted).unwrap();
        let root = mounted.root();
        let mut probe = PreviewProbe {
            runtime: SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut super::super::fixture::text_cache(),
                paint_cache: &mut PaintCache::new(),
                draw_list: &mut DrawList::new(),
            },
            base: &mut base,
            mounted: &mut mounted,
            input: SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 200.0]), 1.0, 0.016),
            work: None,
        };
        probe.settle(3).unwrap();
        assert!(probe.focus(Some("menu_button")).unwrap());
        let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
        for event in [
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
            InputEvent::KeyUp { stroke },
        ] {
            probe.base.dispatch(
                probe.runtime.tree,
                probe.runtime.store,
                root,
                event,
                Default::default(),
            );
        }
        probe.settle(3).unwrap();
        assert!(probe.runtime.tree.surface_layers(root).next().is_some());
        let item = probe.mounted.named_node("item").unwrap();
        assert_eq!(probe.runtime.tree.focused(), Some(item));
        assert!(probe.focus(Some("after")).unwrap());
        probe.settle(3).unwrap();
        assert!(probe.runtime.tree.surface_layers(root).next().is_none());
    }

    #[test]
    fn samples_frame_requests_before_consuming_them() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = parse_blueprint("@fret(1)\nexport component Main() { frame {} }\n")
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
            work: None,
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
        assert_eq!(probe.settle(3).unwrap().wake.verdict, OracleVerdict::Pass);
    }
}
