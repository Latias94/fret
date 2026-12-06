use std::{cell::Cell, collections::BTreeSet, sync::Mutex};

use accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
use accesskit_consumer::Tree;
use fret_a11y::{Accessibility, GraftTarget};
use fret_core::observe::SnapshotMode;
use fret_core::paint::{PaintCache, extract_public_draw_list};
use fret_core::{
    FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, KeyCode, KeyStroke, UiCue,
};
use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{DamageRegion, DrawList, FontResolver, FontSource};
use winit::event::Ime;

use super::*;
use crate::session::{
    HostApp,
    input::{ime_input, surface_input},
};

const SIZE: [u32; 2] = [320, 128];
const SURFACE: UiSurface = UiSurface::ScreenOverlay {
    width: SIZE[0] as f32,
    height: SIZE[1] as f32,
    scale_factor: 1.0,
};
const TARGET: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};
const SECRETS: [&str; 4] = [
    "",
    "x",
    "a-very-long-secret-password-0123456789",
    "e\u{301}👩‍🚀",
];

struct App;
impl HostApp for App {}

#[derive(Default)]
struct Diagnostics(Mutex<Vec<FrameDiagnosticRecord>>);

impl FrameDiagnosticSink for Diagnostics {
    fn on_stage_boundary(
        &self,
        _: fret_core::TreeId,
        _: u64,
        _: FrameStage,
        records: &[FrameDiagnosticRecord],
    ) {
        self.0.lock().unwrap().extend_from_slice(records);
    }
}

struct CountingFonts<'a> {
    fonts: &'a TextLayoutCache,
    misses: Cell<usize>,
}

impl FontResolver for CountingFonts<'_> {
    fn resolve_font(&self, id: u32) -> Option<FontSource<'_>> {
        self.misses.set(self.misses.get() + 1);
        self.fonts.resolve_font(id)
    }
}

fn render(renderer: &mut CpuUiRenderer, draw: &DrawList, fonts: &dyn FontResolver) -> Vec<u8> {
    let [width, height] = SIZE;
    let mut pixels = vec![0; (width * height * 4) as usize];
    let stats = renderer
        .render(
            draw,
            CpuTarget {
                pixels: &mut pixels,
                width,
                height,
                stride: width as usize * 4,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: 1.0,
            },
            DamageRegion::FULL,
            fonts,
        )
        .unwrap();
    assert_eq!(stats.pixels_touched, (width * height) as usize);
    assert_eq!(stats.missing_glyphs, 0);
    pixels
}

fn native_edit(target: accesskit::NodeId, action: Action, data: ActionData) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: target,
        data: Some(data),
    }
}

#[test]
fn password_privacy_survives_native_edits_and_ime_in_a_modal() {
    for width in ["auto", "148px"] {
        let source = r##"
@fret(1)
template Main {
    box {
        key: "panel"; width: 100%; height: 100%; flex-direction: "column"; bg: #172438;
        form {
            field {
                key: "field"; required: true; gap: 6px; flex-direction: "row";
                text_input @part(input) {
                    key: "password"; secret: true; placeholder: "Password";
                    width: WIDTH; height: 32px; padding-x: 6px; flex-shrink: 0;
                    color: #ffffff; bg: #334862;
                }
                text @part(error) { key: "error"; value: ""; }
                button { key: "sibling"; width: 40px; height: 32px; bg: #40ad98; }
            }
        }
        text_input { key: "public"; value: "Public editor"; width: 140px; height: 32px; color: #ffffff; }
    }
}
"##.replace("WIDTH", width);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(&source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut ui = HostedSurface::new(tree, store, base, mount.root());
        let mut text = TextLayoutCache::new();
        assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        let [panel, field, password, sibling, public, error] =
            ["panel", "field", "password", "sibling", "public", "error"]
                .map(|key| ui.tree.find_by_key(ui.root, key).unwrap());
        let diagnostics = Arc::new(Diagnostics::default());
        ui.tree.set_diagnostic_sink(Some(diagnostics.clone()));
        ui.tree.enable_routing_trace(true);
        ui.tree.set_cue_capacity(16);
        ui.tree
            .open_layer(
                ui.root,
                Layer::new(panel, LayerKind::Modal).with(|layer| layer.dismiss_on_escape = true),
            )
            .unwrap();
        ui.layout(SURFACE, &mut text);
        assert!(ui.tree.set_focus_in(ui.root, password));
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let password_access = accesskit::NodeId(ui.tree.semantics_id(password));
        let public_access = accesskit::NodeId(ui.tree.semantics_id(public));
        let mut app = App;
        let proof = |ui: &mut HostedSurface, text: &mut TextLayoutCache| {
            ui.flush_with_mount_deltas(text, [], |_, _, _, _| {})
                .unwrap();
            ui.layout(SURFACE, text);
        };
        let mut public_draw = DrawList::new();
        let mut public_paint = PaintCache::new();
        let mut public_renderer = CpuUiRenderer::new();
        let mut local_renderer = CpuUiRenderer::new();
        let mut local_draw = DrawList::new();
        let mut local_paint = PaintCache::new();
        let extract_local = |ui: &HostedSurface,
                             text: &mut TextLayoutCache,
                             paint: &mut PaintCache,
                             draw: &mut DrawList| {
            // Extract the password leaf alone so glyph observations exclude public text.
            fret_core::paint::extract_draw_list_unobserved(
                &ui.tree, password, text, paint, 1.0, draw,
            );
        };
        for secret in SECRETS {
            ui.tree.set_text_authoritative(password, secret).unwrap();
            proof(&mut ui, &mut text);
            extract_local(&ui, &mut text, &mut local_paint, &mut local_draw);
            let _ = render(&mut local_renderer, &local_draw, &text);
        }
        let resident = local_renderer.glyph_cache_mut().resident_bytes();
        assert!(resident > 0);
        local_renderer.glyph_cache_mut().set_max_bytes(resident);
        bridge.reset();
        ui.tree.flush_diagnostics(1, FrameStage::InputArbitration);
        diagnostics.0.lock().unwrap().clear();
        let _ = ui.tree.take_routing_trace();
        let mut baseline = None;
        let mut masked_glyph = None;
        let mut input_baseline = None;
        let mut last_batch = 0;
        for secret in SECRETS {
            ui.tree.set_text_authoritative(password, secret).unwrap();
            proof(&mut ui, &mut text);
            let end = secret.encode_utf16().count();
            assert!(ui.tree.set_text_selection_utf16(password, [0, end]));
            assert_eq!(ui.tree.copy_selection(ui.root), None);
            for node in [field, password, error] {
                for attr in [
                    "data-filled",
                    "data-dirty",
                    "data-valid",
                    "data-invalid",
                    "data-error",
                ] {
                    assert_eq!(ui.tree.state_attr(node, attr), None, "{attr} on {node:?}");
                }
            }
            let bounds = ui.tree.visual_bounds(sibling).unwrap();
            let point = [
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            ];
            assert_eq!(ui.tree.hit_test(ui.root, point), Some(sibling));
            bridge = Accessibility::default();
            bridge.set_active(true);
            let update = bridge.update(&ui.tree, ui.root, &mut text, TARGET);
            let [initial]: [_; 1] = update.clone().try_into().unwrap();
            let consumer = Tree::new(initial, true);
            let node = consumer
                .state()
                .node_by_tree_local_id(password_access, TreeId::ROOT)
                .unwrap();
            assert_eq!(node.role(), Role::PasswordInput);
            assert_eq!(node.raw_value(), None);
            assert_eq!(node.data().numeric_value(), None);
            assert!(!node.supports_text_ranges());
            for (action, data) in [
                (Action::SetValue, ActionData::Value("attempt".into())),
                (Action::SetValue, ActionData::NumericValue(0.0)),
                (
                    Action::ReplaceSelectedText,
                    ActionData::Value("attempt".into()),
                ),
            ] {
                assert!(!ui.accessibility_action(
                    SurfaceId::ROOT,
                    &mut app,
                    &bridge,
                    native_edit(password_access, action, data)
                ));
            }
            assert_eq!(ui.tree.text_edit(password).unwrap().draft(), secret);
            extract_public_draw_list(
                &ui.tree,
                ui.root,
                &mut text,
                &mut public_paint,
                1.0,
                &mut public_draw,
            );
            assert!(
                !public_draw.glyphs().is_empty(),
                "public editor must be rendered"
            );
            let pixels = render(&mut public_renderer, &public_draw, &text);
            let snapshot = ui.tree.snapshot(SnapshotMode::Public);
            let secret_node = snapshot
                .nodes
                .iter()
                .find(|node| node.id == password)
                .unwrap();
            assert!(secret_node.semantics.value.is_none());
            let public_projection = (bounds, point, snapshot, update, pixels);
            let expected = baseline.get_or_insert_with(|| public_projection.clone());
            assert_eq!((bounds, point), (expected.0, expected.1));
            assert_eq!(ui.tree.hit_test(ui.root, expected.1), Some(sibling));
            assert_eq!(public_projection.2, expected.2);
            assert_eq!(public_projection.3, expected.3);
            assert!(public_projection.4 == expected.4, "public pixels changed");

            extract_local(&ui, &mut text, &mut local_paint, &mut local_draw);
            if !secret.is_empty() {
                let glyphs: BTreeSet<_> = local_draw
                    .glyphs()
                    .iter()
                    .map(|glyph| (glyph.key.font_id, glyph.key.glyph_id))
                    .collect();
                assert_eq!(glyphs.len(), 1);
                assert_eq!(&glyphs, masked_glyph.get_or_insert_with(|| glyphs.clone()));
            }
            let fonts = CountingFonts {
                fonts: &text,
                misses: Cell::new(0),
            };
            let _ = render(&mut local_renderer, &local_draw, &fonts);
            assert_eq!(fonts.misses.get(), 0, "masked glyph residency changed");
            assert_eq!(local_renderer.glyph_cache_mut().resident_bytes(), resident);

            let stroke = KeyStroke::logical(KeyCode::Function(9), Default::default());
            for event in [
                InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false,
                },
                InputEvent::KeyUp { stroke },
            ] {
                surface_input(&mut ui, &event, |_| {
                    panic!("unbound key requested clipboard")
                });
            }
            ui.tree.flush_diagnostics(1, FrameStage::InputArbitration);
            let mut records = std::mem::take(&mut *diagnostics.0.lock().unwrap());
            for record in &mut records {
                if let FrameDiagnosticRecord::PublicationBatch { batch_id, .. } = record {
                    assert!(*batch_id > last_batch);
                    last_batch = std::mem::replace(batch_id, 0);
                }
            }
            let trace = ui.tree.take_routing_trace().unwrap();
            assert!(!records.is_empty() && !trace.entries().is_empty());
            let input_projection = (records, trace);
            assert_eq!(
                &input_projection,
                input_baseline.get_or_insert_with(|| input_projection.clone())
            );
            assert!(ui.tree.drain_cues().next().is_none());
        }
        assert!(ui.tree.set_focus_in(ui.root, password));
        ui.tree.set_text_editing(password, true);
        ui.tree
            .set_text_authoritative(password, "identical")
            .unwrap();
        assert!(ui.tree.set_text_selection_utf16(password, [0, 9]));
        let send_ime = |ui: &mut HostedSurface, ime| {
            surface_input(ui, &ime_input(ime).unwrap(), |_| {
                panic!("IME requested clipboard")
            })
        };
        assert!(send_ime(&mut ui, Ime::Preedit("identical".into(), Some((0, 9)))).consumed);
        assert!(ui.tree.marked_range_utf16(password).is_some());
        let epoch = ui.tree.text_ime_epoch(password);
        let edit = ui.tree.text_edit(password).unwrap();
        let (bytes, revision) = (edit.content_revision(), edit.doc_revision());
        assert_eq!(edit.draft(), "identical");
        ui.tree
            .set_text_authoritative(password, "identical")
            .unwrap();
        let edit = ui.tree.text_edit(password).unwrap();
        assert_eq!(edit.content_revision(), bytes);
        assert!(edit.doc_revision() > revision);
        let current = edit.doc_revision();
        let [start, end] = [(0, Default::default()), (9, Default::default())];
        assert!(
            !ui.tree
                .validate_and_apply_text_selection(password, revision, start, end)
        );
        assert!(
            ui.tree
                .validate_and_apply_text_selection(password, current, start, end)
        );
        assert_ne!(ui.tree.text_ime_epoch(password), epoch);
        assert!(ui.tree.marked_range_utf16(password).is_none());
        assert!(send_ime(&mut ui, Ime::Commit("stale".into())).consumed);
        assert_eq!(ui.tree.text_edit(password).unwrap().draft(), "identical");
        assert!(send_ime(&mut ui, Ime::Preedit("編".into(), None)).consumed);
        let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
        for event in [
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: true,
            },
            InputEvent::KeyUp { stroke },
        ] {
            let response = surface_input(&mut ui, &event, |_| panic!("Escape requested clipboard"));
            assert!(response.consumed && response.ime_owned);
            assert!(ui.tree.layers().contains(panel));
            assert!(ui.tree.drain_dismiss_attempts().next().is_none());
        }
        assert!(ui.tree.marked_range_utf16(password).is_none());
        ui.tree.flush_diagnostics(2, FrameStage::InputArbitration);
        assert!(!diagnostics.0.lock().unwrap().is_empty());
        let trace = format!("{:?}", ui.tree.routing_trace());
        let records = format!("{:?}", diagnostics.0.lock().unwrap());
        for secret in SECRETS
            .into_iter()
            .skip(1)
            .filter(|secret| secret.len() > 1)
        {
            assert!(!trace.contains(secret) && !records.contains(secret));
        }
        let cues: Vec<UiCue> = ui.tree.drain_cues().collect();
        assert!(cues.is_empty(), "{cues:?}");

        assert!(ui.tree.set_focus_in(ui.root, public));
        ui.layout(SURFACE, &mut text);
        bridge.reset();
        let _ = bridge.update(&ui.tree, ui.root, &mut text, TARGET);
        assert!(ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            native_edit(
                public_access,
                Action::SetValue,
                ActionData::Value("new public".into())
            )
        ));
        assert_eq!(ui.tree.text_edit(public).unwrap().draft(), "new public");
        ui.layout(SURFACE, &mut text);
        bridge.reset();
        let [update]: [_; 1] = bridge
            .update(&ui.tree, ui.root, &mut text, TARGET)
            .try_into()
            .unwrap();
        let consumer = Tree::new(update, true);
        let node = consumer
            .state()
            .node_by_tree_local_id(public_access, TreeId::ROOT)
            .unwrap();
        assert!(node.supports_text_ranges());
        assert!(ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            native_edit(
                public_access,
                Action::SetTextSelection,
                ActionData::SetTextSelection(node.document_range().to_text_selection())
            )
        ));
        assert_eq!(ui.tree.copy_selection(ui.root), Some("new public"));
        assert!(ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            native_edit(
                public_access,
                Action::ReplaceSelectedText,
                ActionData::Value("replaced".into())
            )
        ));
        assert_eq!(ui.tree.text_edit(public).unwrap().draft(), "replaced");
        println!(
            "(c) {width}: 4 secrets, 0.0 px layout/hit delta, 0 public pixel deltas, 12 rejected edits, 1 mask glyph, {resident} glyph-cache bytes, 0 warmed glyph misses/evictions, 0 clipboard/Field/trace/cue leaks, 1 rejected old selection, 3 IME-owned Escape events, 3 accepted public actions"
        );
    }
}
